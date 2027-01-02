//! Toolbox 兼容层黑盒 HTTP 契约测试。
//!
//! 全部通过生产 `build_app` 组装的路由（`security_headers` + `/api` 路由 + Toolbox 兼容层中间件 +
//! 真实 service / SQLite 内存库 / 临时 HOME 下的 live 配置文件）发起 HTTP 级请求（tower `oneshot`），
//! 只观察 HTTP 状态码、响应头和 JSON 响应体，不直接调用 handler。

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{header, HeaderMap, Method, Request, StatusCode};
use axum::Router;
use base64::Engine as _;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use serial_test::serial;
use tower::util::ServiceExt;

use crate::database::Database;
use crate::store::AppState;
use crate::test_support::{EnvVars, TempUserHome};
use crate::web::rpc::WebCtx;
use crate::web::server::test_support::test_app;

const SERVICE_TOKEN: &str = "contract-test-service-token-0123456789";

fn local_peer() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 41001))
}

fn remote_peer() -> SocketAddr {
    SocketAddr::from(([10, 0, 0, 8], 41001))
}

fn basic(username: &str, password: &str) -> String {
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("{username}:{password}"))
    )
}

fn build_ctx(config_dir: &Path) -> Arc<WebCtx> {
    let db = Arc::new(Database::memory().expect("in-memory database"));
    let state = AppState::new(db);
    let auth = crate::web::auth::AuthStore::init(&config_dir.join("web")).expect("auth store");
    let dir = config_dir.to_path_buf();
    Arc::new(WebCtx {
        state,
        auth,
        events: crate::web::events::EventBus::new(16),
        config_dir: dir.clone(),
        skills: Arc::new(crate::services::SkillService::new()),
        copilot: Arc::new(tokio::sync::RwLock::new(
            crate::proxy::providers::copilot_auth::CopilotAuthManager::new(dir.clone()),
        )),
        xai: Arc::new(tokio::sync::RwLock::new(
            crate::proxy::providers::xai_oauth_auth::XaiOAuthManager::new(dir.clone()),
        )),
        kimi: crate::services::kimi_oauth::KimiOAuthManager::default(),
        agy: Arc::new(crate::services::agy_account::AgyAccountManager::new(
            dir.clone(),
        )),
        claude_accounts: Arc::new(
            crate::services::claude_account::ClaudeAccountManager::new(dir.clone()),
        ),
        codebuddy_accounts: Arc::new(
            crate::services::codebuddy_account::CodebuddyAccountManager::new(dir.clone()),
        ),
        qoder_auth: crate::commands::QoderAuthState::default(),
        desktop_apps: crate::services::desktop_app::DesktopApps::default(),
        stepcode_accounts: Arc::new(
            crate::services::stepcode_account::StepCodeAccountManager::new(dir.clone()),
        ),
        grokbuild_desktop_accounts: Arc::new(
            crate::services::grokbuild_desktop_account::GrokBuildDesktopAccountManager::new(dir),
        ),
    })
}

struct TestEnv {
    _home: TempUserHome,
    _env: EnvVars,
    home_path: PathBuf,
    app: Router,
    ctx: Arc<WebCtx>,
}

impl TestEnv {
    fn new() -> Self {
        let home = TempUserHome::new();
        let env = EnvVars::new()
            .set("CC_SWITCH_WEB_SERVICE_TOKEN", SERVICE_TOKEN)
            .remove("CC_SWITCH_WEB_COMPAT_ALLOW_REMOTE")
            .remove("STEPCODE_AUTH_PATH")
            .remove("STEPCODE_CONFIG_DIR")
            .remove("STEP_CODING_AGENT_DIR");
        let _ = crate::settings::reload_settings();
        let home_path = home.path().to_path_buf();
        let config_dir = home_path.join(".cc-switch");
        std::fs::create_dir_all(&config_dir).expect("create config dir");
        let ctx = build_ctx(&config_dir);
        let _ = ctx.auth.ensure_setup_token();
        let app = test_app(ctx.clone());
        Self {
            _home: home,
            _env: env,
            home_path,
            app,
            ctx,
        }
    }

