//! Hermetic connector tests using the shipped binary and fake adapter script.
#![cfg(unix)]

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_root(name: &str) -> PathBuf {
    let base = std::env::temp_dir();
    let path = base.join(format!(
        "harnessport-r8b-connector-{name}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&path).expect("temp root");
    path
}

const ADAPTER_PY: &str = r#"import json, sys, time
counter = sys.argv[1]
for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    req = json.loads(line)
    rid = req.get("id", 0)
    method = req.get("method")
    params = req.get("params") or {}
    if method == "initialize":
        result = {"sdkApi": "1"}
    elif method == "sendMessage":
        with open(counter, "a", encoding="utf-8") as handle:
            handle.write("send\n")
        result = {"accepted": True, "requestId": params.get("requestId"), "status": "completed", "sendCount": 1, "text": "SECRET-PROMPT-CANARY"}
    elif method == "getCapabilities":
        result = {"capabilities": ["session.send"]}
    else:
        result = {"ok": True, "echo": method}
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": rid, "result": result}) + "\n")
    sys.stdout.flush()
"#;

fn fixture(name: &str) -> (PathBuf, PathBuf, PathBuf) {
    let root = temp_root(name);
    let state = root.join("state");
    std::fs::create_dir_all(&state).expect("state dir");
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700))
            .expect("chmod state dir");
    }
    let counter = root.join("counter.log");
    let adapter = root.join("adapter.py");
    std::fs::write(&adapter, ADAPTER_PY).expect("adapter script");
    let manifest = root.join("manifest.json");
    let entry = serde_json::to_string(&vec![
        "/usr/bin/python3".to_string(),
        adapter.display().to_string(),
        counter.display().to_string(),
    ])
    .expect("entry");
    std::fs::write(
        &manifest,
        format!(
            r#"{{"id":"fake-remote","kind":"engine-adapter","version":"0.1.0","sdk_api":"1","engine":"dsh","entry":{entry},"permissions":[]}}"#
        ),
    )
    .expect("manifest");
    let config = root.join(format!("connector-{name}.json"));
    let config_value = json!({
        "version": "r8b/1",
        "environment_id": "remote-env",
        "connector_id": "remote-connector-1",
        "host_os": "linux",
        "state_dir": state,
        "adapters": [{"id": "fake-adapter", "engine_id": "dsh", "manifest": manifest}],
        "limits": {"call_timeout_ms": 5000, "event_journal_capacity": 8, "max_dispatch_entries": 64}
    });
    std::fs::write(
        &config,
        serde_json::to_vec_pretty(&config_value).expect("config"),
    )
    .expect("write config");
    (root, state, config)
}

struct ConnectorProc {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl ConnectorProc {
    fn spawn(config: &Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_harnessport-remote-connector"))
            .arg("--config")
            .arg(config)
            .arg("--stdio")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn connector");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        Self {
            child,
            stdin,
            stdout,
            next_id: 1,
        }
    }

    fn call(
        &mut self,
        method: &str,
        params: Value,
        scope: Option<Value>,
    ) -> Result<Value, (String, String)> {
        let id = self.next_id;
        self.next_id += 1;
        let mut request = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        if let Some(scope) = scope {
            request["scope"] = scope;
        }
        writeln!(
            self.stdin,
            "{}",
            serde_json::to_string(&request).expect("request")
        )
        .expect("write request");
        self.stdin.flush().expect("flush");
        let mut line = String::new();
        self.stdout.read_line(&mut line).expect("read response");
        let response: Value = serde_json::from_str(&line).expect("json response");
        assert_eq!(response["id"], id, "response id: {line}");
        if let Some(error) = response.get("error") {
            return Err((
                error["code"].as_str().unwrap_or_default().to_string(),
                error["message"].as_str().unwrap_or_default().to_string(),
            ));
        }
        Ok(response.get("result").cloned().unwrap_or(Value::Null))
    }
}

