use axum::{
    extract::Request,
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Json, Response},
};
use tower_http::cors::{AllowOrigin, CorsLayer};

const DEFAULT_ORIGINS: &[&str] = &[
    "http://127.0.0.1:8088",
    "http://localhost:8088",
    "http://127.0.0.1:5173",
    "http://localhost:5173",
];

/// Constant-time byte comparison to avoid timing side-channels on bearer token checks.
pub fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn extract_presented_token(headers: &HeaderMap) -> Option<String> {
    if let Some(auth) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok())
        && let Some(bearer) = auth.strip_prefix("Bearer ").or_else(|| auth.strip_prefix("bearer "))
    {
        let t = bearer.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    headers
        .get("x-gateway-token")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

pub fn is_protected_path(path: &str) -> bool {
    if path == "/api/v1/health" {
        return false;
    }
    path.starts_with("/api/") || path == "/mcp" || path.starts_with("/ws/")
}

pub fn extract_query_token(path: &str, query: Option<&str>) -> Option<String> {
    let allow_query = path.starts_with("/ws/")
        || path.ends_with("/stream")
        || path.ends_with("/cover")
        || path.contains("/illustrations/")
        || path.contains("/studio-images/");
    if !allow_query {
        return None;
    }
    query?.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        if k == "token" && !v.trim().is_empty() {
            Some(v.trim().to_string())
        } else {
            None
        }
    })
}

#[cfg(test)]
pub fn check_request_authorized(expected_token: Option<&str>, path: &str, headers: &HeaderMap) -> bool {
    check_request_authorized_with_query(expected_token, path, None, headers)
}

pub fn check_request_authorized_with_query(
    expected_token: Option<&str>,
    path: &str,
    query: Option<&str>,
    headers: &HeaderMap,
) -> bool {
    let Some(expected) = expected_token.map(str::trim).filter(|s| !s.is_empty()) else {
        // Local single-user mode: no token configured.
        return true;
    };
    if !is_protected_path(path) {
        return true;
    }
    match extract_presented_token(headers).or_else(|| extract_query_token(path, query)) {
        Some(presented) => constant_time_eq(expected, &presented),
        None => false,
    }
}

/// Optional gateway auth gate: enforced on `/api/*` (except `/api/v1/health`), `/mcp`, `/ws/*`
/// whenever `GATEWAY_API_TOKEN` is set in environment / `.env`.
pub async fn gateway_auth_middleware(req: Request, next: Next) -> Response {
    let expected = crate::settings::read_env_value("GATEWAY_API_TOKEN");
    let path = req.uri().path();
    let query = req.uri().query();
    if !check_request_authorized_with_query(expected.as_deref(), path, query, req.headers()) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({
                "error": "未授权：已启用 GATEWAY_API_TOKEN，请携带 Authorization: Bearer <token> 或 X-Gateway-Token"
            })),
        )
            .into_response();
    }
    next.run(req).await
}

/// Builds a tightened CORS policy from `GATEWAY_CORS_ORIGINS` (comma-separated).
/// Defaults strictly to localhost/loopback origins instead of wide-open `*`.
pub fn cors_layer_from_env() -> CorsLayer {
    let origins: Vec<HeaderValue> = std::env::var("GATEWAY_CORS_ORIGINS")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(|s| {
            s.split(',')
                .map(str::trim)
                .filter_map(|o| o.parse::<HeaderValue>().ok())
                .collect()
        })
        .unwrap_or_else(|| {
            DEFAULT_ORIGINS
                .iter()
                .filter_map(|o| o.parse::<HeaderValue>().ok())
                .collect()
        });
    CorsLayer::new()
        .allow_origin(AllowOrigin::list(origins))
        .allow_methods([Method::GET, Method::POST, Method::PUT, Method::DELETE, Method::OPTIONS])
        .allow_headers([
            header::CONTENT_TYPE,
            header::AUTHORIZATION,
            header::HeaderName::from_static("x-gateway-token"),
            header::HeaderName::from_static("last-event-id"),
        ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_time_eq_handles_match_mismatch_and_length() {
        assert!(constant_time_eq("secret-token-123", "secret-token-123"));
        assert!(!constant_time_eq("secret-token-123", "secret-token-124"));
        assert!(!constant_time_eq("short", "much-longer"));
    }

    #[test]
    fn auth_guard_allows_open_local_mode_and_enforces_token_when_set() {
        let empty = HeaderMap::new();
        assert!(check_request_authorized(None, "/api/v1/settings", &empty));
        assert!(check_request_authorized(Some("tok-99"), "/api/v1/health", &empty));
        assert!(check_request_authorized(Some("tok-99"), "/", &empty));
        assert!(!check_request_authorized(Some("tok-99"), "/api/v1/settings", &empty));
        assert!(!check_request_authorized(Some("tok-99"), "/mcp", &empty));

        let mut bearer = HeaderMap::new();
        bearer.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer tok-99"));
        assert!(check_request_authorized(Some("tok-99"), "/api/v1/settings", &bearer));

        let mut x_tok = HeaderMap::new();
        x_tok.insert("x-gateway-token", HeaderValue::from_static("tok-99"));
        assert!(check_request_authorized(Some("tok-99"), "/mcp", &x_tok));

        let mut wrong = HeaderMap::new();
        wrong.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer wrong"));
        assert!(!check_request_authorized(Some("tok-99"), "/api/v1/runs", &wrong));

        // Query token allowed ONLY for browser-native WS / SSE / image URLs.
        assert!(check_request_authorized_with_query(Some("tok-99"), "/ws/command", Some("token=tok-99"), &empty));
        assert!(check_request_authorized_with_query(Some("tok-99"), "/api/v1/runs/abc/stream", Some("token=tok-99"), &empty));
        assert!(check_request_authorized_with_query(Some("tok-99"), "/api/v1/runs/abc/studio-images/img1", Some("token=tok-99"), &empty));
        assert!(!check_request_authorized_with_query(Some("tok-99"), "/api/v1/settings", Some("token=tok-99"), &empty));
    }
}
