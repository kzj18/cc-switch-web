//! 旧 `cc-switch-web` REST 契约处理器。
//!
//! 所有 handler 只做参数解析、service/DB 转发与 HTTP 状态映射；认证与 CSRF 由
//! [`super::auth::require_compat_auth`] 统一完成。

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::app_config::{McpAppPatch, McpApps};
use crate::error::AppError;
use crate::services::{McpService, ProviderService};
use crate::web::server::HttpState;
use crate::{AppType, McpServer, Provider};

use super::error_response;

/// `AppError` → HTTP 响应（状态码映射沿用旧 REST 兼容层：
/// Conflict→409，InvalidInput/Config/McpValidation/Localized→400，其余→500 且隐藏内部细节）。
fn app_error(err: AppError) -> Response {
    let (status, code) = match &err {
        AppError::Conflict(_) => (StatusCode::CONFLICT, "conflict"),
        AppError::InvalidInput(_)
        | AppError::Config(_)
        | AppError::McpValidation(_)
        | AppError::Localized { .. } => (StatusCode::BAD_REQUEST, "bad_request"),
        _ => (StatusCode::INTERNAL_SERVER_ERROR, "internal_error"),
    };
    let message = if status == StatusCode::INTERNAL_SERVER_ERROR {
        log::error!("toolbox_compat: {err}");
        "Internal server error".to_string()
    } else {
        err.to_string()
    };
    error_response(status, code, message)
}

fn parse_app(raw: &str) -> Result<AppType, Response> {
    let normalized = match raw.trim().to_ascii_lowercase().as_str() {
        "omo" | "omo-slim" => "opencode".to_string(),
        other => other.to_string(),
    };
    normalized.parse::<AppType>().map_err(|_| {
        error_response(
            StatusCode::BAD_REQUEST,
            "bad_request",
            format!("Unsupported app id: {raw}"),
        )
    })
}

/// MCP per-client override 与开关接口放行全部支持 MCP 的应用（与 `McpApps::ORDER` 一致，
/// `omo`/`omo-slim` 归一到 `opencode`；排除 `openclaw` 与 `claude-desktop`）。
fn parse_mcp_app(raw: &str) -> Result<AppType, Response> {
    let app = parse_app(raw)?;
    if McpApps::supports(&app) {
        Ok(app)
    } else {
        Err(error_response(
            StatusCode::BAD_REQUEST,
            "bad_request",
            format!("Unsupported MCP client: {raw}"),
        ))
    }
}

pub(super) async fn capabilities() -> Json<Value> {
    let mcp_apps = McpApps::ids();
    let mut apps = mcp_apps.clone();
    apps.extend(["claude-desktop", "openclaw", "omo", "omo-slim"]);
    let mut app_features = serde_json::Map::new();
    for app_id in &mcp_apps {
        if let Ok(app) = app_id.parse::<AppType>() {
            let spec = app.spec();
            let mut entry = json!({
                "providers": true,
                "prompts": matches!(app, AppType::Claude | AppType::Codex | AppType::Gemini | AppType::OpenCode),
                "mcp": true,
                "skills": true,
                "usage": matches!(app, AppType::Claude | AppType::Codex | AppType::Gemini | AppType::OpenCode),
                "sessions": matches!(app, AppType::Claude | AppType::Codex | AppType::Gemini | AppType::OpenCode | AppType::Agy),
                "localRouting": spec.local_proxy,
                "additiveProviderMode": spec.additive,
                "hostManaged": true
            });
            if app == AppType::OpenCode {
                entry["configVersions"] = json!([1, 2]);
            }
            app_features.insert((*app_id).to_string(), entry);
        }
    }
    app_features.insert(
        "claude-desktop".to_string(),
        json!({
            "providers": true,
            "prompts": false,
            "mcp": false,
            "skills": false,
            "usage": false,
            "sessions": false,
            "localRouting": true,
            "additiveProviderMode": false,
            "hostManaged": true
        }),
    );
    app_features.insert(
        "openclaw".to_string(),
        json!({
            "providers": true,
            "prompts": false,
            "mcp": false,
            "skills": false,
            "usage": false,
            "sessions": true,
            "localRouting": false,
            "additiveProviderMode": true,
            "hostManaged": true
        }),
    );
    app_features.insert(
        "omo".to_string(),
        json!({
            "providers": true,
            "prompts": false,
            "mcp": true,
            "skills": true,
            "usage": false,
            "sessions": false,
            "localRouting": false,
            "additiveProviderMode": false,
            "hostManaged": true
        }),
    );
    app_features.insert(
        "omo-slim".to_string(),
        json!({
            "providers": true,
            "prompts": false,
            "mcp": true,
            "skills": true,
            "usage": false,
            "sessions": false,
            "localRouting": false,
            "additiveProviderMode": false,
            "hostManaged": true
        }),
    );
    Json(json!({
        "runtime": "web",
        "host": "server",
        "apps": apps,
        "mcpApps": mcp_apps,
        "features": {
            "directoryPicker": false,
            "openExternal": true,
            "endpointTest": false,
            "workspace": true,
            "subscriptionQuota": true,
            "tray": false,
            "terminalLaunch": false,
            "configDirOverride": false,
            "fileDialogs": false,
            "sessionManager": true,
            "usageDashboard": true,
            "environmentManagement": false,
            "appUpdate": false,
            "portableMode": false,
            "claudePluginIntegration": false
        },
        "appFeatures": app_features,
        "mcpAppOverrideVersion": 1
    }))
}

