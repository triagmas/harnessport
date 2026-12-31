//! Opt-in R9 static UI shell.
//!
//! The bundle is compiled into the binary and served from an exact allowlist.
//! No filesystem path, directory listing, query parameter or user-supplied
//! lookup is ever used. The router is merged into the existing loopback
//! listener only when `--r9-ui` is passed; Core API auth is untouched.

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::Response;
use axum::routing::get;

const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self'; font-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'";

fn index_html() -> &'static [u8] {
    include_bytes!("../../../frontend/r9/index.html").as_slice()
}

fn styles_css() -> &'static [u8] {
    include_bytes!("../../../frontend/r9/styles.css").as_slice()
}

fn app_mjs() -> &'static [u8] {
    include_bytes!("../../../frontend/r9/app.mjs").as_slice()
}

fn api_mjs() -> &'static [u8] {
    include_bytes!("../../../frontend/r9/api.mjs").as_slice()
}

fn state_mjs() -> &'static [u8] {
    include_bytes!("../../../frontend/r9/state.mjs").as_slice()
}

fn views_mjs() -> &'static [u8] {
    include_bytes!("../../../frontend/r9/views.mjs").as_slice()
}

fn tasks_mjs() -> &'static [u8] {
    include_bytes!("../../../frontend/r9/tasks.mjs").as_slice()
}

fn observer_mjs() -> &'static [u8] {
    include_bytes!("../../../frontend/r9/observer.mjs").as_slice()
}

fn lookup(path: &str) -> Option<(&'static str, &'static [u8])> {
    match path {
        "/r9/" => Some(("text/html; charset=utf-8", index_html())),
        "/r9/styles.css" => Some(("text/css; charset=utf-8", styles_css())),
        "/r9/app.mjs" => Some(("text/javascript; charset=utf-8", app_mjs())),
        "/r9/api.mjs" => Some(("text/javascript; charset=utf-8", api_mjs())),
        "/r9/state.mjs" => Some(("text/javascript; charset=utf-8", state_mjs())),
        "/r9/views.mjs" => Some(("text/javascript; charset=utf-8", views_mjs())),
        "/r9/tasks.mjs" => Some(("text/javascript; charset=utf-8", tasks_mjs())),
        "/r9/observer.mjs" => Some(("text/javascript; charset=utf-8", observer_mjs())),
        _ => None,
    }
}

/// Only a loopback hostname (with optional numeric port) is accepted. This
/// blocks DNS-rebinding style foreign Host headers for the UI response.
fn host_allowed(headers: &HeaderMap) -> bool {
    let Some(raw) = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    let host = raw.trim().to_ascii_lowercase();
    if host.is_empty() || host.contains(',') || host.contains(' ') {
        return false;
    }
    let (name, rest) = if host.starts_with('[') {
        let Some(end) = host.find(']') else {
            return false;
        };
        (&host[..=end], &host[end + 1..])
    } else {
        match host.split_once(':') {
            Some((name, _port)) => (name, &host[name.len()..]),
            None => (host.as_str(), ""),
        }
    };
    let port_ok = rest.is_empty()
        || (rest.starts_with(':')
            && rest.len() > 1
            && rest.len() <= 6
            && rest[1..].bytes().all(|byte| byte.is_ascii_digit()));
    if !port_ok {
        return false;
    }
    matches!(name, "127.0.0.1" | "localhost" | "[::1]")
}

fn origin_allowed(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN) else {
        return true;
    };
    let Ok(origin) = origin.to_str() else {
        return false;
    };
    let origin = origin.trim().to_ascii_lowercase();
    let Some(authority) = origin.strip_prefix("http://") else {
        return false;
    };
    let (name, rest) = if authority.starts_with('[') {
        let Some(end) = authority.find(']') else {
            return false;
        };
        (&authority[..=end], &authority[end + 1..])
    } else {
        match authority.split_once(':') {
            Some((name, _)) => (name, &authority[name.len()..]),
            None => (authority, ""),
        }
    };
    let origin_port_ok = rest.is_empty()
        || (rest.starts_with(':')
            && rest.len() > 1
            && rest.len() <= 6
            && rest[1..].bytes().all(|byte| byte.is_ascii_digit()));
    if !origin_port_ok || !matches!(name, "127.0.0.1" | "localhost" | "[::1]") {
        return false;
    }
    // A same-origin fetch sends an Origin equal to scheme://Host.
    let Some(host) = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    authority == host.trim().to_ascii_lowercase()
}

fn frames_blocked(headers: &HeaderMap) -> bool {
    let Some(dest) = headers
        .get("sec-fetch-dest")
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    matches!(
        dest.trim().to_ascii_lowercase().as_str(),
        "iframe" | "frame" | "embed" | "object"
    )
}

fn security_headers(builder: axum::http::response::Builder) -> axum::http::response::Builder {
    builder
        .header(header::CONTENT_SECURITY_POLICY, CSP)
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::PRAGMA, "no-cache")
        .header(header::REFERRER_POLICY, "no-referrer")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::X_FRAME_OPTIONS, "DENY")
        .header("cross-origin-resource-policy", "same-origin")
        .header("cross-origin-opener-policy", "same-origin")
        .header(
            "permissions-policy",
            "camera=(), microphone=(), geolocation=(), payment=()",
        )
}

fn empty_response(status: StatusCode) -> Response {
    security_headers(Response::builder().status(status))
        .body(Body::empty())
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

async fn asset(method: Method, uri: Uri, headers: HeaderMap) -> Response {
    if !host_allowed(&headers) || !origin_allowed(&headers) || frames_blocked(&headers) {
        return empty_response(StatusCode::FORBIDDEN);
    }
    if uri.query().is_some() {
        return empty_response(StatusCode::NOT_FOUND);
    }
    if method != Method::GET && method != Method::HEAD {
        return empty_response(StatusCode::METHOD_NOT_ALLOWED);
    }
    let Some((content_type, bytes)) = lookup(uri.path()) else {
        return empty_response(StatusCode::NOT_FOUND);
    };
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(bytes)
    };
    let maybe = security_headers(Response::builder().status(StatusCode::OK))
        .header(header::CONTENT_TYPE, content_type)
        .body(body);
    match maybe {
        Ok(response) => response,
        Err(_) => empty_response(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

/// Static UI router merged into the existing loopback router only on opt-in.
pub fn router() -> Router {
    Router::new()
        .route("/r9/", get(asset))
        .route("/r9/{*path}", get(asset))
}
