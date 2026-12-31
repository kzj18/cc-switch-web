//! 兼容层鉴权：回环校验 + HTTP Basic（service token）+ CSRF（HMAC 派生）。
//!
//! 失败关闭：service token 未配置（env 与文件都没有）时所有兼容层请求都 401。

use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{ConnectInfo, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, Request, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use base64::Engine as _;
use sha2::{Digest, Sha256};

use crate::web::server::HttpState;

const SERVICE_TOKEN_ENV: &str = "CC_SWITCH_WEB_SERVICE_TOKEN";
const ALLOW_REMOTE_ENV: &str = "CC_SWITCH_WEB_COMPAT_ALLOW_REMOTE";
const CSRF_HEADER: &str = "x-csrf-token";
const CSRF_DOMAIN: &[u8] = b"cc-switch-web-compat-csrf-v1:";

/// 读取 service token：env 优先，其次 `<config_dir>/web/service-token`；都没有返回 None（失败关闭）。
pub(super) fn service_token(state: &HttpState) -> Option<String> {
    if let Ok(value) = std::env::var(SERVICE_TOKEN_ENV) {
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    let path = state.ctx.config_dir.join("web").join("service-token");
    std::fs::read_to_string(path)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// 由 service token 确定性派生 CSRF token（进程重启后仍有效，轮换 token 即轮换 CSRF）。
pub(super) fn csrf_token_for(service_token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(CSRF_DOMAIN);
    hasher.update(service_token.as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (left, right) in a.iter().zip(b.iter()) {
        diff |= left ^ right;
    }
    diff == 0
}

fn basic_auth_ok(headers: &HeaderMap, token: &str) -> bool {
    let Some(raw) = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    let Some((scheme, encoded)) = raw.split_once(' ') else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("basic") {
        return false;
    }
    let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(encoded.trim()) else {
        return false;
    };
    let Ok(text) = std::str::from_utf8(&decoded) else {
        return false;
    };
    let Some((username, password)) = text.split_once(':') else {
        return false;
    };
    if username.is_empty() {
        return false;
    }
    constant_time_eq(password.as_bytes(), token.as_bytes())
}

fn remote_allowed(addr: SocketAddr) -> bool {
    if addr.ip().is_loopback() {
        return true;
    }
    std::env::var(ALLOW_REMOTE_ENV)
        .ok()
        .is_some_and(|value| matches!(value.trim(), "1" | "true" | "TRUE"))
}

/// 兼容层统一鉴权/CSRF 中间件：回环校验 → Basic Auth（service token）→ 写请求 CSRF。
pub(super) async fn require_compat_auth(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    request: Request<Body>,
    next: Next,
) -> Response {
    if !remote_allowed(addr) {
        return super::error_response(
            StatusCode::FORBIDDEN,
            "forbidden",
            "兼容层仅接受回环地址的请求",
        );
    }
    let Some(token) = service_token(&state) else {
        return super::error_response(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "未配置 service token（CC_SWITCH_WEB_SERVICE_TOKEN 或 web/service-token）",
        );
    };
    if !basic_auth_ok(request.headers(), &token) {
        let mut response = super::error_response(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "需要 Basic Auth（密码为 service token）",
        );
        response.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static("Basic realm=\"cc-switch-web\""),
        );
        return response;
    }
    let method = request.method().clone();
    if !matches!(method, Method::GET | Method::HEAD | Method::OPTIONS) {
        let expected = csrf_token_for(&token);
        let presented = request
            .headers()
            .get(CSRF_HEADER)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("");
        if !constant_time_eq(presented.as_bytes(), expected.as_bytes()) {
            return super::error_response(
                StatusCode::FORBIDDEN,
                "csrf",
                "X-CSRF-Token 缺失或不匹配",
            );
        }
    }
    next.run(request).await
}