impl Drop for ConnectorProc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn session_scope(request_id: &str) -> Value {
    json!({
        "environment_id": "remote-env",
        "installation_id": "install-1",
        "session_ref": {
            "installation": {
                "environment_id": "remote-env",
                "installation_id": "install-1",
                "engine_id": "dsh"
            },
            "native_session_id": "native-1"
        },
        "request_id": request_id
    })
}

fn dispatch_params(request_id: &str) -> Value {
    json!({
        "sessionRef": {
            "installation": {
                "environment_id": "remote-env",
                "installation_id": "install-1",
                "engine_id": "dsh"
            },
            "native_session_id": "native-1"
        },
        "text": "SECRET-PROMPT-CANARY",
        "requestId": request_id
    })
}

#[test]
fn dispatch_is_at_most_once_across_two_processes_and_conflicts_are_rejected() {
    let (_root, _state, config) = fixture("dispatch");
    let counter = config.parent().expect("root").join("counter.log");
    let mut first = ConnectorProc::spawn(&config);
    let handshake = first
        .call("initialize", json!({"protocol_version": "r8b/1"}), None)
        .expect("initialize first");
    assert_eq!(handshake["connector_id"], "remote-connector-1");
    assert_eq!(handshake["environment_id"], "remote-env");
    assert_eq!(handshake["host_os"], "linux");
    let epoch = handshake["journal_epoch"].as_u64().expect("epoch");
    let mut second = ConnectorProc::spawn(&config);
    let handshake2 = second
        .call(
            "initialize",
            json!({"protocol_version": "r8b/1", "expected_journal_epoch": epoch}),
            None,
        )
        .expect("initialize second");
    assert_eq!(handshake2["journal_epoch"], epoch);
    first
        .call("adapter.open", json!({"adapter_id": "fake-adapter"}), None)
        .expect("open first");
    second
        .call("adapter.open", json!({"adapter_id": "fake-adapter"}), None)
        .expect("open second");

    let dispatch_id = "a".repeat(64);
    let fingerprint = "b".repeat(64);
    let params = json!({
        "adapter_id": "fake-adapter",
        "dispatch_id": dispatch_id,
        "fingerprint": fingerprint,
        "params": dispatch_params("req-1"),
    });
    let scope = session_scope("req-1");
    // Send both requests before reading either response, so both processes
    // race through the cross-process file lock.
    for connector in [&mut first, &mut second] {
        let id = connector.next_id;
        connector.next_id += 1;
        let request = json!({
            "jsonrpc": "2.0", "id": id, "method": "adapter.dispatch",
            "params": params, "scope": scope,
        });
        writeln!(
            connector.stdin,
            "{}",
            serde_json::to_string(&request).expect("request")
        )
        .expect("write dispatch");
        connector.stdin.flush().expect("flush");
    }
    let mut results = Vec::new();
    for connector in [&mut first, &mut second] {
        let mut line = String::new();
        connector
            .stdout
            .read_line(&mut line)
            .expect("read dispatch");
        let response: Value = serde_json::from_str(&line).expect("json");
        assert!(response.get("error").is_none(), "dispatch error: {line}");
        results.push(response["result"].clone());
    }
    for result in &results {
        assert_eq!(result["requestId"], "req-1");
        assert!(
            result.get("text").is_none(),
            "prompt canary must not be returned: {result}"
        );
    }
    let count = std::fs::read_to_string(&counter)
        .unwrap_or_default()
        .lines()
        .count();
    assert_eq!(
        count, 1,
        "sendMessage must execute exactly once: {results:?}"
    );

    // Same dispatch_id with different fingerprint is a conflict; no new send.
    let conflict = first
        .call(
            "adapter.dispatch",
            json!({
                "adapter_id": "fake-adapter",
                "dispatch_id": "a".repeat(64),
                "fingerprint": "c".repeat(64),
                "params": dispatch_params("req-1"),
            }),
            Some(session_scope("req-1")),
        )
        .expect_err("conflict");
    assert_eq!(conflict.0, "CONFLICT");
    assert_eq!(
        std::fs::read_to_string(&counter)
            .unwrap_or_default()
            .lines()
            .count(),
        1
    );
}

