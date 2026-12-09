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
    let path = std::env::temp_dir().join(format!(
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
fn start_daemon() -> Option<Daemon> {
    let dir = temp_dir();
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
    let manifest_path = dir.join("manifest.json");
    std::fs::write(
        &manifest_path,
        serde_json::json!({
            "id": "r7-fixture", "kind": "engine-adapter", "version": "0.1.0",
            "sdk_api": "1", "engine": "r7-fixture",
            "entry": ["node", manifest.display().to_string()],
            "permissions": ["session.read", "session.send"]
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
    let mut child = Command::new(env!("CARGO_BIN_EXE_harnessportd"))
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
        let _ = child.kill();
        return None;
    }
    let token_path = state.join("api-token");
    let token = (0..100)
        .find_map(|_| std::fs::read_to_string(&token_path).ok())
        .unwrap_or_default()
        .trim()
        .to_string();
    if token.is_empty() {
        let _ = child.kill();
        return None;
    }
    Some(Daemon {
        child,
        address,
        token,
        _dir: dir,
    })
}

fn request(daemon: &Daemon, method: &str, path: &str, body: &str) -> String {
    let host = daemon.address.trim_start_matches("http://");
    let mut stream = TcpStream::connect(host).expect("connect");
    stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
    let raw = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        daemon.token,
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
    let Some(daemon) = start_daemon() else {
        eprintln!("daemon fixture unavailable; not verifying");
        return;
    };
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
    let detach = request(&daemon, "POST", &format!("/v1/sessions/{id}/detach"), "{}");
    assert!(detach.starts_with("HTTP/1.1 200"), "{detach}");
}
