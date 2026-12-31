use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Extension, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, Request, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::sync::broadcast;

use crate::web::auth::AuthError;
use crate::web::rpc::{self, WebCtx};
use crate::web::{CookieSecure, WebOptions};

const SESSION_COOKIE: &str = "ccsw_session";
const SESSION_MAX_AGE_SECS: i64 = 30 * 24 * 60 * 60;

#[derive(Clone)]
pub(crate) struct HttpState {
    pub(crate) ctx: Arc<WebCtx>,
    options: Arc<WebOptions>,
    csp: Option<String>,
}

#[derive(Clone)]
struct AuthedUser {
    #[allow(dead_code)]
    username: String,
    token: String,
}

pub async fn serve(ctx: Arc<WebCtx>, options: WebOptions) -> Result<(), String> {
    let fallback_dist_dir = options.dist_dir.clone();
    let index_path = options.dist_dir.join("index.html");
    if !index_path.exists() {
        log::warn!(
            "前端产物不存在: {}（请先执行 pnpm build:web）",
            index_path.display()
        );
    }
    let csp = build_csp(&index_path);
    let state = Arc::new(HttpState {
        ctx,
        options: Arc::new(options),
        csp,
    });
    let app = build_app(state.clone(), fallback_dist_dir);

    let host = state.options.host.clone();
    let port = state.options.port;
    let listener = tokio::net::TcpListener::bind((host.as_str(), port))
        .await
        .map_err(|e| format!("监听 {host}:{port} 失败: {e}"))?;
    let bound = listener
        .local_addr()
        .map(|a| a.to_string())
        .unwrap_or_else(|_| format!("{host}:{port}"));
    println!("[cc-switch-web] 已启动: http://{bound}");
    println!(
        "[cc-switch-web] 静态资源: {}",
        state.options.dist_dir.display()
    );

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    .map_err(|e| e.to_string())
}

/// 构建完整的 Web 应用路由（`/api` 下含 public、cookie 会话保护路由与 Toolbox 兼容层；
/// 外层统一套 `security_headers`；其余路径回落到内嵌前端静态资源）。
fn build_app(state: Arc<HttpState>, fallback_dist_dir: std::path::PathBuf) -> Router {
    let protected = Router::new()
        .route("/auth/me", get(me))
        .route("/auth/logout", post(logout))
        .route("/auth/change-password", post(change_password))
        .route("/rpc", post(rpc_handler))
        .route("/rpc/stream", post(rpc_stream))
        .route("/events", get(sse))
        .route(
            "/upload",
            post(upload_handler).layer(DefaultBodyLimit::max(64 * 1024 * 1024)),
        )
        .route("/export/sql", get(export_sql))
        .route("/export/usage", post(export_usage))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            require_auth,
        ));

    let public = Router::new()
        .route("/health", get(health))
        .route("/meta", get(meta))
        .route("/update/check", get(update_check))
        .route("/auth/status", get(auth_status))
        .route("/auth/setup", post(setup))
        .route("/auth/login", post(login));

    let api = public
        .merge(protected)
        // Toolbox 兼容层（Basic Auth / CSRF / 老 REST 契约）：自带鉴权中间件，
        // 不经过 cookie 会话的 require_auth。仍受外层 security_headers 保护。
        .merge(crate::web::toolbox_compat::router(state.clone()))
        .fallback(api_not_found)
        .layer(DefaultBodyLimit::max(2 * 1024 * 1024));

    Router::new()
        .nest("/api", api)
        .fallback_service(axum::routing::any(move |request: axum::extract::Request| {
            let dist_dir = fallback_dist_dir.clone();
            async move { crate::web::embedded::static_fallback(&dist_dir, request).await }
        }))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            security_headers,
        ))
        .with_state(state)
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use std::path::PathBuf;

    /// 契约测试用：按生产 `build_app` 组装完整路由（含 security_headers 与 Toolbox 兼容层），
    /// 不监听端口；测试用 tower `oneshot` 注入 `ConnectInfo`。
    pub(crate) fn test_app(ctx: Arc<WebCtx>) -> Router {
        let state = Arc::new(HttpState {
            ctx,
            options: Arc::new(WebOptions {
                host: "127.0.0.1".into(),
                port: 0,
                dist_dir: PathBuf::from("dist-web"),
                allowed_origins: Vec::new(),
                cookie_secure: CookieSecure::Auto,
            }),
            csp: None,
        });
        build_app(state, PathBuf::from("dist-web"))
    }
}

async fn security_headers(
    State(state): State<Arc<HttpState>>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(
        "X-Content-Type-Options",
        HeaderValue::from_static("nosniff"),
    );
    headers.insert("Referrer-Policy", HeaderValue::from_static("no-referrer"));
    headers.insert(
        "X-Frame-Options",
        HeaderValue::from_static("DENY"),
    );
    if let Some(csp) = &state.csp {
        if let Ok(value) = HeaderValue::from_str(csp) {
            headers.insert("Content-Security-Policy", value);
        }
    }
    response
}

