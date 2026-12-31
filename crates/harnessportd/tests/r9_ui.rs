//! R9 static UI shell security tests: exact allowlist, hostile Host/Origin,
//! framing, opt-in merge and preservation of Core auth. The shipped-daemon
//! checks exercise the actual binary over loopback HTTP with no external network.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use tower::ServiceExt;

const EXPECTED_CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self'; font-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'";

fn ui_request(method: &str, path: &str, host: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, host)
        .body(Body::empty())
        .expect("request")
}

async fn send(router: &axum::Router, request: Request<Body>) -> (StatusCode, HeaderMap, Vec<u8>) {
    let response = router.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let body = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("body");
    (status, headers, body.to_vec())
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

fn assert_security_headers(headers: &HeaderMap) {
    assert_eq!(
        header(headers, "content-security-policy"),
        Some(EXPECTED_CSP)
    );
    assert_eq!(header(headers, "cache-control"), Some("no-store"));
    assert_eq!(header(headers, "pragma"), Some("no-cache"));
    assert_eq!(header(headers, "referrer-policy"), Some("no-referrer"));
    assert_eq!(header(headers, "x-content-type-options"), Some("nosniff"));
    assert_eq!(header(headers, "x-frame-options"), Some("DENY"));
    assert_eq!(
        header(headers, "cross-origin-resource-policy"),
        Some("same-origin")
    );
    assert_eq!(
        header(headers, "cross-origin-opener-policy"),
        Some("same-origin")
    );
    assert_eq!(
        header(headers, "permissions-policy"),
        Some("camera=(), microphone=(), geolocation=(), payment=()")
    );
    assert_eq!(header(headers, "access-control-allow-origin"), None);
    assert_eq!(header(headers, "set-cookie"), None);
}

#[tokio::test]
async fn static_router_serves_only_exact_allowlist_with_security_headers() {
    let router = harnessportd::r9_ui::router();
    let assets: Vec<(&str, &str, &[u8])> = vec![
        (
            "/r9/",
            "text/html; charset=utf-8",
            include_bytes!("../../../frontend/r9/index.html"),
        ),
        (
            "/r9/styles.css",
            "text/css; charset=utf-8",
            include_bytes!("../../../frontend/r9/styles.css"),
        ),
        (
            "/r9/app.mjs",
            "text/javascript; charset=utf-8",
            include_bytes!("../../../frontend/r9/app.mjs"),
        ),
        (
            "/r9/api.mjs",
            "text/javascript; charset=utf-8",
            include_bytes!("../../../frontend/r9/api.mjs"),
        ),
        (
            "/r9/state.mjs",
            "text/javascript; charset=utf-8",
            include_bytes!("../../../frontend/r9/state.mjs"),
        ),
        (
            "/r9/views.mjs",
            "text/javascript; charset=utf-8",
            include_bytes!("../../../frontend/r9/views.mjs"),
        ),
        (
            "/r9/tasks.mjs",
            "text/javascript; charset=utf-8",
            include_bytes!("../../../frontend/r9/tasks.mjs"),
        ),
        (
            "/r9/observer.mjs",
            "text/javascript; charset=utf-8",
            include_bytes!("../../../frontend/r9/observer.mjs"),
        ),
    ];
    for (path, content_type, expected) in assets {
        let (status, headers, body) =
            send(&router, ui_request("GET", path, "127.0.0.1:41801")).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert_eq!(
            header(&headers, "content-type"),
            Some(content_type),
            "{path}"
        );
        assert_eq!(body, expected, "{path}");
        assert_security_headers(&headers);
    }

    let (status, headers, body) =
        send(&router, ui_request("HEAD", "/r9/", "127.0.0.1:41801")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        header(&headers, "content-type"),
        Some("text/html; charset=utf-8")
    );
    assert!(body.is_empty(), "HEAD must not send a body");
    assert_security_headers(&headers);

    // The bare /r9 path has no route at all (axum 404 without handler).
    let (status, _, _) = send(&router, ui_request("GET", "/r9", "127.0.0.1:41801")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let rejected = [
        "/r9/index.html",
        "/r9/Cargo.toml",
        "/r9/../Cargo.toml",
        "/r9/%2e%2e/Cargo.toml",
        "/r9//index.html",
        "/r9/unknown",
        "/r9/test/views.test.mjs",
        "/r9/?token=secret",
        "/r9/styles.css?x=1",
    ];
    for path in rejected {
        let (status, headers, _) = send(&router, ui_request("GET", path, "127.0.0.1:41801")).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        assert_security_headers(&headers);
    }

    for method in ["POST", "PUT", "PATCH", "DELETE", "OPTIONS"] {
        let (status, _, _) = send(&router, ui_request(method, "/r9/", "127.0.0.1:41801")).await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{method}");
    }
}

#[tokio::test]
async fn static_router_rejects_foreign_host_origin_and_framing() {
    let router = harnessportd::r9_ui::router();

    for host in [
        "127.0.0.1",
        "127.0.0.1:41801",
        "localhost",
        "LOCALHOST:41801",
        "[::1]",
        "[::1]:41801",
    ] {
        let (status, _, _) = send(&router, ui_request("GET", "/r9/", host)).await;
        assert_eq!(status, StatusCode::OK, "host {host}");
    }

    for host in [
        "evil.example",
        "127.0.0.1.evil.example",
        "localhost.evil.example",
        "127.0.0.2:41801",
        "localhost:abc",
        "localhost:1234567",
        "[::2]:41801",
        "[::1",
        "127.0.0.1:80:80",
        "127.0.0.1, evil.example",
        "user@127.0.0.1",
    ] {
        let (status, headers, _) = send(&router, ui_request("GET", "/r9/", host)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "host {host}");
        assert_security_headers(&headers);
    }
    let missing_host = Request::builder()
        .uri("/r9/")
        .body(Body::empty())
        .expect("request");
    assert_eq!(send(&router, missing_host).await.0, StatusCode::FORBIDDEN);

    let with_origin = |origin: &str| {
        Request::builder()
            .uri("/r9/")
            .header(header::HOST, "127.0.0.1:41801")
            .header(header::ORIGIN, origin)
            .body(Body::empty())
            .expect("request")
    };
    for origin in ["http://127.0.0.1:41801"] {
        let (status, _, _) = send(&router, with_origin(origin)).await;
        assert_eq!(status, StatusCode::OK, "origin {origin}");
    }
    let own_host = |host: &str, origin: &str| {
        Request::builder()
            .uri("/r9/")
            .header(header::HOST, host)
            .header(header::ORIGIN, origin)
            .body(Body::empty())
            .expect("request")
    };
    assert_eq!(
        send(&router, own_host("[::1]:41801", "http://[::1]:41801"))
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        send(
            &router,
            own_host("localhost:41801", "http://localhost:41801")
        )
        .await
        .0,
        StatusCode::OK
    );

    for origin in [
        "https://127.0.0.1:41801",
        "http://127.0.0.1:41802",
        "http://localhost:41801",
        "http://evil.example",
        "http://127.0.0.1:41801.evil.example",
        "http://127.0.0.1:41801/",
        "http://user@127.0.0.1:41801",
        "null",
        "file://",
    ] {
        let (status, headers, _) = send(&router, with_origin(origin)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "origin {origin}");
        assert_security_headers(&headers);
    }

    let with_dest = |dest: &str| {
        Request::builder()
            .uri("/r9/")
            .header(header::HOST, "127.0.0.1:41801")
            .header("sec-fetch-dest", dest)
            .body(Body::empty())
            .expect("request")
    };
    for dest in ["iframe", "frame", "embed", "object", "IFRAME", " iframe "] {
        let (status, headers, _) = send(&router, with_dest(dest)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "dest {dest}");
        assert_security_headers(&headers);
    }
    assert_eq!(send(&router, with_dest("document")).await.0, StatusCode::OK);
}

fn temp_dir(prefix: &str) -> PathBuf {
    #[cfg(windows)]
    let base = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(".harnessport-r9-tests");
    #[cfg(not(windows))]
    let base = std::env::temp_dir();
    let path = base.join(format!(
        "{prefix}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    ));
    std::fs::create_dir_all(&path).expect("tmp");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    }
    path
}

fn auth_get(path: &str, token: &str) -> Request<Body> {
    Request::builder()
        .uri(path)
        .header(header::HOST, "127.0.0.1:41801")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .expect("request")
}

#[tokio::test]
async fn opt_in_router_merges_r9_without_weakening_core_auth() {
    let dir = temp_dir("harnessport-r9-router");
    let state_dir = dir.join("state");
    let core = harnessport_core::api::CoreState::new(&state_dir).expect(
        "CoreState requires a real 0700 directory (on drvfs run tests with a tmpfs state dir)",
    );
    let token = std::fs::read_to_string(state_dir.join("api-token"))
        .expect("token")
        .trim()
        .to_string();
    assert!(token.len() >= 32, "token shape");

    let headless = harnessportd::daemon_router(core.clone(), vec![], false);
    assert_eq!(
        send(&headless, ui_request("GET", "/r9/", "127.0.0.1:41801"))
            .await
            .0,
        StatusCode::NOT_FOUND,
        "headless daemon must not expose R9"
    );
    let (health, _, _) = send(
        &headless,
        ui_request("GET", "/v1/health", "127.0.0.1:41801"),
    )
    .await;
    assert_eq!(health, StatusCode::OK);
    let (unauthorized, _, _) =
        send(&headless, ui_request("GET", "/v1/r7", "127.0.0.1:41801")).await;
    assert_eq!(unauthorized, StatusCode::UNAUTHORIZED);

    let ui = harnessportd::daemon_router_with_ui(core.clone(), vec![], false, true);

    let (status, headers, body) = send(&ui, ui_request("GET", "/r9/", "127.0.0.1:41801")).await;
    assert_eq!(status, StatusCode::OK);
    assert_security_headers(&headers);
    assert!(String::from_utf8_lossy(&body).contains("<div id=\"app\"></div>"));
    assert!(!String::from_utf8_lossy(&body).contains(&token));
    assert_eq!(
        header(&headers, "access-control-allow-origin"),
        None,
        "UI must not enable CORS"
    );

    // UI shell does not require the API bearer, but it never embeds or proxies
    // the token; every Core route keeps its exact previous auth behaviour.
    let (status, _, body) = send(&ui, ui_request("GET", "/r9/app.mjs", "127.0.0.1:41801")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!String::from_utf8_lossy(&body).contains(&token));
    let (health, _, _) = send(&ui, ui_request("GET", "/v1/health", "127.0.0.1:41801")).await;
    assert_eq!(health, StatusCode::OK, "/v1/health remains public");
    for path in ["/v1/r7", "/v1/engines", "/v1/environments"] {
        let (status, _, _) = send(&ui, ui_request("GET", path, "127.0.0.1:41801")).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path} without bearer");
        let (status, _, _) = send(&ui, auth_get(path, &token)).await;
        assert_eq!(status, StatusCode::OK, "{path} with bearer");
    }

    let (status, _, _) = send(&ui, ui_request("GET", "/r9/?token=leak", "127.0.0.1:41801")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Traversal cannot escape the compiled-in allowlist or reach /v1 routes.
    for path in ["/r9/../v1/health", "/r9/%2e%2e/v1/health", "/r9/unknown"] {
        let (status, _, _) = send(&ui, ui_request("GET", path, "127.0.0.1:41801")).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
    }

    drop(headless);
    drop(ui);
    drop(core);
    let _ = std::fs::remove_dir_all(&dir);
}

struct Daemon {
    child: Child,
    address: String,
    token: String,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[allow(clippy::zombie_processes)]
fn start_daemon(dir: &Path, r9_ui: bool) -> Daemon {
    let state = dir.join("state");
    let mut command = Command::new(env!("CARGO_BIN_EXE_harnessportd"));
    command
        .arg("--bind")
        .arg("127.0.0.1:0")
        .arg("--state")
        .arg(&state)
        .env("HARNESSPORT_ALLOW_BOOT", "0")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if r9_ui {
        command.arg("--r9-ui");
    }
    let mut child = command.spawn().expect("daemon");
    let stdout = child.stdout.take().expect("stdout");
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let mut address = String::new();
    let deadline = SystemTime::now() + Duration::from_secs(30);
    while SystemTime::now() < deadline {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        if let Some(index) = line.find("http://") {
            let rest = &line[index + 7..];
            let end = rest.find('/').unwrap_or(rest.len());
            address = format!("http://{}", &rest[..end]);
            break;
        }
    }
    if address.is_empty() {
        let mut error = String::new();
        if let Some(mut stderr) = child.stderr.take() {
            let _ = stderr.read_to_string(&mut error);
        }
        let _ = child.kill();
        panic!("daemon did not start (state dir must be on a real 0700 filesystem): {error}");
    }
    let token_path = state.join("api-token");
    let token = (0..100)
        .find_map(|_| std::fs::read_to_string(&token_path).ok())
        .unwrap_or_default()
        .trim()
        .to_string();
    assert!(!token.is_empty(), "daemon token was not created");
    Daemon {
        child,
        address,
        token,
    }
}

#[allow(clippy::too_many_arguments)]
fn request_with_headers(
    address: &str,
    token: Option<&str>,
    method: &str,
    path: &str,
    extra: &[(&str, &str)],
    body: &str,
) -> String {
    let host = address.trim_start_matches("http://");
    let mut stream = TcpStream::connect(host).expect("connect");
    stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
    let mut raw = format!("{method} {path} HTTP/1.1\r\n");
    if !extra
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("host"))
    {
        raw.push_str(&format!("Host: {host}\r\n"));
    }
    if let Some(token) = token {
        raw.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    raw.push_str("Content-Type: application/json\r\n");
    for (name, value) in extra {
        raw.push_str(&format!("{name}: {value}\r\n"));
    }
    raw.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    ));
    stream.write_all(raw.as_bytes()).expect("write");
    let mut output = String::new();
    stream.read_to_string(&mut output).expect("read");
    output
}

fn request(daemon: &Daemon, method: &str, path: &str, extra: &[(&str, &str)]) -> String {
    request_with_headers(
        &daemon.address,
        None,
        method,
        path,
        extra,
        if method == "POST" { "{}" } else { "" },
    )
}

fn response_body(response: &str) -> &str {
    response
        .split_once("\r\n\r\n")
        .map(|(_, body)| body)
        .unwrap_or("")
}

#[test]
fn shipped_daemon_exposes_r9_only_with_flag_and_keeps_core_auth() {
    let dir = temp_dir("harnessport-r9-daemon");
    let headless = start_daemon(&dir, false);
    let response = request(&headless, "GET", "/r9/", &[]);
    assert!(response.starts_with("HTTP/1.1 404"), "{response}");
    let response = request(&headless, "GET", "/r9/app.mjs", &[]);
    assert!(response.starts_with("HTTP/1.1 404"), "{response}");
    let health = request(&headless, "GET", "/v1/health", &[]);
    assert!(health.starts_with("HTTP/1.1 200"), "{health}");
    let unauthorized = request(&headless, "GET", "/v1/r7", &[]);
    assert!(unauthorized.starts_with("HTTP/1.1 401"), "{unauthorized}");
    let authorized = request_with_headers(
        &headless.address,
        Some(&headless.token),
        "GET",
        "/v1/r7",
        &[],
        "",
    );
    assert!(authorized.starts_with("HTTP/1.1 200"), "{authorized}");
    drop(headless);
    let _ = std::fs::remove_dir_all(&dir);

    let dir = temp_dir("harnessport-r9-daemon-ui");
    let daemon = start_daemon(&dir, true);

    let page = request(&daemon, "GET", "/r9/", &[]);
    assert!(page.starts_with("HTTP/1.1 200"), "{page}");
    assert!(
        page.to_ascii_lowercase()
            .contains("content-security-policy: default-src 'none'"),
        "{page}"
    );
    assert!(
        page.to_ascii_lowercase().contains("x-frame-options: deny"),
        "{page}"
    );
    assert!(
        page.to_ascii_lowercase()
            .contains("cache-control: no-store"),
        "{page}"
    );
    assert!(
        response_body(&page).contains("<div id=\"app\"></div>"),
        "{page}"
    );
    assert!(!page.contains(&daemon.token), "token leaked into UI");

    let script = request(&daemon, "GET", "/r9/app.mjs", &[]);
    assert!(script.starts_with("HTTP/1.1 200"), "{script}");
    assert!(
        script
            .to_ascii_lowercase()
            .contains("content-type: text/javascript"),
        "{script}"
    );
    assert!(!script.contains(&daemon.token));

    let foreign_host = request(&daemon, "GET", "/r9/", &[("Host", "evil.example")]);
    assert!(foreign_host.starts_with("HTTP/1.1 403"), "{foreign_host}");
    let foreign_origin = request(&daemon, "GET", "/r9/", &[("Origin", "http://evil.example")]);
    assert!(
        foreign_origin.starts_with("HTTP/1.1 403"),
        "{foreign_origin}"
    );
    let own_origin = format!("http://{}", daemon.address.trim_start_matches("http://"));
    let same_origin = request(&daemon, "GET", "/r9/", &[("Origin", &own_origin)]);
    assert!(same_origin.starts_with("HTTP/1.1 200"), "{same_origin}");
    let framed = request(&daemon, "GET", "/r9/", &[("Sec-Fetch-Dest", "iframe")]);
    assert!(framed.starts_with("HTTP/1.1 403"), "{framed}");
    let query_token = request(&daemon, "GET", "/r9/?token=secret", &[]);
    assert!(query_token.starts_with("HTTP/1.1 404"), "{query_token}");
    let post = request(&daemon, "POST", "/r9/", &[]);
    assert!(post.starts_with("HTTP/1.1 405"), "{post}");
    let head = request(&daemon, "HEAD", "/r9/", &[]);
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert!(
        response_body(&head).is_empty(),
        "HEAD body must be empty: {head}"
    );

    let health = request(&daemon, "GET", "/v1/health", &[]);
    assert!(health.starts_with("HTTP/1.1 200"), "{health}");
    for path in ["/v1/r7", "/v1/engines", "/v1/environments"] {
        let unauthorized = request(&daemon, "GET", path, &[]);
        assert!(
            unauthorized.starts_with("HTTP/1.1 401"),
            "{path}: {unauthorized}"
        );
        let authorized =
            request_with_headers(&daemon.address, Some(&daemon.token), "GET", path, &[], "");
        assert!(
            authorized.starts_with("HTTP/1.1 200"),
            "{path}: {authorized}"
        );
    }
    let unknown = request(&daemon, "GET", "/r9/unknown", &[]);
    assert!(unknown.starts_with("HTTP/1.1 404"), "{unknown}");
    drop(daemon);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn help_documents_r9_flag() {
    let output = Command::new(env!("CARGO_BIN_EXE_harnessportd"))
        .arg("--help")
        .output()
        .expect("help");
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("--r9-ui"), "{text}");
}
