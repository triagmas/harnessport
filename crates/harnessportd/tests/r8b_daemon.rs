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