async fn require_auth(
    State(state): State<Arc<HttpState>>,
    mut request: Request<Body>,
    next: Next,
) -> Response {
    let method = request.method().clone();
    if method != Method::GET && method != Method::HEAD && method != Method::OPTIONS {
        if let Err(response) = check_csrf(&state, request.headers()) {
            return response;
        }
    }

    let Some(token) = cookie_value(request.headers(), SESSION_COOKIE) else {
        return unauthorized();
    };
    let Some(username) = state.ctx.auth.validate_session(&token) else {
        return unauthorized();
    };
    request
        .extensions_mut()
        .insert(AuthedUser { username, token });
    next.run(request).await
}

fn check_csrf(state: &HttpState, headers: &HeaderMap) -> Result<(), Response> {
    let header_ok = headers
        .get("x-cc-switch-web")
        .and_then(|value| value.to_str().ok())
        .map(|value| value == "1")
        .unwrap_or(false);
    if !header_ok {
        return Err(json_error(
            StatusCode::FORBIDDEN,
            "csrf",
            "缺少 X-CC-Switch-Web 请求头",
        ));
    }

    if let Some(origin) = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
    {
        if !origin_allowed(state, headers, origin) {
            return Err(json_error(
                StatusCode::FORBIDDEN,
                "origin",
                "请求来源与主机不匹配",
            ));
        }
    }
    Ok(())
}

fn origin_allowed(state: &HttpState, headers: &HeaderMap, origin: &str) -> bool {
    if state
        .options
        .allowed_origins
        .iter()
        .any(|allowed| allowed == origin)
    {
        return true;
    }
    let Ok(url) = url::Url::parse(origin) else {
        return false;
    };
    let Some(request_host) = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    let request_hostname = request_host
        .rsplit_once(':')
        .filter(|(_, port)| port.parse::<u16>().is_ok())
        .map(|(host, _)| host)
        .unwrap_or(request_host);
    url.host_str()
        .map(|origin_host| origin_host.eq_ignore_ascii_case(request_hostname))
        .unwrap_or(false)
}

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    for part in raw.split(';') {
        if let Some((key, value)) = part.trim().split_once('=') {
            if key.trim() == name {
                return Some(value.trim().to_string());
            }
        }
    }
    None
}

fn secure_cookie(state: &HttpState, headers: &HeaderMap) -> bool {
    match state.options.cookie_secure {
        CookieSecure::Always => true,
        CookieSecure::Never => false,
        CookieSecure::Auto => headers
            .get("x-forwarded-proto")
            .and_then(|value| value.to_str().ok())
            .map(|proto| proto.eq_ignore_ascii_case("https"))
            .unwrap_or(false),
    }
}

fn session_cookie(state: &HttpState, headers: &HeaderMap, token: &str) -> String {
    let mut cookie = format!(
        "{SESSION_COOKIE}={token}; HttpOnly; Path=/; SameSite=Strict; Max-Age={SESSION_MAX_AGE_SECS}"
    );
    if secure_cookie(state, headers) {
        cookie.push_str("; Secure");
    }
    cookie
}

fn expired_cookie(state: &HttpState, headers: &HeaderMap) -> String {
    let mut cookie =
        format!("{SESSION_COOKIE}=; HttpOnly; Path=/; SameSite=Strict; Max-Age=0");
    if secure_cookie(state, headers) {
        cookie.push_str("; Secure");
    }
    cookie
}

fn json_error(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    (
        status,
        Json(json!({ "error": { "code": code, "message": message.into() } })),
    )
        .into_response()
}

fn unauthorized() -> Response {
    json_error(
        StatusCode::UNAUTHORIZED,
        "unauthorized",
        "未登录或会话已失效",
    )
}

fn auth_error(error: AuthError) -> Response {
    match error {
        AuthError::Unauthorized => json_error(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "用户名或密码错误",
        ),
        AuthError::BadRequest(message) => {
            json_error(StatusCode::BAD_REQUEST, "bad_request", message)
        }
        AuthError::Conflict(message) => {
            json_error(StatusCode::CONFLICT, "conflict", message)
        }
        AuthError::Locked(seconds) => {
            let mut response = json_error(
                StatusCode::TOO_MANY_REQUESTS,
                "locked",
                format!("尝试次数过多，请 {seconds} 秒后重试"),
            );
            if let Ok(value) = HeaderValue::from_str(&seconds.to_string()) {
                response.headers_mut().insert("Retry-After", value);
            }
            response
        }
        AuthError::Internal(message) => {
            log::error!("认证内部错误: {message}");
            json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "认证服务内部错误",
            )
        }
    }
}

