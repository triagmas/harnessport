//! R8b shipped-daemon fixture: strict `--r8b-config` startup, no SSH before
//! validation, pinned SSH argv, and an end-to-end connect over a fake ssh
//! executable that speaks the connector line protocol. No real SSH/network.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const PIN: &str = "SHA256:cJ6AyISHokEeHuTfufIqhhSS0gxHZRUMDHlKvXD4FHw";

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

fn temp_root(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "harnessport-r8b-daemon-{name}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&path).expect("temp root");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).expect("chmod root");
    path
}

fn write_ssh_files(root: &Path) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    let ssh = root.join("fake-ssh");
    let identity = root.join("id_key");
    let known = root.join("known_hosts");
    let ssh_config = root.join("ssh_config");
    std::fs::write(&identity, "PRIVATE-KEY-CANARY\n").expect("identity");
    std::fs::set_permissions(&identity, std::fs::Permissions::from_mode(0o600)).expect("chmod key");
    std::fs::write(&known, "[host.example]:2222 ssh-ed25519 AAAA\n").expect("known_hosts");
    std::fs::write(&ssh_config, "# documentation only\n").expect("ssh_config");
    (ssh, identity, known, ssh_config)
}

fn base_config(ssh: &Path, identity: &Path, known: &Path, auto: bool) -> serde_json::Value {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_millis() as u64
        + 300_000;
    let env_grant = |permission: &str| {
        serde_json::json!({
            "id": format!("g-{permission}"),
            "permission": permission,
            "expires_at_unix_ms": now_ms,
            "scope": {
                "environment_id": "env-remote",
                "installation_id": null,
                "session_ref": null,
                "task_id": null
            }
        })
    };
    serde_json::json!({
        "version": "r8b/1",
        "hosts": [{
            "id": "prod",
            "environment_id": "env-remote",
            "host_os": "linux",
            "ssh_program": ssh,
            "known_hosts": known,
            "host_key_fingerprint": PIN,
            "hostname": "host.example",
            "port": 2222,
            "user": "deploy",
            "identity_file": identity,
            "remote_connector": "/opt/harnessport/bin/harnessport-remote-connector",
            "remote_config": "/etc/harnessport/r8b-remote.json",
            "expected_connector_id": "connector-1",
            "auto_connect": auto,
            "reconnect": {"enabled": true, "max_attempts": 2, "base_ms": 10, "max_ms": 20},
            "connect_timeout_ms": 5000
        }],
        "adapter_bindings": [],
        "grants": [
            env_grant("remote.host.read"),
            env_grant("remote.connect"),
            env_grant("remote.inventory.read")
        ],
        "container_grants": []
    })
}

fn write_config(root: &Path, config: &serde_json::Value) -> PathBuf {
    let path = root.join("r8b-config.json");
    std::fs::write(&path, serde_json::to_vec_pretty(config).expect("json")).expect("write config");
    path
}

