//! R7 shipped-daemon E2E: operator config, discovery, task, history and attach
//! through the actual `harnessportd` binary and loopback HTTP/SSE.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

struct Daemon {
    child: Child,
    address: String,
    token: String,
    _dir: PathBuf,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn temp_dir() -> PathBuf {
    #[cfg(windows)]
    let base = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(".harnessport-r7-tests");
    #[cfg(not(windows))]
    let base = std::env::temp_dir();
    let path = base.join(format!(
        "harnessport-r7-daemon-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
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

#[allow(clippy::zombie_processes)]
fn start_daemon_in(dir: PathBuf, delay_send: bool) -> Option<Daemon> {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../harnessport-core/tests/fixtures/r7-adapter.mjs");
    if !manifest.is_file() {
        return None;
    }
    let expires = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
        + 120_000;
    let entry_script = if delay_send {
        let wrapper = dir.join("delay-wrapper.mjs");
        std::fs::write(
            &wrapper,
            format!(
                "process.env.R7_FIXTURE_DELAY_MS = '3000';\nawait import({});\n",
                serde_json::to_string(&format!(
                    "file:///{}",
                    manifest.display().to_string().replace('\\', "/")
                ))
                .expect("json")
            ),
        )
        .expect("wrapper");
        wrapper
    } else {
        manifest.clone()
    };
    let manifest_path = dir.join("manifest.json");
    std::fs::write(
        &manifest_path,
        serde_json::json!({
            "id": "r7-fixture", "kind": "engine-adapter", "version": "0.1.0",
            "sdk_api": "1", "engine": "r7-fixture",
            "entry": ["node", entry_script.display().to_string()],
            "permissions": ["session.read", "history.read", "session.send"]
        })
        .to_string(),
    )
    .expect("manifest");
    let fixture = manifest_path.display().to_string().replace('\\', "/");
    let config = serde_json::json!({
        "bindings": [{
            "manifest": fixture,
            "environment_id": "env-r7",
            "installation_id": "r7-install",
            "engine_id": "r7-fixture"
        }],
        "environments": [{
            "id": "env-r7", "host_os": "linux", "kind": "wsl_distro",
            "locator": "fixture://r7", "state": "online"
        }],
        "fixture_approvals": true,
        "grants": [
            {"id":"g-read-env","permission":"session.read","expires_at_unix_ms":expires,
             "scope":{"environment_id":"env-r7"}},
            {"id":"g-send","permission":"session.send","expires_at_unix_ms":expires,
             "scope":{"environment_id":"env-r7","installation_id":"r7-install","engine_id":"r7-fixture",
               "session_ref":{"installation":{"environment_id":"env-r7","engine_id":"r7-fixture","installation_id":"r7-install"},"native_session_id":"ses_r7","project_id":"proj-r7"}}},
            {"id":"g-read","permission":"session.read","expires_at_unix_ms":expires,
             "scope":{"environment_id":"env-r7","installation_id":"r7-install","engine_id":"r7-fixture",
               "session_ref":{"installation":{"environment_id":"env-r7","engine_id":"r7-fixture","installation_id":"r7-install"},"native_session_id":"ses_r7","project_id":"proj-r7"}}},
            {"id":"g-watch","permission":"session.watch","expires_at_unix_ms":expires,
             "scope":{"environment_id":"env-r7","installation_id":"r7-install","engine_id":"r7-fixture",
               "session_ref":{"installation":{"environment_id":"env-r7","engine_id":"r7-fixture","installation_id":"r7-install"},"native_session_id":"ses_r7","project_id":"proj-r7"}}},
            {"id":"g-task","permission":"task.read","expires_at_unix_ms":expires,
             "scope":{"environment_id":"env-r7","installation_id":"r7-install","engine_id":"r7-fixture",
               "session_ref":{"installation":{"environment_id":"env-r7","engine_id":"r7-fixture","installation_id":"r7-install"},"native_session_id":"ses_r7","project_id":"proj-r7"}}}
        ]
    });
    let config_path = dir.join("r7.json");
    std::fs::write(&config_path, serde_json::to_vec_pretty(&config).unwrap()).expect("config");
    let state = dir.join("state");
    let mut command = Command::new(env!("CARGO_BIN_EXE_harnessportd"));
    let mut child = command
        .arg("--bind")
        .arg("127.0.0.1:0")
        .arg("--state")
        .arg(&state)
        .arg("--r7-config")
        .arg(&config_path)
        .env("HARNESSPORT_ALLOW_BOOT", "0")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("daemon");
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
        panic!("daemon не стартовал: {error}");
    }
    let token_path = state.join("api-token");
    let token = (0..100)
        .find_map(|_| std::fs::read_to_string(&token_path).ok())
        .unwrap_or_default()
        .trim()
        .to_string();
    if token.is_empty() {
        let _ = child.kill();
        panic!("daemon token не создан");
    }
    Some(Daemon {
        child,
        address,
        token,
        _dir: dir,
    })
}

fn start_daemon() -> Option<Daemon> {
    start_daemon_in(temp_dir(), false)
}

fn request(daemon: &Daemon, method: &str, path: &str, body: &str) -> String {
    request_raw(&daemon.address, &daemon.token, method, path, body)
}

fn request_raw(address: &str, token: &str, method: &str, path: &str, body: &str) -> String {
    let host = address.trim_start_matches("http://");
    let mut stream = TcpStream::connect(host).expect("connect");
    stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
    let raw = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(raw.as_bytes()).expect("write");
    let mut output = String::new();
    stream.read_to_string(&mut output).expect("read");
    output
}

fn body(response: &str) -> &str {
    response
        .split_once("\r\n\r\n")
        .map(|(_, body)| body)
        .unwrap_or("")
}

#[test]
fn shipped_daemon_operator_config_task_history_attach() {
    let daemon = start_daemon().expect("daemon E2E должен запускаться, не silent PASS");
    let health = request(&daemon, "GET", "/v1/health", "");
    assert!(health.starts_with("HTTP/1.1 200"), "{health}");
    let engines = request(&daemon, "GET", "/v1/engines", "");
    assert!(engines.starts_with("HTTP/1.1 200"), "{engines}");
    assert!(engines.contains("r7-fixture"), "{engines}");
    let session = serde_json::json!({
        "installation": {"environment_id":"env-r7","engine_id":"r7-fixture","installation_id":"r7-install"},
        "native_session_id":"ses_r7","project_id":"proj-r7"
    });
    let task_body = serde_json::json!({
        "session_ref": session,
        "request_id": "daemon-req-1",
        "text": "daemon one request"
    });
    let task = request(&daemon, "POST", "/v1/tasks", &task_body.to_string());
    assert!(task.starts_with("HTTP/1.1 202"), "{task}");
    assert!(body(&task).contains("\"completed\""), "{task}");
    let history_body = serde_json::json!({"session_ref": session});
    let history = request(
        &daemon,
        "POST",
        "/v1/sessions/history",
        &history_body.to_string(),
    );
    assert!(history.starts_with("HTTP/1.1 200"), "{history}");
    assert!(body(&history).contains("fixture answer"), "{history}");
    let attach = request(
        &daemon,
        "POST",
        "/v1/sessions/attach",
        &history_body.to_string(),
    );
    assert!(attach.starts_with("HTTP/1.1 200"), "{attach}");
    let id = serde_json::from_str::<serde_json::Value>(body(&attach)).unwrap()["attachment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let poll = request(
        &daemon,
        "POST",
        &format!("/v1/sessions/{id}/poll"),
        r#"{"max_events":10}"#,
    );
    assert!(poll.starts_with("HTTP/1.1 200"), "{poll}");
    assert!(
        body(&poll).contains("\"events\":") && body(&poll).contains("\"session_ref\":"),
        "attach poll должен вернуть реальные события: {poll}"
    );
    let detach = request(&daemon, "POST", &format!("/v1/sessions/{id}/detach"), "{}");
    assert!(detach.starts_with("HTTP/1.1 200"), "{detach}");
}

#[test]
fn shipped_daemon_restart_recovers_interrupted_task() {
    let dir = temp_dir();
    let first = start_daemon_in(dir.clone(), true).expect("first daemon");
    let session = serde_json::json!({
        "installation": {"environment_id":"env-r7","engine_id":"r7-fixture","installation_id":"r7-install"},
        "native_session_id":"ses_r7","project_id":"proj-r7"
    });
    let task_body = serde_json::json!({
        "session_ref": session,
        "request_id": "restart-req-1",
        "text": "interrupted"
    })
    .to_string();
    let address = first.address.clone();
    let token = first.token.clone();
    let worker = std::thread::spawn(move || {
        let _ = request_raw(&address, &token, "POST", "/v1/tasks", &task_body);
    });
    std::thread::sleep(Duration::from_millis(900));
    drop(first);
    let _ = worker.join();
    let second = start_daemon_in(dir, false).expect("restart daemon");
    let tasks = request(&second, "GET", "/v1/tasks", "");
    assert!(tasks.starts_with("HTTP/1.1 200"), "{tasks}");
    assert!(
        body(&tasks).contains("\"disconnected\""),
        "restart должен восстановить interrupted task: {tasks}"
    );
}