pub(super) async fn csrf_token(State(state): State<Arc<HttpState>>) -> Response {
    let Some(token) = super::auth::service_token(&state) else {
        return error_response(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "未配置 service token",
        );
    };
    Json(json!({ "csrfToken": super::auth::csrf_token_for(&token) })).into_response()
}

// ---------------------------------------------------------------------------
// 供应商（旧 REST 契约）
// ---------------------------------------------------------------------------

pub(super) async fn list_providers(
    State(state): State<Arc<HttpState>>,
    Path(app): Path<String>,
) -> Response {
    let app = match parse_app(&app) {
        Ok(app) => app,
        Err(response) => return response,
    };
    match ProviderService::list(&state.ctx.state, app) {
        Ok(providers) => Json(providers).into_response(),
        Err(err) => app_error(err),
    }
}

pub(super) async fn current_provider(
    State(state): State<Arc<HttpState>>,
    Path(app): Path<String>,
) -> Response {
    let app = match parse_app(&app) {
        Ok(app) => app,
        Err(response) => return response,
    };
    match ProviderService::current(&state.ctx.state, app) {
        Ok(current) => Json(current).into_response(),
        Err(err) => app_error(err),
    }
}

pub(super) async fn read_live_provider_settings(Path(app): Path<String>) -> Response {
    let app = match parse_app(&app) {
        Ok(app) => app,
        Err(response) => return response,
    };
    match ProviderService::read_live_settings(app) {
        Ok(settings) => Json(settings).into_response(),
        Err(err) => app_error(err),
    }
}

/// POST `/api/providers/:app`：按 ID upsert 单个 provider。
///
/// 契约（ai-config-sync §4.1）：只写数据库行，不切当前、不写 live、不触发 `sync_all_enabled`、
/// 不重放 MCP；随后 `GET /providers/:app` 必须读回与请求完全一致的对象，因此这里直接按传入
/// `Provider` 落库（不做会改写 `meta`/`settingsConfig` 的规范化）。
pub(super) async fn upsert_provider(
    State(state): State<Arc<HttpState>>,
    Path(app): Path<String>,
    Json(provider): Json<Provider>,
) -> Response {
    upsert_provider_impl(&state, &app, provider)
}

/// POST `/api/v2/opencode/providers`：OpenCode 原生 v2 provider 的同一 upsert 语义。
pub(super) async fn upsert_opencode_v2_provider(
    State(state): State<Arc<HttpState>>,
    Json(provider): Json<Provider>,
) -> Response {
    upsert_provider_impl(&state, "opencode", provider)
}

fn upsert_provider_impl(state: &HttpState, raw_app: &str, provider: Provider) -> Response {
    let app = match parse_app(raw_app) {
        Ok(app) => app,
        Err(response) => return response,
    };
    if provider.id.trim().is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "provider id is required",
        );
    }
    match state.ctx.state.db.save_provider(&app, &provider) {
        Ok(()) => Json(true).into_response(),
        Err(err) => app_error(err),
    }
}

pub(super) async fn opencode_default_model() -> Response {
    match crate::opencode_config::get_default_model() {
        Ok(model) => Json(model).into_response(),
        Err(err) => app_error(err),
    }
}

#[derive(Deserialize)]
pub(super) struct OpenCodeDefaultModelPayload {
    model: String,
}

