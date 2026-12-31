//! Toolbox 兼容层：为既有 Toolbox 客户端保留旧 `cc-switch-web` 的 REST 契约与 Basic Auth/CSRF 认证。
//!
//! 安全红线（与 `docs/UPSTREAM.md` §4 一致）：
//! - 仅接受回环来源；非回环默认 403（除非显式 `CC_SWITCH_WEB_COMPAT_ALLOW_REMOTE=1`，且仍要求 token + CSRF）。
//! - 所有路由（含 GET）需要 `Authorization: Basic`，密码为 service token
//!   （`CC_SWITCH_WEB_SERVICE_TOKEN` 或 `<config_dir>/web/service-token`；两者都缺失时失败关闭）。
//! - 写请求还需要 `X-CSRF-Token`（由 `GET /api/system/csrf-token` 下发，由 service token 经 SHA-256 派生）。
//! - 本路由挂在 `/api` 下并处于外层 `security_headers` 中间件之内；未知路径落到 `api_not_found`。
//! - 不暴露任何无鉴权接口；不重复实现 farion 已有能力，全部转发到现有 service / DB 层。

mod auth;
mod handlers;

use axum::{
    middleware,
    routing::{get, post, put},
    Router,
};
use std::sync::Arc;

use crate::web::server::HttpState;

/// 返回某个状态码对应的语义 code（与旧 REST 兼容层的错误形状一致：`{"error":{"code","message"}}`）。
pub(super) fn error_response(
    status: axum::http::StatusCode,
    code: &str,
    message: impl Into<String>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    (
        status,
        axum::Json(serde_json::json!({
            "error": { "code": code, "message": message.into() }
        })),
    )
        .into_response()
}

/// 兼容层路由（`/api` 下的相对路径；状态类型与 `server` 的 api router 相同）。
/// `state` 同时作为兼容层鉴权中间件的状态传入。
pub(crate) fn router(state: Arc<HttpState>) -> Router<Arc<HttpState>> {
    Router::new()
        // 能力声明与认证辅助
        .route("/capabilities", get(handlers::capabilities))
        .route("/system/csrf-token", get(handlers::csrf_token))
        // 供应商旧 REST 契约
        .route(
            "/providers/sync-current",
            post(handlers::sync_current_providers_live),
        )
        .route(
            "/providers/opencode/default-model",
            get(handlers::opencode_default_model).put(handlers::set_opencode_default_model),
        )
        .route(
            "/providers/:app",
            get(handlers::list_providers).post(handlers::upsert_provider),
        )
        .route("/providers/:app/current", get(handlers::current_provider))
        .route(
            "/providers/:app/live-settings",
            get(handlers::read_live_provider_settings),
        )
        .route(
            "/v2/opencode/providers",
            post(handlers::upsert_opencode_v2_provider),
        )
        // MCP 旧形状 + per-client override
        .route("/mcp/servers", get(handlers::list_mcp_servers))
        .route("/mcp/servers/:id", put(handlers::update_mcp_server))
        .route(
            "/mcp/servers/:id/apps/:app",
            post(handlers::toggle_mcp_app),
        )
        .route(
            "/v2/opencode/mcp/servers/:id",
            put(handlers::update_opencode_v2_mcp_server),
        )
        .route(
            "/v2/opencode/mcp/servers/:id/enabled",
            post(handlers::toggle_opencode_v2_mcp_server),
        )
        .route(
            "/v1/mcp/app-overrides",
            get(handlers::list_mcp_app_overrides),
        )
        .route(
            "/v1/mcp/servers/:id/app-overrides/:app",
            put(handlers::update_mcp_app_override),
        )
        .route_layer(middleware::from_fn_with_state(
            state,
            auth::require_compat_auth,
        ))
}

#[cfg(test)]
mod tests;
