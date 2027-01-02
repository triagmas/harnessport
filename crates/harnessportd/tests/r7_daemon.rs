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
            {"id":"g-history","permission":"history.read","expires_at_unix_ms":expires,
             "scope":{"environment_id":"env-r7","installation_id":"r7-install","engine_id":"r7-fixture",
               "session_ref":{"installation":{"environment_id":"env-r7","engine_id":"r7-fixture","installation_id":"r7-install"},"native_session_id":"ses_r7","project_id":"proj-r7"}}},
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
    launch_daemon(dir, &config_path)
}

fn launch_daemon(dir: PathBuf, config_path: &Path) -> Option<Daemon> {
    let state = dir.join("state");
    let mut command = Command::new(env!("CARGO_BIN_EXE_harnessportd"));
    let mut child = command
        .arg("--bind")
        .arg("127.0.0.1:0")
        .arg("--state")
        .arg(&state)
        .arg("--r7-config")
        .arg(config_path)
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

#[test]
fn shipped_pi_manifest_discovery_isolates_unavailable_binding() {
    let dir = temp_dir();
    let sessions = dir.join("pi-sessions");
    let project = sessions.join("proj");
    std::fs::create_dir_all(&project).expect("pi project");
    let header = serde_json::json!({
        "type": "session", "version": 3, "id": "pi-ses-1",
        "timestamp": "2026-01-01T00:00:00.000Z", "cwd": "/work/pi"
    });
    let user = serde_json::json!({
        "type": "message", "id": "u1", "parentId": null,
        "timestamp": "2026-01-01T00:00:00.000Z",
        "message": {"role": "user", "content": [{"type": "text", "text": "shipped pi question"}]}
    });
    let assistant = serde_json::json!({
        "type": "message", "id": "a1", "parentId": "u1",
        "timestamp": "2026-01-01T00:00:01.000Z",
        "message": {"role": "assistant", "content": [{"type": "text", "text": "shipped pi answer"}]}
    });
    std::fs::write(
        project.join("pi-ses-1.jsonl"),
        format!("{header}\n{user}\n{assistant}\n"),
    )
    .expect("pi session");

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../");
    let manifest = std::fs::canonicalize(root.join("adapters/pi/manifest.json")).expect("manifest");
    let sdk = std::fs::canonicalize(root.join("adapters/pi/test/sdk-fixture.mjs")).expect("sdk");
    let missing_sdk = dir.join("missing-sdk.mjs");
    let expires = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
        + 120_000;
    let config = serde_json::json!({
        "bindings": [
            {
                "manifest": manifest.display().to_string(),
                "environment_id": "env-pi",
                "installation_id": "pi-good",
                "engine_id": "pi",
                "env": {
                    "HARNESSPORT_PI_SESSIONS": sessions.display().to_string(),
                    "HARNESSPORT_PI_SDK": sdk.display().to_string()
                }
            },
            {
                "manifest": manifest.display().to_string(),
                "environment_id": "env-pi",
                "installation_id": "pi-bad",
                "engine_id": "pi",
                "env": {
                    "HARNESSPORT_PI_SESSIONS": dir.join("missing-sessions").display().to_string(),
                    "HARNESSPORT_PI_SDK": missing_sdk.display().to_string()
                }
            }
        ],
        "environments": [{
            "id": "env-pi", "host_os": "linux", "kind": "wsl_distro",
            "locator": "fixture://pi", "state": "online"
        }],
        "grants": [
            {"id": "g-pi-read", "permission": "session.read", "expires_at_unix_ms": expires,
             "scope": {"environment_id": "env-pi"}},
            {"id": "g-pi-history", "permission": "history.read", "expires_at_unix_ms": expires,
             "scope": {"environment_id": "env-pi"}}
        ]
    });
    let config_path = dir.join("r7-pi.json");
    std::fs::write(&config_path, serde_json::to_vec_pretty(&config).unwrap()).expect("config");
    let daemon = launch_daemon(dir, &config_path).expect("daemon must start with shipped manifest");

    let engines = request(&daemon, "GET", "/v1/engines", "");
    assert!(engines.starts_with("HTTP/1.1 200"), "{engines}");
    let engine_json: serde_json::Value =
        serde_json::from_str(body(&engines)).expect("engines json");
    let items = engine_json["items"].as_array().expect("items");
    let good = items
        .iter()
        .find(|item| item["installation_id"] == "pi-good")
        .expect("good engine");
    assert_eq!(good["status"], "available", "{good}");
    assert_eq!(
        good["sessions"][0]["native_session_id"], "pi-ses-1",
        "{good}"
    );
    assert_eq!(
        good["sessions"][0]["installation"]["installation_id"], "pi-good",
        "установка должна приходить из operator binding, а не догадываться адаптером: {good}"
    );
    let bad = items
        .iter()
        .find(|item| item["installation_id"] == "pi-bad")
        .expect("bad engine status must stay visible");
    assert_eq!(bad["status"], "unavailable", "{bad}");
    assert_eq!(bad["error"]["code"], "UNSUPPORTED", "{bad}");
    assert_eq!(bad["sessions"], serde_json::json!([]), "{bad}");

    let sessions_response = request(&daemon, "GET", "/v1/sessions?environment_id=env-pi", "");
    assert!(
        sessions_response.starts_with("HTTP/1.1 200"),
        "{sessions_response}"
    );
    assert!(
        body(&sessions_response).contains("pi-ses-1"),
        "valid binding sessions must be visible: {sessions_response}"
    );
    assert!(
        !body(&sessions_response).contains("pi-bad"),
        "unavailable binding must not publish sessions: {sessions_response}"
    );

    let good_ref = serde_json::json!({
        "installation": {"environment_id": "env-pi", "engine_id": "pi", "installation_id": "pi-good"},
        "native_session_id": "pi-ses-1",
        "project_id": "/work/pi"
    });
    let history = request(
        &daemon,
        "POST",
        "/v1/sessions/history",
        &serde_json::json!({"session_ref": good_ref}).to_string(),
    );
    assert!(history.starts_with("HTTP/1.1 200"), "{history}");
    assert!(body(&history).contains("shipped pi answer"), "{history}");
    let wrong_install = serde_json::json!({
        "session_ref": {
            "installation": {"environment_id": "env-pi", "engine_id": "pi", "installation_id": "pi-other"},
            "native_session_id": "pi-ses-1",
            "project_id": "/work/pi"
        }
    });
    let denied = request(
        &daemon,
        "POST",
        "/v1/sessions/history",
        &wrong_install.to_string(),
    );
    assert!(
        denied.starts_with("HTTP/1.1 501") || denied.starts_with("HTTP/1.1 403"),
        "чужая установка должна быть отклонена до адаптера: {denied}"
    );
    assert!(
        body(&denied).contains("operator binding"),
        "должен быть типизированный отказ без запуска чужой установки: {denied}"
    );
}

fn run_daemon_expect_failure(dir: &Path, config: &str) -> std::process::Output {
    let config_path = dir.join("bad-r7.json");
    std::fs::write(&config_path, config).expect("bad config");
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
        .expect("daemon spawn");
    let deadline = SystemTime::now() + Duration::from_secs(15);
    loop {
        if let Some(_status) = child.try_wait().expect("try_wait") {
            let output = child.wait_with_output().expect("output");
            assert!(
                !state.exists(),
                "strict config refusal не должен создавать state-каталог: {}",
                state.display()
            );
            assert!(
                !dir.join("state").join("api-token").exists(),
                "strict config refusal не должен создавать api-token"
            );
            return output;
        }
        if SystemTime::now() > deadline {
            let _ = child.kill();
            panic!("daemon не завершился с ошибкой за 15s");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn invalid_r7_config_is_rejected_before_state_token_or_registry() {
    for (label, config) in [
        ("unknown-field", r#"{"bindings":[],"unexpected":true}"#),
        ("malformed-json", r#"{"bindings":["#),
    ] {
        let dir = temp_dir();
        let output = run_daemon_expect_failure(&dir, config);
        assert!(
            !output.status.success(),
            "{label}: daemon обязан завершиться с ошибкой, status={:?}",
            output.status
        );
        assert!(
            !dir.join("state").exists(),
            "{label}: state-каталог создан до валидации конфига"
        );
        assert!(
            !dir.join("state").join("api-token").exists(),
            "{label}: api-token создан до валидации конфига"
        );
        assert!(
            !dir.join("state").join("registry.sqlite").exists(),
            "{label}: registry.sqlite создан до валидации конфига"
        );
    }
}

#[test]
fn invalid_r7_config_is_rejected_before_occupied_listener_state() {
    let dir = temp_dir();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind occupied");
    let addr = listener.local_addr().expect("addr");
    let config_path = dir.join("bad-r7.json");
    std::fs::write(&config_path, r#"{"bindings":[],"unexpected":true}"#).expect("bad config");
    let state = dir.join("state");
    let mut child = Command::new(env!("CARGO_BIN_EXE_harnessportd"))
        .arg("--bind")
        .arg(addr.to_string())
        .arg("--state")
        .arg(&state)
        .arg("--r7-config")
        .arg(&config_path)
        .env("HARNESSPORT_ALLOW_BOOT", "0")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("daemon spawn");
    let deadline = SystemTime::now() + Duration::from_secs(15);
    loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            assert!(
                !status.success(),
                "occupied listener обязан завершиться ошибкой: {status:?}"
            );
            assert!(
                !state.exists(),
                "занятый listener не должен создавать state-каталог: {}",
                state.display()
            );
            drop(listener);
            return;
        }
        if SystemTime::now() > deadline {
            let _ = child.kill();
            panic!("daemon не завершился за 15s при занятом listener");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}