fn json_with_cookie(value: Value, cookie: String) -> Response {
    let mut response = Json(value).into_response();
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
    response
}

fn client_ip(headers: &HeaderMap, addr: SocketAddr) -> String {
    headers
        .get("x-forwarded-for")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(',').next())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| addr.ip().to_string())
}

fn user_agent(headers: &HeaderMap) -> String {
    headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string()
}

async fn health() -> Response {
    Json(json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
        "mode": "web",
    }))
    .into_response()
}

async fn auth_status(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
) -> Response {
    let token = cookie_value(&headers, SESSION_COOKIE);
    let status = state.ctx.auth.status(token.as_deref());
    Json(json!({
        "needsSetup": status.needs_setup,
        "authenticated": status.authenticated,
        "username": if status.authenticated { status.username } else { None },
    }))
    .into_response()
}

#[derive(Deserialize)]
struct SetupBody {
    token: String,
    username: String,
    password: String,
}

async fn setup(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<SetupBody>,
) -> Response {
    if let Err(response) = check_csrf(&state, &headers) {
        return response;
    }
    let ip = client_ip(&headers, addr);
    match state
        .ctx
        .auth
        .setup(
            &body.token,
            &body.username,
            &body.password,
            &ip,
            &user_agent(&headers),
        )
        .await
    {
        Ok(token) => json_with_cookie(
            json!({ "authenticated": true, "username": body.username.trim() }),
            session_cookie(&state, &headers, &token),
        ),
        Err(AuthError::Unauthorized) => json_error(
            StatusCode::UNAUTHORIZED,
            "bad_setup_token",
            "初始化令牌无效",
        ),
        Err(error) => auth_error(error),
    }
}

#[derive(Deserialize)]
struct LoginBody {
    username: String,
    password: String,
}

async fn login(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<LoginBody>,
) -> Response {
    if let Err(response) = check_csrf(&state, &headers) {
        return response;
    }
    let ip = client_ip(&headers, addr);
    match state
        .ctx
        .auth
        .login(
            &body.username,
            &body.password,
            &ip,
            &user_agent(&headers),
        )
        .await
    {
        Ok(token) => json_with_cookie(
            json!({ "authenticated": true, "username": body.username.trim() }),
            session_cookie(&state, &headers, &token),
        ),
        Err(error) => auth_error(error),
    }
}