pub(super) async fn set_opencode_default_model(
    Json(payload): Json<OpenCodeDefaultModelPayload>,
) -> Response {
    match crate::opencode_config::set_default_model(&payload.model) {
        Ok(()) => Json(true).into_response(),
        Err(err) => app_error(err),
    }
}

/// POST `/api/providers/sync-current`：重投影当前供应商到 live，并从统一 `mcp.servers`
/// 重新投影所有启用的 MCP（复用 farion `sync_current_to_live`：providers + MCP + skills）。
pub(super) async fn sync_current_providers_live(State(state): State<Arc<HttpState>>) -> Response {
    match ProviderService::sync_current_to_live(&state.ctx.state) {
        Ok(()) => Json(json!({
            "success": true,
            "message": "Live configuration synchronized"
        }))
        .into_response(),
        Err(err) => app_error(err),
    }
}

// ---------------------------------------------------------------------------
// MCP（旧形状 + per-client override）
// ---------------------------------------------------------------------------

pub(super) async fn list_mcp_servers(State(state): State<Arc<HttpState>>) -> Response {
    // 与旧 REST 一致返回可读的服务器对象 `{id: McpServer}`；读不出来的坏行不在这里返回，
    // 但也不让整张表因一行损坏而失败（矩阵/同步客户端只关心有效定义）。
    match state.ctx.state.db.get_mcp_server_rows() {
        Ok(rows) => Json(rows.readable).into_response(),
        Err(err) => app_error(err),
    }
}

pub(super) async fn update_mcp_server(
    State(state): State<Arc<HttpState>>,
    Path(id): Path<String>,
    Json(mut server): Json<McpServer>,
) -> Response {
    if server.id.is_empty() {
        server.id = id;
    } else if server.id != id {
        return error_response(StatusCode::BAD_REQUEST, "bad_request", "server id mismatch");
    }
    match McpService::upsert_server(&state.ctx.state, server) {
        Ok(()) => Json(true).into_response(),
        Err(err) => app_error(err),
    }
}

pub(super) async fn update_opencode_v2_mcp_server(
    state: State<Arc<HttpState>>,
    id: Path<String>,
    server: Json<McpServer>,
) -> Response {
    update_mcp_server(state, id, server).await
}

#[derive(Deserialize)]
pub(super) struct ToggleAppPayload {
    pub enabled: bool,
}

pub(super) async fn toggle_mcp_app(
    State(state): State<Arc<HttpState>>,
    Path((id, app)): Path<(String, String)>,
    Json(payload): Json<ToggleAppPayload>,
) -> Response {
    let app = match parse_mcp_app(&app) {
        Ok(app) => app,
        Err(response) => return response,
    };
    match McpService::toggle_app_locked(&state.ctx.state, &id, app, payload.enabled).await {
        Ok(()) => Json(true).into_response(),
        Err(err) => app_error(err),
    }
}

pub(super) async fn toggle_opencode_v2_mcp_server(
    State(state): State<Arc<HttpState>>,
    Path(id): Path<String>,
    Json(payload): Json<ToggleAppPayload>,
) -> Response {
    match McpService::toggle_app_locked(&state.ctx.state, &id, AppType::OpenCode, payload.enabled)
        .await
    {
        Ok(()) => Json(true).into_response(),
        Err(err) => app_error(err),
    }
}

pub(super) async fn list_mcp_app_overrides(State(state): State<Arc<HttpState>>) -> Response {
    match McpService::app_overrides(&state.ctx.state) {
        Ok(overrides) => Json(overrides).into_response(),
        Err(err) => app_error(err),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct McpAppOverrideWrite {
    expected_server: Value,
    expected_enabled: bool,
    #[serde(default)]
    expected_override: Option<McpAppPatch>,
    #[serde(default)]
    patch: Option<McpAppPatch>,
}

pub(super) async fn update_mcp_app_override(
    State(state): State<Arc<HttpState>>,
    Path((id, app)): Path<(String, String)>,
    Json(input): Json<McpAppOverrideWrite>,
) -> Response {
    let app = match parse_mcp_app(&app) {
        Ok(app) => app,
        Err(response) => return response,
    };
    match McpService::set_app_override(
        &state.ctx.state,
        &id,
        app,
        input.expected_server,
        input.expected_enabled,
        input.expected_override,
        input.patch,
    ) {
        Ok(()) => Json(true).into_response(),
        Err(err) => app_error(err),
    }
}