    fn auth_header(&self) -> (String, String) {
        (
            header::AUTHORIZATION.as_str().to_string(),
            basic("toolbox", SERVICE_TOKEN),
        )
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        extra_headers: &[(&str, String)],
        body: Option<Value>,
        peer: SocketAddr,
    ) -> (StatusCode, HeaderMap, Value) {
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header(header::CONTENT_TYPE, "application/json");
        for (name, value) in extra_headers {
            builder = builder.header(*name, value);
        }
        let request_body = match body {
            Some(value) => Body::from(value.to_string()),
            None => Body::empty(),
        };
        let mut request = builder.body(request_body).expect("build request");
        request.extensions_mut().insert(ConnectInfo(peer));
        let response = self.app.clone().oneshot(request).await.expect("oneshot");
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("collect body")
            .to_bytes();
        let json = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap_or(Value::Null)
        };
        (status, headers, json)
    }

    async fn get(&self, path: &str) -> (StatusCode, HeaderMap, Value) {
        let auth = self.auth_header();
        self.send(Method::GET, path, &[(&auth.0, auth.1)], None, local_peer())
            .await
    }

    async fn csrf_token(&self) -> String {
        let (status, _, body) = self.get("/api/system/csrf-token").await;
        assert_eq!(status, StatusCode::OK, "csrf-token response: {body}");
        body["csrfToken"]
            .as_str()
            .expect("csrfToken string")
            .to_string()
    }

    async fn write(&self, method: Method, path: &str, body: Value) -> (StatusCode, Value) {
        let auth = self.auth_header();
        let csrf = self.csrf_token().await;
        let (status, _, response) = self
            .send(
                method,
                path,
                &[
                    (&auth.0, auth.1),
                    ("X-CSRF-Token", csrf),
                ],
                Some(body),
                local_peer(),
            )
            .await;
        (status, response)
    }
}