async fn logout(
    State(state): State<Arc<HttpState>>,
    Extension(user): Extension<AuthedUser>,
    headers: HeaderMap,
) -> Response {
    state.ctx.auth.logout(&user.token);
    let mut response = Json(json!({ "authenticated": false })).into_response();
    if let Ok(value) = HeaderValue::from_str(&expired_cookie(&state, &headers)) {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
    response
}

async fn me(Extension(user): Extension<AuthedUser>) -> Response {
    Json(json!({ "username": user.username })).into_response()
}

async fn meta(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
) -> Response {
    let authenticated = cookie_value(&headers, SESSION_COOKIE)
        .and_then(|token| state.ctx.auth.validate_session(&token))
        .is_some();
    let mut payload = json!({
        "version": env!("CARGO_PKG_VERSION"),
        "platform": std::env::consts::OS,
        "mode": "web",
    });
    if authenticated {
        payload["homeDir"] =
            json!(crate::config::get_home_dir().display().to_string());
        payload["configDir"] = json!(state.ctx.config_dir.display().to_string());
    }
    Json(payload).into_response()
}

const UPDATE_RELEASE_CACHE_TTL: Duration = Duration::from_secs(300);

#[derive(Clone)]
struct LatestWebRelease {
    version: String,
    notes: Option<String>,
    published_at: Option<String>,
    release_url: String,
}

static UPDATE_RELEASE_CACHE: LazyLock<Mutex<Option<(Instant, LatestWebRelease)>>> =
    LazyLock::new(|| Mutex::new(None));

fn version_from_web_tag(tag: &str) -> Option<String> {
    let trimmed = tag.trim();
    let stripped = trimmed.strip_prefix("web-").unwrap_or(trimmed);
    let version = stripped.strip_prefix('v').unwrap_or(stripped);
    if version.is_empty() || !version.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    if !version
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
    {
        return None;
    }
    Some(version.to_string())
}

fn parse_version_parts(version: &str) -> Option<Vec<u64>> {
    let core = version.trim().trim_start_matches('v');
    let core = core.split(['-', '+']).next().unwrap_or(core);
    if core.is_empty() {
        return None;
    }
    core.split('.')
        .map(|part| part.parse::<u64>().ok())
        .collect()
}

fn compare_version_parts(a: &str, b: &str) -> Option<std::cmp::Ordering> {
    let a = parse_version_parts(a)?;
    let b = parse_version_parts(b)?;
    let len = a.len().max(b.len());
    for index in 0..len {
        let x = a.get(index).copied().unwrap_or(0);
        let y = b.get(index).copied().unwrap_or(0);
        match x.cmp(&y) {
            std::cmp::Ordering::Equal => continue,
            ord => return Some(ord),
        }
    }
    Some(std::cmp::Ordering::Equal)
}

fn release_from_json(value: &Value, release_url_prefix: &str) -> Option<LatestWebRelease> {
    let tag = value.get("tag_name")?.as_str()?;
    let version = version_from_web_tag(tag)?;
    let notes = value
        .get("body")
        .and_then(Value::as_str)
        .filter(|body| !body.trim().is_empty())
        .map(str::to_string);
    let published_at = value
        .get("published_at")
        .or_else(|| value.get("created_at"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let release_url = value
        .get("html_url")
        .and_then(Value::as_str)
        .filter(|url| !url.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("{release_url_prefix}/{tag}"));
    Some(LatestWebRelease {
        version,
        notes,
        published_at,
        release_url,
    })
}

async fn fetch_latest_web_release() -> Option<LatestWebRelease> {
    {
        let guard = UPDATE_RELEASE_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some((fetched_at, release)) = guard.as_ref() {
            if fetched_at.elapsed() < UPDATE_RELEASE_CACHE_TTL {
                return Some(release.clone());
            }
        }
    }

    let sources = [
        (
            "https://api.github.com/repos/dowdsa/cc-switch-web/releases/latest",
            "https://github.com/dowdsa/cc-switch-web/releases/tag",
        ),
        (
            "https://gitee.com/api/v5/repos/lian-haoxiong/cc-switch-web/releases/latest",
            "https://gitee.com/lian-haoxiong/cc-switch-web/releases/tag",
        ),
    ];

    for (url, release_url_prefix) in sources {
        let client = crate::proxy::http_client::get_for_url(url);
        let Ok(response) = client
            .get(url)
            .header("User-Agent", "cc-switch-web")
            .header("Accept", "application/vnd.github+json")
            .timeout(Duration::from_secs(8))
            .send()
            .await
        else {
            continue;
        };
        if !response.status().is_success() {
            continue;
        }
        let Ok(value) = response.json::<Value>().await else {
            continue;
        };
        if let Some(release) = release_from_json(&value, release_url_prefix) {
            let mut guard = UPDATE_RELEASE_CACHE
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *guard = Some((Instant::now(), release.clone()));
            return Some(release);
        }
    }
    None
}

async fn update_check() -> Response {
    let current_version = env!("CARGO_PKG_VERSION").to_string();
    match fetch_latest_web_release().await {
        Some(release) => {
            let available = compare_version_parts(&release.version, &current_version)
                .is_some_and(|ord| ord == std::cmp::Ordering::Greater);
            Json(json!({
                "currentVersion": current_version,
                "latestVersion": release.version,
                "available": available,
                "notes": release.notes,
                "publishedAt": release.published_at,
                "releaseUrl": release.release_url,
            }))
            .into_response()
        }
        None => json_error(
            StatusCode::BAD_GATEWAY,
            "update_check_failed",
            "无法检查更新：无法访问发布源",
        ),
    }
}

#[derive(Deserialize)]
#[allow(non_snake_case)]
struct ChangePasswordBody {
    currentPassword: String,
    newPassword: String,
}

async fn change_password(
    State(state): State<Arc<HttpState>>,
    Extension(user): Extension<AuthedUser>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<ChangePasswordBody>,
) -> Response {
    let ip = client_ip(&headers, addr);
    match state
        .ctx
        .auth
        .change_password(
            &user.token,
            &body.currentPassword,
            &body.newPassword,
            &ip,
            &user_agent(&headers),
        )
        .await
    {
        Ok(token) => json_with_cookie(
            json!({ "ok": true }),
            session_cookie(&state, &headers, &token),
        ),
        Err(AuthError::Unauthorized) => json_error(
            StatusCode::BAD_REQUEST,
            "wrong_password",
            "当前密码错误",
        ),
        Err(error) => auth_error(error),
    }
}

#[derive(Deserialize)]
struct RpcBody {
    cmd: String,
    #[serde(default)]
    args: Value,
}

async fn rpc_handler(
    State(state): State<Arc<HttpState>>,
    Json(body): Json<RpcBody>,
) -> Response {
    if body.cmd == "get_session_image" {
        return session_image(&state, body.args).await;
    }
    if body.cmd == "get_stepcode_current_state" {
        return stepcode_current_state(&state).await;
    }
    match rpc::dispatch(&state.ctx, &body.cmd, body.args).await {
        Ok(value) => Json(value).into_response(),
        Err(error) => {
            let (status, code, message) = error.parts();
            log::debug!("rpc `{}` 失败: {message}", body.cmd);
            json_error(status, code, message)
        }
    }
}

/// 同步读取 Step Code 状态，字段与 `commands::stepcode::StepCodeCurrentState` 对齐：
/// `defaultModel` 仅在 `Some` 时出现（对应 `skip_serializing_if = "Option::is_none"`），
/// `defaultProviderId` 始终出现（`None` 时为 `null`）。
fn stepcode_current_state_payload() -> Result<Value, String> {
    let providers = crate::stepcode_config::get_providers().map_err(|e| e.to_string())?;
    let reserved_default_model_ids: std::collections::BTreeSet<String> = providers
        .values()
        .flat_map(|config| crate::stepcode_config::model_ids(config))
        .filter(|id| crate::stepcode_config::is_builtin_model(id))
        .map(str::to_owned)
        .collect();
    let (default_provider_id, default_model) =
        match crate::stepcode_config::read_stepcode_native_defaults() {
            Ok(defaults) => (defaults.default_provider, defaults.default_model),
            Err(error) => {
                let sanitized = error.to_string().replace(['\r', '\n'], " ");
                log::warn!("Failed to read Step Code default provider: {sanitized}");
                (None, None)
            }
        };
    let mut payload = serde_json::Map::new();
    payload.insert(
        "enabledProviderIds".into(),
        json!(providers.into_keys().collect::<Vec<_>>()),
    );
    payload.insert("defaultProviderId".into(), json!(default_provider_id));
    if let Some(model) = default_model {
        payload.insert("defaultModel".into(), json!(model));
    }
    payload.insert(
        "nativeAuthProviderIds".into(),
        json!(crate::stepcode_config::native_auth_provider_ids()),
    );
    payload.insert(
        "reservedDefaultModelIds".into(),
        json!(reserved_default_model_ids),
    );
    Ok(Value::Object(payload))
}

/// 桌面命令 `get_stepcode_current_state` 的 Web 端等价实现。
/// 与 `commands::stepcode::current_state` 保持相同字段（camelCase）与读取次序：
/// 先持有 stepcode 的切换锁，再把同步文件 I/O 放进 `spawn_blocking`。
async fn stepcode_current_state(state: &HttpState) -> Response {
    let _guard = state
        .ctx
        .state
        .proxy_service
        .lock_switch_for_app("stepcode")
        .await;
    match tokio::task::spawn_blocking(stepcode_current_state_payload).await {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(message)) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "internal", message),
        Err(error) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            error.to_string(),
        ),
    }
}