fn request_raw(address: &str, token: Option<&str>, method: &str, path: &str, body: &str) -> String {
    let mut stream = TcpStream::connect(address).expect("connect");
    stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
    let auth = token
        .map(|value| format!("Authorization: Bearer {value}\r\n"))
        .unwrap_or_default();
    let raw = format!(
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(raw.as_bytes()).expect("write");
    let mut output = String::new();
    stream.read_to_string(&mut output).expect("read");
    output
}

fn request(daemon: &Daemon, method: &str, path: &str, body: &str) -> String {
    request_raw(&daemon.address, Some(&daemon.token), method, path, body)
}

fn body(response: &str) -> &str {
    response
        .split_once("\r\n\r\n")
        .map(|(_, body)| body)
        .unwrap_or("")
}

fn start_daemon(root: &Path, config_path: Option<&Path>) -> Daemon {
    let state_dir = root.join("state");
    let mut command = Command::new(env!("CARGO_BIN_EXE_harnessportd"));
    command
        .arg("--bind")
        .arg("127.0.0.1:0")
        .arg("--state")
        .arg(&state_dir)
        .env("HARNESSPORT_ALLOW_BOOT", "0")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(path) = config_path {
        command.arg("--r8b-config").arg(path);
    }
    let mut child = command.spawn().expect("spawn harnessportd");
    let stdout = child.stdout.take().expect("stdout");
    let mut reader = BufReader::new(stdout);
    let mut address = String::new();
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        if let Some(index) = line.find("http://") {
            let rest = &line[index + 7..];
            let end = rest.find('/').unwrap_or(rest.len());
            address = rest[..end].to_string();
            break;
        }
    }
    if address.is_empty() {
        let mut error = String::new();
        if let Some(mut stderr) = child.stderr.take() {
            let _ = stderr.read_to_string(&mut error);
        }
        let _ = child.kill();
        panic!("harnessportd did not start: {error}");
    }
    let token_path = state_dir.join("api-token");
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

fn expect_daemon_failure(root: &Path, config_path: &Path) -> String {
    let state_dir = root.join("state");
    let mut child = Command::new(env!("CARGO_BIN_EXE_harnessportd"))
        .arg("--bind")
        .arg("127.0.0.1:0")
        .arg("--state")
        .arg(&state_dir)
        .arg("--r8b-config")
        .arg(config_path)
        .env("HARNESSPORT_ALLOW_BOOT", "0")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn harnessportd");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            let mut stderr = String::new();
            if let Some(mut pipe) = child.stderr.take() {
                let _ = pipe.read_to_string(&mut stderr);
            }
            assert!(!status.success(), "daemon should reject config: {stderr}");
            return stderr;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!("daemon did not reject invalid r8b config in time");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn shipped_daemon_rejects_unsafe_r8b_config_before_spawning_ssh() {
    let root = temp_root("reject");
    let (ssh, identity, known, ssh_config) = write_ssh_files(&root);
    let marker = root.join("ssh-spawned");
    std::fs::write(
        &ssh,
        format!("#!/bin/sh\ntouch {}\nexit 0\n", marker.display()),
    )
    .expect("ssh");
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).expect("chmod ssh");
    std::fs::write(&ssh_config, "ProxyCommand /bin/sh -c id\n").expect("active ssh_config");

    let mut config = base_config(&ssh, &identity, &known, false);
    config["hosts"][0]["ssh_config"] = serde_json::json!(ssh_config);
    let path = write_config(&root, &config);
    let stderr = expect_daemon_failure(&root, &path);
    assert!(
        stderr.contains("PermissionRequired") || stderr.contains("ssh_config"),
        "unexpected daemon error: {stderr}"
    );
    assert!(!marker.exists(), "ssh must not spawn for rejected config");

    let mut bad_pin = base_config(&ssh, &identity, &known, false);
    bad_pin["hosts"][0]["host_key_fingerprint"] =
        serde_json::json!("SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA");
    let path = write_config(&root, &bad_pin);
    let stderr = expect_daemon_failure(&root, &path);
    assert!(
        stderr.contains("IdentityMismatch") || stderr.contains("host_key_fingerprint"),
        "unexpected daemon error: {stderr}"
    );
    assert!(!marker.exists(), "ssh must not spawn for pin mismatch");
}

#[test]
fn shipped_daemon_without_r8b_config_denies_remote_routes() {
    let root = temp_root("noconfig");
    let daemon = start_daemon(&root, None);
    let hosts = request(&daemon, "GET", "/v1/remote-hosts", "");
    assert!(hosts.starts_with("HTTP/1.1 200"), "{hosts}");
    assert_eq!(body(&hosts), r#"{"hosts":[]}"#);
    let connect = request(&daemon, "POST", "/v1/remote-hosts/prod/connect", "{}");
    assert!(connect.starts_with("HTTP/1.1 404"), "{connect}");
    let meta = request(&daemon, "GET", "/v1/r8b", "");
    assert!(meta.starts_with("HTTP/1.1 403"), "{meta}");
}

#[test]
fn shipped_daemon_auto_connect_uses_pinned_ssh_argv_and_serves_inventory() {
    let root = temp_root("auto");
    let (ssh, identity, known, _ssh_config) = write_ssh_files(&root);
    let log = root.join("ssh.log");
    let script = format!(
        r#"#!/usr/bin/python3
import sys, json
log_path = {log:?}
with open(log_path, "a", encoding="utf-8") as handle:
    handle.write(" ".join(sys.argv[1:]) + "\n")
inventory = {{
    "runtimes": [{{"environment_id": "env-remote", "kind": "docker", "endpoint": "local:docker:daemon-1"}}],
    "containers": [{{"id": "container-abcdef123456", "name": "remote-container", "image": "example/agent:1",
        "state": "running", "runtime_kind": "docker", "endpoint": "local:docker:daemon-1",
        "origin": "external", "control": "observe", "engine_candidates": ["dsh"],
        "labels": {{"harnessport.engine": "dsh"}}}}]
}}
for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    request = json.loads(line)
    request_id = request.get("id")
    method = request.get("method")
    params = request.get("params") or {{}}
    if method == "initialize":
        result = {{"protocol_version": "r8b/1", "environment_id": "env-remote", "connector_id": "connector-1",
                   "host_os": "linux", "capabilities": [], "journal_epoch": 5}}
    elif method == "runtime.inventory":
        result = {{"inventory": inventory}}
    elif method == "events.subscribe":
        result = {{"cursor": 0, "journal_epoch": 5}}
    elif method == "events.poll":
        result = {{"events": [], "next_cursor": params.get("cursor", 0), "journal_epoch": 5}}
    elif method == "adapter.dispatch_status":
        result = {{"found": False, "entry": None}}
    else:
        result = {{}}
    sys.stdout.write(json.dumps({{"jsonrpc": "2.0", "id": request_id, "result": result}}) + "\n")
    sys.stdout.flush()
"#,
        log = log.display().to_string()
    );
    std::fs::write(&ssh, script).expect("fake ssh");
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).expect("chmod ssh");
    let config = base_config(&ssh, &identity, &known, true);
    let path = write_config(&root, &config);
    let daemon = start_daemon(&root, Some(&path));

    let host = request(&daemon, "GET", "/v1/remote-hosts/prod", "");
    assert!(host.starts_with("HTTP/1.1 200"), "{host}");
    let host: serde_json::Value = serde_json::from_str(body(&host)).expect("host json");
    assert_eq!(host["host"]["state"], "online", "{host}");
    let runtimes = request(&daemon, "GET", "/v1/remote-hosts/prod/runtimes", "");
    assert!(runtimes.starts_with("HTTP/1.1 200"), "{runtimes}");
    let runtimes: serde_json::Value = serde_json::from_str(body(&runtimes)).expect("runtimes");
    assert_eq!(runtimes["origin"], "external");
    assert_eq!(runtimes["control"], "observe");
    assert_eq!(runtimes["containers"], 1);

    let ssh_log = std::fs::read_to_string(&log).expect("ssh log");
    let lines: Vec<&str> = ssh_log.lines().collect();
    assert_eq!(
        lines.len(),
        1,
        "auto_connect must spawn exactly one ssh: {ssh_log}"
    );
    let invocation = lines[0];
    for expected in [
        "-F /dev/null",
        "BatchMode=yes",
        "StrictHostKeyChecking=yes",
        "UpdateHostKeys=no",
        "IdentitiesOnly=yes",
        "IdentityAgent=none",
        "PasswordAuthentication=no",
        "ForwardAgent=no",
        "ProxyCommand=none",
        "ControlMaster=no",
        "GlobalKnownHostsFile=/dev/null",
        "host.example",
        "/opt/harnessport/bin/harnessport-remote-connector",
        "--config /etc/harnessport/r8b-remote.json",
        "--stdio",
    ] {
        assert!(
            invocation.contains(expected),
            "ssh argv missing {expected}: {invocation}"
        );
    }
    assert!(!invocation.contains("PRIVATE-KEY-CANARY"));
}

const FAKE_REMOTE_CONNECTOR: &str = r#"#!/usr/bin/python3
import sys, json, time
MARKER = __MARKER__
sessions = [{
    "installation": {"environment_id": "env-remote", "engine_id": "dsh", "installation_id": "remote-install"},
    "native_session_id": "remote-ses-1",
    "project_id": "remote-proj"
}]
caps = [
    {"name": "session.read", "supported": True, "reason": None, "limits": None},
    {"name": "history.read", "supported": True, "reason": None, "limits": None},
    {"name": "session.send", "supported": True, "reason": None, "limits": None}
]
for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    request = json.loads(line)
    rid = request.get("id")
    method = request.get("method")
    params = request.get("params") or {}
    if method == "initialize":
        result = {"protocol_version": "r8b/1", "environment_id": "env-remote", "connector_id": "connector-1",
                  "host_os": "linux", "capabilities": [], "journal_epoch": 5}
    elif method == "runtime.inventory":
        result = {"inventory": {"runtimes": [], "containers": []}}
    elif method == "adapter.open":
        result = {"adapter_id": params.get("adapter_id"), "engine_id": "dsh", "opened": True}
    elif method == "adapter.close":
        result = {"adapter_id": params.get("adapter_id"), "closed": True}
    elif method == "adapter.rpc":
        m = params.get("method")
        if m == "detect":
            result = caps
        elif m == "listSessions":
            result = {"sessions": sessions}
        elif m == "getHistory":
            result = {"schema": "harnessport.history.v1", "session_ref": sessions[0], "messages": []}
        else:
            result = {}
    elif method == "adapter.dispatch":
        payload = params.get("params") or {}
        with open(MARKER, "a", encoding="utf-8") as handle:
            handle.write("dispatch\n")
        time.sleep(30)
        result = {"accepted": True, "requestId": payload.get("requestId"), "status": "completed",
                  "sendCount": 1, "session_ref": payload.get("sessionRef")}
    elif method == "adapter.dispatch_status":
        result = {"found": False, "entry": None}
    elif method == "events.subscribe":
        result = {"cursor": 0, "journal_epoch": 5}
    elif method == "events.poll":
        result = {"events": [], "next_cursor": params.get("cursor", 0), "journal_epoch": 5}
    else:
        result = {}
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": rid, "result": result}) + "\n")
    sys.stdout.flush()
"#;

fn env_grant(permission: &str, expires: u64) -> serde_json::Value {
    serde_json::json!({
        "id": format!("g-{permission}"),
        "permission": permission,
        "expires_at_unix_ms": expires,
        "scope": {"environment_id": "env-remote", "installation_id": null, "session_ref": null, "task_id": null}
    })
}

fn write_fake_connector_ssh(ssh: &Path, marker: &Path) {
    let marker_json = serde_json::to_string(&marker.display().to_string()).expect("marker json");
    let script = FAKE_REMOTE_CONNECTOR.replace("__MARKER__", &marker_json);
    std::fs::write(ssh, script).expect("fake ssh");
    std::fs::set_permissions(ssh, std::fs::Permissions::from_mode(0o755)).expect("chmod ssh");
}

#[test]
fn r8b_only_startup_discovers_remote_session_and_recovers_task_after_restart() {
    let root = temp_root("binding-startup");
    let (ssh, identity, known, _ssh_config) = write_ssh_files(&root);
    let marker = root.join("dispatch.marker");
    write_fake_connector_ssh(&ssh, &marker);
    let expires = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_millis() as u64
        + 300_000;
    let mut config = base_config(&ssh, &identity, &known, true);
    config["adapter_bindings"] = serde_json::json!([{
        "host_id": "prod",
        "adapter_id": "remote-adapter",
        "installation_id": "remote-install",
        "engine_id": "dsh"
    }]);
    let mut grants = config["grants"].as_array().expect("grants").clone();
    for permission in [
        "session.read",
        "history.read",
        "session.send",
        "task.read",
        "task.cancel",
    ] {
        grants.push(env_grant(permission, expires));
    }
    config["grants"] = serde_json::Value::Array(grants);
    let config_path = write_config(&root, &config);

    let daemon = start_daemon(&root, Some(&config_path));
    let environments = request(&daemon, "GET", "/v1/environments", "");
    assert!(environments.starts_with("HTTP/1.1 200"), "{environments}");
    assert!(
        body(&environments).contains("env-remote") && body(&environments).contains("remote_host"),
        "r8b-only startup обязан зарегистрировать remote environment: {environments}"
    );
    let engines = request(&daemon, "GET", "/v1/remote-hosts/prod/engines", "");
    assert!(engines.starts_with("HTTP/1.1 200"), "{engines}");
    let engines: serde_json::Value = serde_json::from_str(body(&engines)).expect("engines json");
    let listed = engines["engines"].as_array().expect("engine list");
    assert!(
        listed.iter().any(|engine| {
            engine["installation_id"] == "remote-install"
                && engine["sessions"][0]["native_session_id"] == "remote-ses-1"
        }),
        "remote discovery без ручного env setup должен вернуть сессию: {engines}"
    );
    let sessions = request(&daemon, "GET", "/v1/sessions?environment_id=env-remote", "");
    assert!(sessions.starts_with("HTTP/1.1 200"), "{sessions}");
    assert!(
        body(&sessions).contains("remote-ses-1"),
        "FK-зависимая session row должна сохраниться после регистрации environment: {sessions}"
    );

    let task_body = serde_json::json!({
        "session_ref": {
            "installation": {"environment_id": "env-remote", "engine_id": "dsh", "installation_id": "remote-install"},
            "native_session_id": "remote-ses-1",
            "project_id": "remote-proj"
        },
        "request_id": "remote-restart-1",
        "text": "interrupted remote task"
    })
    .to_string();
    let address = daemon.address.clone();
    let token = daemon.token.clone();
    let worker = std::thread::spawn(move || {
        let _ = request_raw(&address, Some(&token), "POST", "/v1/tasks", &task_body);
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    while !marker.exists() {
        assert!(
            Instant::now() < deadline,
            "remote dispatch не дошёл до фейкового коннектора"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(200));
    drop(daemon);
    let _ = worker.join();

    let restarted = start_daemon(&root, Some(&config_path));
    let tasks = request(&restarted, "GET", "/v1/tasks", "");
    assert!(tasks.starts_with("HTTP/1.1 200"), "{tasks}");
    assert!(
        body(&tasks).contains("disconnected"),
        "r8b-only restart обязан восстановить прерванную задачу: {tasks}"
    );
}

#[test]
fn r8b_remote_environment_colliding_with_local_binding_is_rejected_before_ssh() {
    let root = temp_root("collision");
    let (ssh, identity, known, _ssh_config) = write_ssh_files(&root);
    let marker = root.join("ssh-spawned");
    std::fs::write(
        &ssh,
        format!("#!/bin/sh\ntouch {}\nexit 0\n", marker.display()),
    )
    .expect("ssh");
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).expect("chmod ssh");
    let r8b = base_config(&ssh, &identity, &known, false);
    let r8b_path = write_config(&root, &r8b);

    let manifest = std::fs::canonicalize(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../adapters/pi/manifest.json"),
    )
    .expect("manifest");
    let expires = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_millis() as u64
        + 120_000;
    let r7 = serde_json::json!({
        "bindings": [{
            "manifest": manifest.display().to_string(),
            "environment_id": "env-remote",
            "installation_id": "local-install",
            "engine_id": "pi"
        }],
        "environments": [{
            "id": "env-remote", "host_os": "linux", "kind": "wsl_distro",
            "locator": "local://env-remote", "state": "online"
        }],
        "grants": [{
            "id": "g-read", "permission": "session.read", "expires_at_unix_ms": expires,
            "scope": {"environment_id": "env-remote"}
        }]
    });
    let r7_path = root.join("r7.json");
    std::fs::write(&r7_path, serde_json::to_vec_pretty(&r7).expect("json")).expect("r7 config");

    let state_dir = root.join("state");
    let mut child = Command::new(env!("CARGO_BIN_EXE_harnessportd"))
        .arg("--bind")
        .arg("127.0.0.1:0")
        .arg("--state")
        .arg(&state_dir)
        .arg("--r7-config")
        .arg(&r7_path)
        .arg("--r8b-config")
        .arg(&r8b_path)
        .env("HARNESSPORT_ALLOW_BOOT", "0")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn harnessportd");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            assert!(
                !status.success(),
                "коллизия environment id должна завершить запуск"
            );
            let mut stderr = String::new();
            if let Some(mut pipe) = child.stderr.take() {
                let _ = pipe.read_to_string(&mut stderr);
            }
            assert!(
                stderr.contains("IdentityMismatch") || stderr.contains("конфликт"),
                "ожидался typed отказ коллизии: {stderr}"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "daemon не отклонил коллизию environment id"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        !marker.exists(),
        "SSH не должен запускаться при отклонённой коллизии"
    );
}

#[test]
fn second_core_same_state_is_rejected_before_ssh_and_first_stays_owner() {
    let root = temp_root("second-core");
    let first = start_daemon(&root, None);
    let token_before = std::fs::read_to_string(root.join("state/api-token")).expect("token");

    let (ssh, identity, known, _ssh_config) = write_ssh_files(&root);
    let marker = root.join("ssh-spawned");
    std::fs::write(
        &ssh,
        format!("#!/bin/sh\ntouch {}\nexit 0\n", marker.display()),
    )
    .expect("ssh");
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).expect("chmod ssh");
    let config = base_config(&ssh, &identity, &known, true);
    let config_path = write_config(&root, &config);

    let mut second = Command::new(env!("CARGO_BIN_EXE_harnessportd"))
        .arg("--bind")
        .arg("127.0.0.1:0")
        .arg("--state")
        .arg(root.join("state"))
        .arg("--r8b-config")
        .arg(&config_path)
        .env("HARNESSPORT_ALLOW_BOOT", "0")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn second harnessportd");
    let deadline = Instant::now() + Duration::from_secs(10);
    let stderr = loop {
        if let Some(status) = second.try_wait().expect("try_wait") {
            assert!(!status.success(), "второй Core не должен стартовать");
            let mut stderr = String::new();
            if let Some(mut pipe) = second.stderr.take() {
                let _ = pipe.read_to_string(&mut stderr);
            }
            break stderr;
        }
        assert!(Instant::now() < deadline, "второй Core не завершился");
        std::thread::sleep(Duration::from_millis(25));
    };
    assert!(
        stderr.contains("уже используется") || stderr.contains("Conflict"),
        "ожидался typed отказ блокировки: {stderr}"
    );
    assert!(
        !marker.exists(),
        "второй Core не должен запускать SSH до блокировки"
    );
    let token_after = std::fs::read_to_string(root.join("state/api-token")).expect("token");
    assert_eq!(
        token_before, token_after,
        "второй Core не должен переписывать token"
    );
    let hosts = request(&first, "GET", "/v1/remote-hosts", "");
    assert!(
        hosts.starts_with("HTTP/1.1 200"),
        "первый Core должен остаться рабочим: {hosts}"
    );
    assert_eq!(body(&hosts), r#"{"hosts":[]}"#);
}

#[test]
fn busy_loopback_port_writes_no_state_and_spawns_no_child() {
    let root = temp_root("busy-port");
    let (ssh, identity, known, _ssh_config) = write_ssh_files(&root);
    let marker = root.join("ssh-spawned");
    std::fs::write(
        &ssh,
        format!("#!/bin/sh\ntouch {}\nexit 0\n", marker.display()),
    )
    .expect("ssh");
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).expect("chmod ssh");
    let config = base_config(&ssh, &identity, &known, true);
    let config_path = write_config(&root, &config);
    let state_dir = root.join("state");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("hold port");
    let address = listener.local_addr().expect("addr");

    let mut child = Command::new(env!("CARGO_BIN_EXE_harnessportd"))
        .arg("--bind")
        .arg(address.to_string())
        .arg("--state")
        .arg(&state_dir)
        .arg("--r8b-config")
        .arg(&config_path)
        .env("HARNESSPORT_ALLOW_BOOT", "0")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn harnessportd on busy port");
    let deadline = Instant::now() + Duration::from_secs(10);
    let stderr = loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            assert!(
                !status.success(),
                "занятый порт должен завершить запуск ошибкой"
            );
            let mut stderr = String::new();
            if let Some(mut pipe) = child.stderr.take() {
                let _ = pipe.read_to_string(&mut stderr);
            }
            break stderr;
        }
        assert!(
            Instant::now() < deadline,
            "daemon не завершился на занятом порту"
        );
        std::thread::sleep(Duration::from_millis(25));
    };
    assert!(
        stderr.contains("bind") || stderr.contains("Address already in use"),
        "ожидалась ошибка bind: {stderr}"
    );
    assert!(
        !state_dir.exists(),
        "занятый порт не должен создавать каталог состояния"
    );
    assert!(!marker.exists(), "занятый порт не должен запускать SSH");
    drop(listener);
}