#[tokio::test]
#[serial]
async fn compat_auth_requires_basic_and_loopback_and_keeps_security_headers() {
    let env = TestEnv::new();

    // 无凭证 → 401 + WWW-Authenticate
    let (status, headers, body) = env
        .send(Method::GET, "/api/capabilities", &[], None, local_peer())
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(headers.get(header::WWW_AUTHENTICATE).is_some());
    assert_eq!(body["error"]["code"], "unauthorized");

    // 错误密码 → 401
    let (status, _, _) = env
        .send(
            Method::GET,
            "/api/capabilities",
            &[(
                header::AUTHORIZATION.as_str(),
                basic("toolbox", "wrong-token"),
            )],
            None,
            local_peer(),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // 正确 Basic → 200，返回能力声明并保留 security_headers
    let (status, headers, body) = env.get("/api/capabilities").await;
    assert_eq!(status, StatusCode::OK, "capabilities: {body}");
    assert_eq!(body["runtime"], "web");
    assert_eq!(body["host"], "server");
    assert_eq!(
        body["appFeatures"]["opencode"]["configVersions"],
        json!([1, 2])
    );
    assert_eq!(body["appFeatures"]["opencode"]["additiveProviderMode"], true);
    assert_eq!(body["mcpAppOverrideVersion"], 1);
    let mcp_apps = body["mcpApps"].as_array().expect("mcpApps array");
    assert_eq!(mcp_apps.len(), 18, "mcpApps: {mcp_apps:?}");
    for required in ["claude", "codex", "gemini", "opencode", "agy", "dsh", "workbuddy", "codebuddy"] {
        assert!(
            mcp_apps.iter().any(|item| item == required),
            "missing {required} in mcpApps: {mcp_apps:?}"
        );
    }
    assert!(!mcp_apps.iter().any(|item| item == "openclaw" || item == "claude-desktop"));
    assert_eq!(
        headers
            .get("x-content-type-options")
            .and_then(|value| value.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        headers
            .get("x-frame-options")
            .and_then(|value| value.to_str().ok()),
        Some("DENY")
    );
    assert_eq!(
        headers
            .get("referrer-policy")
            .and_then(|value| value.to_str().ok()),
        Some("no-referrer")
    );

    // 非回环 peer：即使凭证正确也 403
    let auth = env.auth_header();
    let (status, _, body) = env
        .send(
            Method::GET,
            "/api/capabilities",
            &[(&auth.0, auth.1)],
            None,
            remote_peer(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], "forbidden");

    // service token 未配置：失败关闭（401），不因文件缺失而放行
    std::env::remove_var("CC_SWITCH_WEB_SERVICE_TOKEN");
    let (status, _, _) = env.get("/api/capabilities").await;
    std::env::set_var("CC_SWITCH_WEB_SERVICE_TOKEN", SERVICE_TOKEN);
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
#[serial]
async fn compat_writes_require_csrf_and_provider_contract_roundtrips() {
    let env = TestEnv::new();
    let auth = env.auth_header();
    let provider = json!({
        "id": "claude_p1",
        "name": "Claude P1",
        "settingsConfig": {
            "env": {
                "ANTHROPIC_BASE_URL": "https://example.invalid",
                "ANTHROPIC_AUTH_TOKEN": "sk-contract-test"
            }
        },
        "meta": {},
        "inFailoverQueue": false
    });

    // 写请求缺 CSRF → 403 csrf
    let (status, _, body) = env
        .send(
            Method::POST,
            "/api/providers/claude",
            &[(&auth.0, auth.1.clone())],
            Some(provider.clone()),
            local_peer(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], "csrf");

    // 错误 CSRF → 403
    let (status, _, _) = env
        .send(
            Method::POST,
            "/api/providers/claude",
            &[(&auth.0, auth.1.clone()), ("X-CSRF-Token", "deadbeef".into())],
            Some(provider.clone()),
            local_peer(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // 正确 Basic + CSRF → 200 true
    let (status, body) = env
        .write(Method::POST, "/api/providers/claude", provider.clone())
        .await;
    assert_eq!(status, StatusCode::OK, "upsert provider: {body}");
    assert_eq!(body, json!(true));

    // GET 列表回读必须与提交对象完全一致
    let (status, _, listed) = env.get("/api/providers/claude").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed["claude_p1"], provider);

    // GET current 返回字符串
    let (status, _, current) = env.get("/api/providers/claude/current").await;
    assert_eq!(status, StatusCode::OK);
    assert!(current.is_string(), "current provider: {current}");

    // OpenCode：v2 providers upsert 回读 + default-model GET/PUT
    let opencode_dir = env.home_path.join(".config").join("opencode");
    std::fs::create_dir_all(&opencode_dir).expect("opencode dir");
    std::fs::write(
        opencode_dir.join("opencode.json"),
        r#"{"model":"provider-a/model-a"}"#,
    )
    .expect("opencode.json");

    let (status, _, model) = env.get("/api/providers/opencode/default-model").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(model, json!("provider-a/model-a"));

    let (status, body) = env
        .write(
            Method::PUT,
            "/api/providers/opencode/default-model",
            json!({ "model": "provider-b/model-b" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "set default model: {body}");
    assert_eq!(body, json!(true));
    let (_, _, model) = env.get("/api/providers/opencode/default-model").await;
    assert_eq!(model, json!("provider-b/model-b"));

    let opencode_provider = json!({
        "id": "provider-b",
        "name": "Provider B",
        "settingsConfig": {
            "npm": "@ai-sdk/openai-compatible",
            "options": { "baseURL": "https://example.invalid/v1", "apiKey": "sk-v2" },
            "models": { "model-b": { "name": "Model B" } }
        },
        "meta": { "opencodeConfigFormat": "v2" },
        "inFailoverQueue": false
    });
    let (status, body) = env
        .write(
            Method::POST,
            "/api/v2/opencode/providers",
            opencode_provider.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "upsert opencode v2: {body}");
    assert_eq!(body, json!(true));
    let (_, _, listed) = env.get("/api/providers/opencode").await;
    assert_eq!(listed["provider-b"], opencode_provider);
}

#[tokio::test]
#[serial]
async fn compat_mcp_shapes_toggle_and_override_optimistic_lock() {
    let env = TestEnv::new();
    let home = &env.home_path;
    std::fs::create_dir_all(home.join(".codex")).unwrap();
    std::fs::write(home.join(".codex/config.toml"), "").unwrap();
    std::fs::create_dir_all(home.join(".gemini")).unwrap();
    std::fs::write(home.join(".gemini/settings.json"), "{}").unwrap();
    let opencode_dir = home.join(".config/opencode");
    std::fs::create_dir_all(&opencode_dir).unwrap();
    std::fs::write(
        opencode_dir.join("opencode.json"),
        r#"{"mcp":{"servers":{}}}"#,
    )
    .unwrap();

    let server_spec = json!({
        "type": "stdio",
        "command": "npx",
        "args": ["-y", "echo-mcp"]
    });
    let definition = json!({
        "id": "echo",
        "name": "Echo",
        "server": server_spec,
        "apps": { "claude": true, "codex": false, "gemini": false, "opencode": false }
    });

    // PUT /api/mcp/servers/:id
    let (status, body) = env
        .write(Method::PUT, "/api/mcp/servers/echo", definition.clone())
        .await;
    assert_eq!(status, StatusCode::OK, "put mcp server: {body}");
    assert_eq!(body, json!(true));

    // GET /api/mcp/servers 旧形状：{id: {id,name,server,apps{claude,codex,gemini,opencode}}}
    let (status, _, listed) = env.get("/api/mcp/servers").await;
    assert_eq!(status, StatusCode::OK);
    let echo = &listed["echo"];
    assert_eq!(echo["id"], "echo");
    assert_eq!(echo["name"], "Echo");
    assert_eq!(echo["server"], server_spec);
    for app in ["claude", "codex", "gemini", "opencode"] {
        assert!(
            echo["apps"][app].is_boolean(),
            "apps.{app} must be bool: {echo}"
        );
    }
    assert_eq!(echo["apps"]["claude"], true);
    assert_eq!(echo["apps"]["opencode"], false);

    // POST /api/mcp/servers/:id/apps/:app 开关
    let (status, body) = env
        .write(
            Method::POST,
            "/api/mcp/servers/echo/apps/gemini",
            json!({ "enabled": true }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "toggle gemini: {body}");
    assert_eq!(body, json!(true));
    let (_, _, listed) = env.get("/api/mcp/servers").await;
    assert_eq!(listed["echo"]["apps"]["gemini"], true);

    // app-overrides 初始为空对象
    let (status, _, overrides) = env.get("/api/v1/mcp/app-overrides").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(overrides, json!({}));

    // PUT app-override（乐观锁字段齐全）→ true
    let patch = json!({ "env": { "CLAUDE_ONLY": "1" } });
    let (status, body) = env
        .write(
            Method::PUT,
            "/api/v1/mcp/servers/echo/app-overrides/claude",
            json!({
                "expected_server": server_spec,
                "expected_enabled": true,
                "expected_override": null,
                "patch": patch
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "set override: {body}");
    assert_eq!(body, json!(true));
    let (_, _, overrides) = env.get("/api/v1/mcp/app-overrides").await;
    assert_eq!(
        overrides,
        json!({ "echo": { "claude": { "env": { "CLAUDE_ONLY": "1" } } } })
    );

    // 旧的 expected_override 再次提交 → 409 乐观锁冲突
    let (status, body) = env
        .write(
            Method::PUT,
            "/api/v1/mcp/servers/echo/app-overrides/claude",
            json!({
                "expected_server": server_spec,
                "expected_enabled": true,
                "expected_override": null,
                "patch": { "env": { "CLAUDE_ONLY": "2" } }
            }),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "stale override: {body}");
    assert_eq!(body["error"]["code"], "conflict");

    // 携带正确 expected_override 更新 → true
    let (status, body) = env
        .write(
            Method::PUT,
            "/api/v1/mcp/servers/echo/app-overrides/claude",
            json!({
                "expected_server": server_spec,
                "expected_enabled": true,
                "expected_override": patch,
                "patch": { "env": { "CLAUDE_ONLY": "2" } }
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "update override: {body}");
    assert_eq!(body, json!(true));

    // 关闭 claude 后，用旧的 expected_enabled=true 提交 override → 409
    let (status, body) = env
        .write(
            Method::POST,
            "/api/mcp/servers/echo/apps/claude",
            json!({ "enabled": false }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "toggle claude off: {body}");
    let (status, body) = env
        .write(
            Method::PUT,
            "/api/v1/mcp/servers/echo/app-overrides/claude",
            json!({
                "expected_server": server_spec,
                "expected_enabled": true,
                "expected_override": { "env": { "CLAUDE_ONLY": "2" } },
                "patch": { "env": { "CLAUDE_ONLY": "3" } }
            }),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "stale enabled flag: {body}");

    // 非法字段 / 不支持客户端 → 400
    let (status, _) = env
        .write(
            Method::PUT,
            "/api/v1/mcp/servers/echo/app-overrides/claude",
            json!({
                "expected_server": server_spec,
                "expected_enabled": false,
                "expected_override": { "env": { "CLAUDE_ONLY": "2" } },
                "patch": { "id": "hijack" }
            }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = env
        .write(
            Method::PUT,
            "/api/v1/mcp/servers/echo/app-overrides/unknown-cli",
            json!({
                "expected_server": server_spec,
                "expected_enabled": false,
                "expected_override": null,
                "patch": { "env": { "X": "1" } }
            }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // OpenCode 原生 v2：PUT /v2/opencode/mcp/servers/:id 开启后写入 mcp.servers
    let definition_v2 = json!({
        "id": "echo",
        "name": "Echo",
        "server": server_spec,
        "apps": { "claude": false, "codex": false, "gemini": true, "opencode": true }
    });
    let (status, body) = env
        .write(
            Method::PUT,
            "/api/v2/opencode/mcp/servers/echo",
            definition_v2,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "put opencode v2 mcp: {body}");
    assert_eq!(body, json!(true));

    // OpenCode override：patch timeout 应落到 opencode.json 的原生 mcp.servers.echo
    let (status, body) = env
        .write(
            Method::PUT,
            "/api/v1/mcp/servers/echo/app-overrides/opencode",
            json!({
                "expected_server": server_spec,
                "expected_enabled": true,
                "expected_override": null,
                "patch": { "timeout": 42 }
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "set opencode override: {body}");
    let opencode_text =
        std::fs::read_to_string(opencode_dir.join("opencode.json")).expect("read opencode.json");
    let opencode_json: Value = serde_json::from_str(&opencode_text).expect("parse opencode.json");
    assert_eq!(
        opencode_json["mcp"]["servers"]["echo"]["timeout"],
        json!(42),
        "opencode.json: {opencode_json}"
    );

    // POST /v2/opencode/mcp/servers/:id/enabled 关闭 → true，API 回读 opencode=false
    let (status, body) = env
        .write(
            Method::POST,
            "/api/v2/opencode/mcp/servers/echo/enabled",
            json!({ "enabled": false }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "toggle opencode v2: {body}");
    assert_eq!(body, json!(true));
    let (_, _, listed) = env.get("/api/mcp/servers").await;
    assert_eq!(listed["echo"]["apps"]["opencode"], false);

    // 扩展应用（dsh / agy / workbuddy / codebuddy）：支持 toggle 与 app-override 乐观锁
    for app in ["dsh", "agy", "workbuddy", "codebuddy"] {
        let (status, body) = env
            .write(
                Method::POST,
                &format!("/api/mcp/servers/echo/apps/{app}"),
                json!({ "enabled": true }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "toggle {app}: {body}");
        assert_eq!(body, json!(true));
        let (_, _, listed) = env.get("/api/mcp/servers").await;
        assert_eq!(listed["echo"]["apps"][app], true);

        let (status, body) = env
            .write(
                Method::PUT,
                &format!("/api/v1/mcp/servers/echo/app-overrides/{app}"),
                json!({
                    "expected_server": server_spec,
                    "expected_enabled": true,
                    "expected_override": null,
                    "patch": { "env": { "APP_TAG": app } }
                }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "override {app}: {body}");
        let (status, _) = env
            .write(
                Method::PUT,
                &format!("/api/v1/mcp/servers/echo/app-overrides/{app}"),
                json!({
                    "expected_server": server_spec,
                    "expected_enabled": true,
                    "expected_override": null,
                    "patch": { "env": { "APP_TAG": "stale" } }
                }),
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "stale override {app}");
        let (status, body) = env
            .write(
                Method::POST,
                &format!("/api/mcp/servers/echo/apps/{app}"),
                json!({ "enabled": false }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "disable {app}: {body}");
    }

    // openclaw 与 claude-desktop 明确不支持 MCP → 400
    for rejected in ["openclaw", "claude-desktop"] {
        let (status, _) = env
            .write(
                Method::POST,
                &format!("/api/mcp/servers/echo/apps/{rejected}"),
                json!({ "enabled": true }),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "reject {rejected}");
    }
}

#[tokio::test]
#[serial]
async fn compat_sync_current_route_reports_success() {
    let env = TestEnv::new();
    let (status, body) = env.write(Method::POST, "/api/providers/sync-current", json!({})).await;
    assert_eq!(status, StatusCode::OK, "sync-current: {body}");
    assert_eq!(body["success"], true);
    assert!(body["message"].is_string());
}

#[tokio::test]
#[serial]
async fn rpc_get_stepcode_current_state_over_session_cookie() {
    let env = TestEnv::new();
    let _agent = crate::stepcode_config::test_support::TestAgentDir::new();
    let root = crate::stepcode_config::get_stepcode_config_root().expect("stepcode root");
    std::fs::create_dir_all(&root).expect("create stepcode root");
    std::fs::write(
        root.join("models.json"),
        r#"{"providers":{"custom":{"models":[{"id":"step-5"}]}}}"#,
    )
    .expect("models.json");

    // 通过真实 HTTP 完成首次初始化，拿会话 cookie
    let setup_token = env
        .ctx
        .auth
        .ensure_setup_token()
        .expect("setup token");
    let (status, headers, body) = env
        .send(
            Method::POST,
            "/api/auth/setup",
            &[("X-CC-Switch-Web", "1".to_string())],
            Some(json!({
                "token": setup_token,
                "username": "admin",
                "password": "Contract-Test-Password-123!"
            })),
            local_peer(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "setup: {body}");
    let set_cookie = headers
        .get(header::SET_COOKIE)
        .and_then(|value| value.to_str().ok())
        .expect("set-cookie");
    let cookie = set_cookie.split(';').next().unwrap().to_string();
    assert!(cookie.starts_with("ccsw_session="));

    let rpc = |body: Value| {
        let env = &env;
        let cookie = cookie.clone();
        async move {
            let (status, _, response) = env
                .send(
                    Method::POST,
                    "/api/rpc",
                    &[
                        (header::COOKIE.as_str(), cookie),
                        ("X-CC-Switch-Web", "1".to_string()),
                    ],
                    Some(body),
                    local_peer(),
                )
                .await;
            (status, response)
        }
    };

    // 1) 没有 config.toml：defaultModel 键必须缺失（与桌面 skip_serializing_if 对齐）
    let (status, state) = rpc(json!({ "cmd": "get_stepcode_current_state", "args": {} })).await;
    assert_eq!(status, StatusCode::OK, "rpc state: {state}");
    assert_eq!(state["enabledProviderIds"], json!(["custom"]));
    assert_eq!(state["defaultProviderId"], Value::Null);
    assert!(
        state.get("defaultModel").is_none(),
        "defaultModel must be omitted when None: {state}"
    );
    assert!(state["nativeAuthProviderIds"].is_array());
    assert!(state["reservedDefaultModelIds"].is_array());

    // 2) config.toml 有默认值：包含 defaultModel
    std::fs::write(
        root.join("config.toml"),
        "defaultProvider = \"custom\"\ndefaultModel = \"step-5\"\n",
    )
    .expect("config.toml");
    let (status, state) = rpc(json!({ "cmd": "get_stepcode_current_state", "args": {} })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(state["defaultProviderId"], json!("custom"));
    assert_eq!(state["defaultModel"], json!("step-5"));

    // 3) config.toml 损坏：降级为 null / 缺失键，仍返回供应商状态
    std::fs::write(root.join("config.toml"), "defaultProvider = [\n").expect("corrupt config");
    let (status, state) = rpc(json!({ "cmd": "get_stepcode_current_state", "args": {} })).await;
    assert_eq!(status, StatusCode::OK, "degraded state: {state}");
    assert_eq!(state["enabledProviderIds"], json!(["custom"]));
    assert_eq!(state["defaultProviderId"], Value::Null);
    assert!(
        state.get("defaultModel").is_none(),
        "defaultModel must be omitted on corrupt config: {state}"
    );
}