async fn session_image(_state: &HttpState, args: Value) -> Response {
    use crate::session_manager::model::ImageRef;

    let parsed = (|| -> Result<(String, String, ImageRef), Response> {
        let provider_id = args
            .get("providerId")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                json_error(StatusCode::BAD_REQUEST, "bad_request", "缺少 providerId")
            })?
            .to_string();
        let source_path = args
            .get("sourcePath")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                json_error(StatusCode::BAD_REQUEST, "bad_request", "缺少 sourcePath")
            })?
            .to_string();
        let image: ImageRef = serde_json::from_value(
            args.get("image").cloned().unwrap_or(Value::Null),
        )
        .map_err(|e| {
            json_error(
                StatusCode::BAD_REQUEST,
                "bad_request",
                format!("image 参数格式错误: {e}"),
            )
        })?;
        Ok((provider_id, source_path, image))
    })();
    let (provider_id, source_path, image) = match parsed {
        Ok(value) => value,
        Err(response) => return response,
    };

    let result = tokio::task::spawn_blocking(move || {
        let source =
            crate::session_manager::content::validate_source(&provider_id, &source_path)?;
        crate::session_manager::content::load_image(&source, &image)
    })
    .await;

    match result {
        Ok(Ok(bytes)) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/octet-stream")],
            bytes,
        )
            .into_response(),
        Ok(Err(message)) => json_error(StatusCode::BAD_REQUEST, "bad_request", message),
        Err(error) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            format!("读取会话图片失败: {error}"),
        ),
    }
}

#[derive(Deserialize)]
struct RpcStreamBody {
    cmd: String,
    #[serde(default)]
    args: Value,
}