#[test]
fn corrupt_or_missing_expected_journal_fails_closed() {
    let (_root, state, config) = fixture("journal");
    // Missing journal with expected epoch must fail closed (no silent reinit).
    let mut connector = ConnectorProc::spawn(&config);
    let error = connector
        .call(
            "initialize",
            json!({"protocol_version": "r8b/1", "expected_journal_epoch": 7}),
            None,
        )
        .expect_err("missing journal");
    assert_eq!(error.0, "JOURNAL_UNAVAILABLE");
    drop(connector);

    // Prepare a broken durable journal and try again.
    std::fs::write(state.join("journal.meta"), b"{broken").expect("meta");
    std::fs::write(state.join("journal.json"), b"{broken").expect("data");
    let mut connector = ConnectorProc::spawn(&config);
    let error = connector
        .call("initialize", json!({"protocol_version": "r8b/1"}), None)
        .expect_err("corrupt journal");
    assert_eq!(error.0, "JOURNAL_UNAVAILABLE");
}

#[test]
fn allowlist_and_handshake_fail_closed() {
    let (_root, _state, config) = fixture("allowlist");
    let mut connector = ConnectorProc::spawn(&config);
    let error = connector
        .call("initialize", json!({"protocol_version": "r8b/9"}), None)
        .expect_err("bad version");
    assert_eq!(error.0, "INCOMPATIBLE_VERSION");
    let error = connector
        .call("adapter.open", json!({"adapter_id": "fake-adapter"}), None)
        .expect_err("before initialize");
    assert_eq!(error.0, "INVALID_INPUT");
    connector
        .call("initialize", json!({"protocol_version": "r8b/1"}), None)
        .expect("initialize");
    let error = connector
        .call("shell.exec", json!({"cmd": "id"}), None)
        .expect_err("method allowlist");
    assert_eq!(error.0, "UNSUPPORTED");
    let error = connector
        .call(
            "adapter.rpc",
            json!({"adapter_id": "fake-adapter", "method": "sendMessage", "params": {}}),
            None,
        )
        .expect_err("sendMessage not in rpc allowlist");
    assert_eq!(error.0, "UNSUPPORTED");
    let error = connector
        .call(
            "adapter.rpc",
            json!({"adapter_id": "other", "method": "detect", "params": {}}),
            None,
        )
        .expect_err("unknown adapter");
    assert_eq!(error.0, "NOT_FOUND");
    let foreign = json!({
        "environment_id": "other-env",
        "session_ref": {
            "installation": {"environment_id": "other-env", "installation_id": "i", "engine_id": "dsh"},
            "native_session_id": "s"
        }
    });
    let error = connector
        .call(
            "adapter.rpc",
            json!({"adapter_id": "fake-adapter", "method": "listSessions", "params": {}}),
            Some(foreign),
        )
        .expect_err("foreign scope");
    assert_eq!(error.0, "PERMISSION_REQUIRED");
}

#[test]
fn open_close_refcounts_keep_shared_adapter_alive() {
    let (_root, _state, config) = fixture("refs");
    let mut connector = ConnectorProc::spawn(&config);
    connector
        .call("initialize", json!({"protocol_version": "r8b/1"}), None)
        .expect("initialize");
    connector
        .call("adapter.open", json!({"adapter_id": "fake-adapter"}), None)
        .expect("open 1");
    connector
        .call("adapter.open", json!({"adapter_id": "fake-adapter"}), None)
        .expect("open 2");
    connector
        .call("adapter.close", json!({"adapter_id": "fake-adapter"}), None)
        .expect("close 1");
    let result = connector
        .call(
            "adapter.rpc",
            json!({"adapter_id": "fake-adapter", "method": "detect", "params": {}}),
            None,
        )
        .expect("adapter still alive after one close");
    assert_eq!(result["echo"], "detect");
    connector
        .call("adapter.close", json!({"adapter_id": "fake-adapter"}), None)
        .expect("close 2");
}