async fn rpc_stream(
    State(state): State<Arc<HttpState>>,
    Json(body): Json<RpcStreamBody>,
) -> Response {
    if body.cmd != "stream_session_messages" {
        return json_error(
            StatusCode::NOT_IMPLEMENTED,
            "unsupported",
            format!("流式命令 `{}` 尚未在 Web 模式中实现", body.cmd),
        );
    }
    let _ = &state;
    let provider_id = match body.args.get("providerId").and_then(Value::as_str) {
        Some(value) => value.to_string(),
        None => {
            return json_error(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "缺少 providerId",
            )
        }
    };
    let source_path = match body.args.get("sourcePath").and_then(Value::as_str) {
        Some(value) => value.to_string(),
        None => {
            return json_error(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "缺少 sourcePath",
            )
        }
    };

    let loaded = tokio::task::spawn_blocking(move || {
        crate::session_manager::load_transcript(&provider_id, &source_path)
    })
    .await;

    let stream = async_stream::stream! {
        match loaded {
            Ok(Ok(loaded)) => {
                use crate::session_manager::cache::chunk_ranges;
                use crate::session_manager::model::TranscriptChunk;

                let transcript = loaded.transcript;
                let header = TranscriptChunk::Header {
                    total: transcript.messages.len(),
                    turns: &transcript.turns,
                    cached: loaded.cached,
                    parse_ms: loaded.parse_ms,
                };
                yield Ok::<String, Infallible>(format!(
                    "{}\n",
                    json!({ "type": "message", "message": header })
                ));
                for (start, end) in chunk_ranges(&transcript.message_bytes) {
                    let chunk = TranscriptChunk::Messages {
                        start,
                        messages: &transcript.messages[start..end],
                    };
                    yield Ok(format!(
                        "{}\n",
                        json!({ "type": "message", "message": chunk })
                    ));
                }
                let done = TranscriptChunk::Done {
                    payload_bytes: transcript.approx_bytes as u64,
                };
                yield Ok(format!(
                    "{}\n",
                    json!({ "type": "done", "result": null, "message": done })
                ));
            }
            Ok(Err(message)) => {
                yield Ok(format!(
                    "{}\n",
                    json!({ "type": "error", "error": message })
                ));
            }
            Err(error) => {
                yield Ok(format!(
                    "{}\n",
                    json!({ "type": "error", "error": format!("读取会话失败: {error}") })
                ));
            }
        }
    };

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/x-ndjson")
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| {
            json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "构建流式响应失败",
            )
        })
}

async fn api_not_found() -> Response {
    json_error(StatusCode::NOT_FOUND, "not_found", "接口不存在")
}

async fn export_sql(State(state): State<Arc<HttpState>>) -> Response {
    let db = state.ctx.state.db.clone();
    let result = tokio::task::spawn_blocking(move || db.export_sql_string()).await;
    match result {
        Ok(Ok(sql)) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "application/sql"),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"cc-switch-backup.sql\"",
                ),
            ],
            sql,
        )
            .into_response(),
        Ok(Err(error)) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            error.to_string(),
        ),
        Err(error) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            format!("导出失败: {error}"),
        ),
    }
}

#[derive(Deserialize)]
struct UsageExportRequest {
    format: String,
    scope: String,
    #[serde(default)]
    filters: Option<crate::services::usage_stats::LogFilters>,
}

static USAGE_EXPORT_SEQ: AtomicU64 = AtomicU64::new(0);

async fn export_usage(
    State(state): State<Arc<HttpState>>,
    Json(body): Json<UsageExportRequest>,
) -> Response {
    use crate::services::usage_export::{UsageExportFormat, UsageExportSpec};

    let spec = match UsageExportSpec::new(&body.format, &body.scope, body.filters) {
        Ok(spec) => spec,
        Err(error) => {
            return json_error(StatusCode::BAD_REQUEST, "bad_request", error.to_string())
        }
    };
    let file_name = spec.default_file_name(chrono::Local::now());
    let export_format = spec.format;
    let extension = export_format.extension();
    let content_type = match export_format {
        UsageExportFormat::Xlsx => {
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
        }
        UsageExportFormat::Csv => "text/csv; charset=utf-8",
    };
    let db = state.ctx.state.db.clone();
    let result = tokio::task::spawn_blocking(move || -> Result<(Vec<u8>, u64), crate::error::AppError> {
        let dir = std::env::temp_dir().join("cc-switch-web-exports");
        std::fs::create_dir_all(&dir).map_err(|e| crate::error::AppError::io(&dir, e))?;
        let seq = USAGE_EXPORT_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!(
            "ccsw-export-{}-{seq}.{extension}",
            std::process::id()
        ));
        let outcome = crate::services::usage_export::export_usage_data(&db, &path, &spec)?;
        let bytes = std::fs::read(&path).map_err(|e| crate::error::AppError::io(&path, e))?;
        let _ = std::fs::remove_file(&path);
        Ok((bytes, outcome.record_count))
    })
    .await;
    match result {
        Ok(Ok((bytes, count))) => {
            let mut headers = HeaderMap::new();
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
            if let Ok(value) = HeaderValue::from_str(&format!(
                "attachment; filename=\"{file_name}\""
            )) {
                headers.insert(header::CONTENT_DISPOSITION, value);
            }
            headers.insert(
                header::HeaderName::from_static("x-export-format"),
                HeaderValue::from_static(export_format.as_str()),
            );
            if let Ok(value) = HeaderValue::from_str(&count.to_string()) {
                headers.insert(
                    header::HeaderName::from_static("x-export-record-count"),
                    value,
                );
            }
            (StatusCode::OK, headers, bytes).into_response()
        }
        Ok(Err(error)) => {
            let status = if matches!(error, crate::error::AppError::InvalidInput(_) | crate::error::AppError::Message(_) | crate::error::AppError::Config(_)) {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            };
            json_error(status, "export_failed", error.to_string())
        }
        Err(error) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            format!("导出失败: {error}"),
        ),
    }
}

async fn upload_handler(
    State(state): State<Arc<HttpState>>,
    mut multipart: axum::extract::Multipart,
) -> Response {
    let _ = &state;
    let dir = std::env::temp_dir().join("cc-switch-web-uploads");
    if let Err(error) = tokio::fs::create_dir_all(&dir).await {
        return json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            format!("创建上传目录失败: {error}"),
        );
    }
    loop {
        let field = match multipart.next_field().await {
            Ok(Some(field)) => field,
            Ok(None) => break,
            Err(error) => {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    "bad_request",
                    format!("解析上传内容失败: {error}"),
                )
            }
        };
        if field.name() != Some("file") {
            continue;
        }
        let original = field.file_name().unwrap_or("upload.bin").to_string();
        let safe_name: String = original
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or("upload.bin")
            .chars()
            .map(|c| if c.is_control() { '_' } else { c })
            .collect();
        let data = match field.bytes().await {
            Ok(data) => data,
            Err(error) => {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    "bad_request",
                    format!("读取上传内容失败: {error}"),
                )
            }
        };
        let file_name = format!("{}-{}", uuid::Uuid::new_v4(), safe_name);
        let path = dir.join(file_name);
        if let Err(error) = tokio::fs::write(&path, &data).await {
            return json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                format!("写入上传文件失败: {error}"),
            );
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(
                &path,
                std::fs::Permissions::from_mode(0o600),
            );
        }
        return Json(json!({
            "path": path.to_string_lossy(),
            "size": data.len(),
        }))
        .into_response();
    }
    json_error(StatusCode::BAD_REQUEST, "bad_request", "缺少上传文件")
}

async fn sse(
    State(state): State<Arc<HttpState>>,
) -> Sse<impl futures::Stream<Item = Result<Event, Infallible>>> {
    let mut receiver = state.ctx.events.subscribe();
    let stream = async_stream::stream! {
        let mut heartbeat = tokio::time::interval(Duration::from_secs(20));
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = heartbeat.tick() => {
                    yield Ok(Event::default().comment("heartbeat"));
                }
                message = receiver.recv() => {
                    match message {
                        Ok(data) => yield Ok(Event::default().data(data)),
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            let data = json!({
                                "event": "resync",
                                "payload": { "skipped": skipped },
                            })
                            .to_string();
                            yield Ok(Event::default().data(data));
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
    };
    Sse::new(stream).keep_alive(KeepAlive::default())
}

fn build_csp(index_path: &Path) -> Option<String> {
    let html = std::fs::read_to_string(index_path).ok()?;
    let script_tag = regex::Regex::new(r"(?s)<script([^>]*)>(.*?)</script>").ok()?;
    let mut script_sources = vec!["'self'".to_string()];
    for capture in script_tag.captures_iter(&html) {
        let attributes = capture.get(1).map(|m| m.as_str()).unwrap_or("");
        if attributes.split_whitespace().any(|attr| {
            attr.to_ascii_lowercase().starts_with("src=")
                || attr.to_ascii_lowercase().starts_with("src =")
        }) {
            continue;
        }
        let content = capture.get(2).map(|m| m.as_str()).unwrap_or("");
        if content.trim().is_empty() {
            continue;
        }
        let digest = Sha256::digest(content.as_bytes());
        let hash = base64::engine::general_purpose::STANDARD.encode(digest);
        script_sources.push(format!("'sha256-{hash}'"));
    }
    Some(format!(
        "default-src 'self'; script-src {}; style-src 'self' 'unsafe-inline'; \
         img-src 'self' data: blob: https:; font-src 'self' data:; \
         connect-src 'self' https://models.dev; \
         frame-ancestors 'none'; base-uri 'self'; form-action 'self'",
        script_sources.join(" ")
    ))
}

#[cfg(test)]
mod update_check_tests {
    use super::*;

    #[test]
    fn parses_web_release_tags() {
        assert_eq!(
            version_from_web_tag("web-v4.0.65").as_deref(),
            Some("4.0.65")
        );
        assert_eq!(version_from_web_tag("v4.0.23").as_deref(), Some("4.0.23"));
        assert!(version_from_web_tag("latest").is_none());
        assert!(version_from_web_tag("web-v").is_none());
    }

    #[test]
    fn compares_numeric_version_parts() {
        assert_eq!(
            compare_version_parts("4.0.10", "4.0.9"),
            Some(std::cmp::Ordering::Greater)
        );
        assert_eq!(
            compare_version_parts("4.0.65", "4.0.65"),
            Some(std::cmp::Ordering::Equal)
        );
        assert_eq!(
            compare_version_parts("4.1.0", "4.0.99"),
            Some(std::cmp::Ordering::Greater)
        );
        assert_eq!(
            compare_version_parts("4.0.65-beta.1", "4.0.65"),
            Some(std::cmp::Ordering::Equal)
        );
    }

    #[test]
    fn reads_release_json_with_url_fallback() {
        let github = json!({
            "tag_name": "web-v4.0.65",
            "body": "notes",
            "published_at": "2026-12-29T01:40:55Z",
            "html_url": "https://github.com/dowdsa/cc-switch-web/releases/tag/web-v4.0.65"
        });
        let release = release_from_json(&github, "https://fallback/tag").unwrap();
        assert_eq!(release.version, "4.0.65");
        assert_eq!(release.notes.as_deref(), Some("notes"));
        assert_eq!(
            release.release_url,
            "https://github.com/dowdsa/cc-switch-web/releases/tag/web-v4.0.65"
        );

        let gitee = json!({
            "tag_name": "web-v4.0.65",
            "created_at": "2026-12-29T09:41:13+08:00",
            "html_url": null
        });
        let release = release_from_json(&gitee, "https://gitee.com/x/releases/tag").unwrap();
        assert_eq!(
            release.release_url,
            "https://gitee.com/x/releases/tag/web-v4.0.65"
        );
    }
}

#[cfg(test)]
mod stepcode_state_tests {
    use super::*;
    use crate::stepcode_config::test_support::TestAgentDir;
    use crate::test_support::EnvVars;
    use serial_test::serial;

    struct Fixture {
        _agent: TestAgentDir,
        _env: EnvVars,
        root: std::path::PathBuf,
    }

    fn fixture() -> Fixture {
        let agent = TestAgentDir::new();
        let env = EnvVars::new()
            .remove("STEPCODE_AUTH_PATH")
            .remove("STEPCODE_CONFIG_DIR")
            .remove("STEP_CODING_AGENT_DIR");
        let root = crate::stepcode_config::get_stepcode_config_root().unwrap();
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("models.json"),
            r#"{"providers":{"custom":{"models":[{"id":"step-5"}]}}}"#,
        )
        .unwrap();
        Fixture {
            _agent: agent,
            _env: env,
            root,
        }
    }

    #[test]
    #[serial]
    fn stepcode_state_omits_default_model_key_when_native_defaults_missing() {
        let f = fixture();
        let payload = stepcode_current_state_payload().expect("payload");
        assert_eq!(payload["enabledProviderIds"], json!(["custom"]));
        assert_eq!(payload["defaultProviderId"], Value::Null);
        assert!(
            payload.get("defaultModel").is_none(),
            "defaultModel must be omitted when None: {payload}"
        );
        assert!(payload["nativeAuthProviderIds"].is_array());
        assert!(payload["reservedDefaultModelIds"].is_array());
        assert!(!f.root.join("config.toml").exists());
    }

    #[test]
    #[serial]
    fn stepcode_state_includes_default_model_key_when_configured() {
        let f = fixture();
        std::fs::write(
            f.root.join("config.toml"),
            "defaultProvider = \"custom\"\ndefaultModel = \"step-5\"\n",
        )
        .unwrap();
        let payload = stepcode_current_state_payload().expect("payload");
        assert_eq!(payload["defaultProviderId"], json!("custom"));
        assert_eq!(payload["defaultModel"], json!("step-5"));
    }

    #[test]
    #[serial]
    fn stepcode_state_degrades_without_default_model_when_config_toml_is_corrupt() {
        let f = fixture();
        std::fs::write(f.root.join("config.toml"), "defaultProvider = [\n").unwrap();
        let payload = stepcode_current_state_payload()
            .expect("corrupt config must degrade, not fail");
        assert_eq!(payload["enabledProviderIds"], json!(["custom"]));
        assert_eq!(payload["defaultProviderId"], Value::Null);
        assert!(
            payload.get("defaultModel").is_none(),
            "defaultModel must be omitted when config.toml is corrupt: {payload}"
        );
    }
}
