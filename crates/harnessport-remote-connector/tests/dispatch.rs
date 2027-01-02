//! Direct connector dispatch tests: durable at-most-once identity, fail-closed
//! terminal-save handling and corrupt-journal behavior.
#![cfg(unix)]

use harnessport_protocol::errors::ErrorCode;
use harnessport_protocol::identity::{EngineInstallationRef, EnvironmentId, HostOs, SessionRef};
use harnessport_protocol::ipc::{RequestScope, SDK_API_VERSION};
use harnessport_protocol::remote::R8B_PROTOCOL_VERSION;
use harnessport_remote_connector::Connector;
use harnessport_remote_connector::config::{
    AdapterConfig, ConnectorConfig, LimitsConfig, RuntimesConfig,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static COUNTER: AtomicU64 = AtomicU64::new(0);

const NORMAL_ADAPTER_PY: &str = r#"import json, sys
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
    else:
        result = {"ok": True, "echo": method}
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": rid, "result": result}) + "\n")
    sys.stdout.flush()
"#;

const GATED_ADAPTER_PY: &str = r#"import json, os, sys, time
counter = sys.argv[1]
gate = sys.argv[2]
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
        deadline = time.time() + 10
        while not os.path.exists(gate) and time.time() < deadline:
            time.sleep(0.01)
        result = {"accepted": True, "requestId": params.get("requestId"), "status": "completed", "sendCount": 1}
    else:
        result = {"ok": True, "echo": method}
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": rid, "result": result}) + "\n")
    sys.stdout.flush()
"#;

struct Fixture {
    root: PathBuf,
    state: PathBuf,
    counter: PathBuf,
    gate: PathBuf,
    config: ConnectorConfig,
}

fn temp_root(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "harnessport-remote-dispatch-{name}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&path).expect("temp root");
    path
}

fn fixture(name: &str, script: &str, gated: bool) -> Fixture {
    let root = temp_root(name);
    let state = root.join("state");
    std::fs::create_dir_all(&state).expect("state dir");
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700))
            .expect("chmod state dir");
    }
    let counter = root.join("counter.log");
    let gate = root.join("gate");
    let adapter = root.join("adapter.py");
    std::fs::write(&adapter, script).expect("adapter script");
    let manifest = root.join("manifest.json");
    let mut entry = vec![
        "/usr/bin/python3".to_string(),
        adapter.display().to_string(),
        counter.display().to_string(),
    ];
    if gated {
        entry.push(gate.display().to_string());
    }
    let entry_text = serde_json::to_string(&entry).expect("entry");
    std::fs::write(
        &manifest,
        format!(
            r#"{{"id":"fake-remote","kind":"engine-adapter","version":"0.1.0","sdk_api":"{SDK_API_VERSION}","engine":"dsh","entry":{entry_text},"permissions":[]}}"#
        ),
    )
    .expect("manifest");
    let config = ConnectorConfig {
        version: R8B_PROTOCOL_VERSION.to_string(),
        environment_id: "remote-env".to_string(),
        connector_id: "remote-connector-1".to_string(),
        host_os: HostOs::Linux,
        state_dir: state.clone(),
        adapters: vec![AdapterConfig {
            id: "fake-adapter".to_string(),
            engine_id: "dsh".to_string(),
            manifest,
        }],
        runtimes: RuntimesConfig::default(),
        limits: LimitsConfig {
            call_timeout_ms: 5_000,
            event_journal_capacity: 8,
            max_dispatch_entries: 64,
        },
    };
    Fixture {
        root,
        state,
        counter,
        gate,
        config,
    }
}

fn environment() -> EnvironmentId {
    EnvironmentId::new("remote-env").expect("env")
}

fn session() -> SessionRef {
    SessionRef {
        installation: EngineInstallationRef {
            environment_id: environment(),
            engine_id: "dsh".to_string(),
            installation_id: "install-1".to_string(),
        },
        native_session_id: "sess-1".to_string(),
        project_id: None,
    }
}

fn scope() -> RequestScope {
    RequestScope {
        environment_id: environment(),
        installation_id: Some("install-1".to_string()),
        session_ref: Some(session()),
        task_id: None,
        request_id: Some("req-1".to_string()),
    }
}

fn dispatch_params(dispatch_id: &str, fingerprint: &str, request_id: &str, text: &str) -> Value {
    let session_ref = serde_json::to_value(session()).expect("session ref");
    json!({
        "adapter_id": "fake-adapter",
        "dispatch_id": dispatch_id,
        "fingerprint": fingerprint,
        "params": {
            "sessionRef": session_ref,
            "text": text,
            "requestId": request_id,
        }
    })
}

async fn initialize(connector: &mut Connector) {
    let handshake = connector
        .handle(
            "initialize",
            json!({"protocol_version": R8B_PROTOCOL_VERSION}),
            None,
        )
        .await
        .expect("initialize");
    assert!(handshake["journal_epoch"].as_u64().unwrap_or(0) > 0);
}

async fn close_adapter(connector: &mut Connector) {
    let _ = connector
        .handle("adapter.close", json!({"adapter_id": "fake-adapter"}), None)
        .await;
}

fn send_count(counter: &Path) -> usize {
    match std::fs::read_to_string(counter) {
        Ok(text) => text.lines().filter(|line| *line == "send").count(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
        Err(error) => panic!("counter read: {error}"),
    }
}

async fn wait_until(condition: impl Fn() -> bool, what: &str) {
    let start = Instant::now();
    while !condition() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "timeout waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn dispatch_is_sanitized_idempotent_and_rejects_changed_fingerprint() {
    let fixture = fixture("idempotent", NORMAL_ADAPTER_PY, false);
    let mut connector = Connector::load(fixture.config.clone()).expect("load connector");
    initialize(&mut connector).await;
    let dispatch_id = "a".repeat(64);
    let fingerprint = "b".repeat(64);
    let params = dispatch_params(&dispatch_id, &fingerprint, "req-1", "do remote work");

    let first = connector
        .handle("adapter.dispatch", params.clone(), Some(scope()))
        .await
        .expect("first dispatch");
    assert_eq!(first["accepted"], true);
    assert_eq!(first["requestId"], "req-1");
    assert_eq!(first["sendCount"], 1);
    assert!(
        first.get("text").is_none(),
        "prompt text must not be echoed"
    );
    assert_eq!(send_count(&fixture.counter), 1);

    // Duplicate identity returns the durable stored response without a send.
    let duplicate = connector
        .handle("adapter.dispatch", params, Some(scope()))
        .await
        .expect("duplicate dispatch");
    assert_eq!(duplicate, first);
    assert_eq!(send_count(&fixture.counter), 1);

    // Same dispatch id with a different payload/fingerprint conflicts before
    // any adapter call.
    let changed = dispatch_params(&dispatch_id, &"c".repeat(64), "req-1", "different prompt");
    let error = connector
        .handle("adapter.dispatch", changed, Some(scope()))
        .await
        .expect_err("changed fingerprint must conflict");
    assert_eq!(error.code, ErrorCode::Conflict);
    assert_eq!(send_count(&fixture.counter), 1);

    close_adapter(&mut connector).await;
    let _ = std::fs::remove_dir_all(&fixture.root);
}

#[tokio::test]
async fn terminal_save_failure_returns_error_keeps_unknown_and_never_redispatches() {
    let fixture = fixture("terminal-save", GATED_ADAPTER_PY, true);
    let mut connector = Connector::load(fixture.config.clone()).expect("load connector");
    initialize(&mut connector).await;
    let dispatch_id = "d".repeat(64);
    let fingerprint = "e".repeat(64);
    let params = dispatch_params(&dispatch_id, &fingerprint, "req-1", "gated prompt");

    let dispatch = connector.handle("adapter.dispatch", params.clone(), Some(scope()));
    let watcher = async {
        wait_until(|| fixture.counter.exists(), "adapter send counter").await;
        let journal_json = fixture.state.join("journal.json");
        let backup = fixture.state.join("journal.json.corrupt-backup");
        std::fs::rename(&journal_json, &backup).expect("move journal data");
        std::fs::create_dir(&journal_json).expect("replace data with directory");
        std::fs::write(&fixture.gate, b"go").expect("release adapter");
    };
    let (dispatch_result, ()) = tokio::join!(dispatch, watcher);
    let error = dispatch_result.expect_err("terminal save failure must not return success");
    assert_eq!(error.code, ErrorCode::JournalUnavailable);
    assert_eq!(send_count(&fixture.counter), 1);

    // The durable claim is still present in the journal backup; after the data
    // file became unreadable/corrupt, duplicate dispatch must fail closed
    // instead of reaching the adapter again.
    let error = connector
        .handle("adapter.dispatch", params.clone(), Some(scope()))
        .await
        .expect_err("corrupt journal must reject duplicate dispatch");
    assert_eq!(error.code, ErrorCode::JournalUnavailable);
    assert_eq!(send_count(&fixture.counter), 1);

    // Reopening the corrupt journal must fail closed at load: journal.json is
    // now a directory, so the stronger path validation rejects it before any
    // connector/epoch/service can be constructed. It must not silently create
    // a new epoch or overwrite the ambiguous durable claim in the backup.
    let backup = fixture.state.join("journal.json.corrupt-backup");
    let load_error = match Connector::load(fixture.config.clone()) {
        Ok(_) => panic!("directory-backed journal must fail closed at load"),
        Err(error) => error,
    };
    assert_eq!(
        load_error.code,
        ErrorCode::JournalUnavailable,
        "{load_error:?}"
    );
    assert!(backup.is_file(), "durable backup must be retained");
    assert!(
        std::fs::read_to_string(&backup)
            .expect("backup readable")
            .contains(&dispatch_id),
        "durable backup must retain the claimed dispatch identity"
    );
    assert!(
        fixture.state.join("journal.json").is_dir(),
        "invalid journal.json path must be retained, not silently replaced"
    );
    // A stale in-memory connector still fails closed on duplicate lookup and
    // never reaches the adapter again.
    let error = connector
        .handle("adapter.dispatch", params.clone(), Some(scope()))
        .await
        .expect_err("corrupt journal must reject duplicate dispatch after load refusal");
    assert_eq!(error.code, ErrorCode::JournalUnavailable);
    assert_eq!(send_count(&fixture.counter), 1);

    let _ = std::fs::remove_dir_all(&fixture.root);
}

#[tokio::test]
async fn corrupt_or_partial_journal_fails_closed_before_any_adapter_call() {
    let fixture = fixture("corrupt-claim", NORMAL_ADAPTER_PY, false);
    let mut connector = Connector::load(fixture.config.clone()).expect("load connector");
    initialize(&mut connector).await;
    std::fs::write(
        fixture.state.join("journal.json"),
        b"{\"version\":\"r8b/1\",\"epoch\":",
    )
    .expect("partially overwrite journal data");

    let params = dispatch_params(&"f".repeat(64), &"1".repeat(64), "req-1", "must not send");
    let error = connector
        .handle("adapter.dispatch", params, Some(scope()))
        .await
        .expect_err("partial journal must fail closed");
    assert_eq!(error.code, ErrorCode::JournalUnavailable);
    assert_eq!(send_count(&fixture.counter), 0);

    let _ = std::fs::remove_dir_all(&fixture.root);
}

#[tokio::test]
async fn initialize_fails_closed_when_journal_is_missing_one_half() {
    let fixture = fixture("partial-init", NORMAL_ADAPTER_PY, false);
    std::fs::create_dir_all(&fixture.state).expect("state dir");
    std::fs::write(
        fixture.state.join("journal.meta"),
        br#"{"version":"r8b/1","epoch":123}"#,
    )
    .expect("write meta only");

    let mut connector = Connector::load(fixture.config.clone()).expect("load connector");
    let error = connector
        .handle(
            "initialize",
            json!({"protocol_version": R8B_PROTOCOL_VERSION}),
            None,
        )
        .await
        .expect_err("partial journal must fail closed on initialize");
    assert_eq!(error.code, ErrorCode::JournalUnavailable);
    assert!(!fixture.state.join("journal.json").exists());
    assert_eq!(send_count(&fixture.counter), 0);

    let _ = std::fs::remove_dir_all(&fixture.root);
}

#[tokio::test]
async fn pending_terminal_commit_marker_on_reopen_downgrades_without_resend() {
    let fixture = fixture("commit-marker", NORMAL_ADAPTER_PY, false);
    let mut connector = Connector::load(fixture.config.clone()).expect("load connector");
    initialize(&mut connector).await;
    let dispatch_id = "9".repeat(64);
    let fingerprint = "8".repeat(64);
    let params = dispatch_params(&dispatch_id, &fingerprint, "req-1", "marker prompt");
    let first = connector
        .handle("adapter.dispatch", params.clone(), Some(scope()))
        .await
        .expect("first dispatch");
    assert_eq!(first["accepted"], true);
    assert_eq!(send_count(&fixture.counter), 1);
    close_adapter(&mut connector).await;
    drop(connector);

    // Simulate a crash after the terminal journal rename but before marker
    // cleanup: the durable file still says completed, the marker says the
    // terminal commit was not confirmed.
    let marker = fixture.state.join("journal.commit");
    std::fs::write(
        &marker,
        serde_json::to_vec(&json!({
            "version": "r8b/1",
            "dispatches": [dispatch_id],
        }))
        .expect("marker json"),
    )
    .expect("write marker");

    let mut reopened = Connector::load(fixture.config.clone()).expect("reopen connector");
    initialize(&mut reopened).await;
    assert!(
        !marker.exists(),
        "initialize must recover and clear the pending commit marker"
    );
    let duplicate = reopened
        .handle("adapter.dispatch", params, Some(scope()))
        .await
        .expect("duplicate dispatch must be deduplicated, not resent");
    assert_eq!(duplicate["accepted"], false);
    assert_eq!(duplicate["deduplicated"], true);
    assert_eq!(duplicate["status"], "outcome_unknown");
    assert_eq!(
        send_count(&fixture.counter),
        1,
        "recovered unknown entry must not cause a second adapter send"
    );
    close_adapter(&mut reopened).await;
    let _ = std::fs::remove_dir_all(&fixture.root);
}

const CRASH_AFTER_SEND_ADAPTER_PY: &str = r#"import json, sys
counter = sys.argv[1]
for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    req = json.loads(line)
    rid = req.get("id", 0)
    method = req.get("method")
    if method == "initialize":
        sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": rid, "result": {"sdkApi": "1"}}) + "\n")
        sys.stdout.flush()
    elif method == "sendMessage":
        with open(counter, "a", encoding="utf-8") as handle:
            handle.write("send\n")
        sys.exit(0)
    else:
        sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": rid, "result": {"ok": True}}) + "\n")
        sys.stdout.flush()
"#;

#[tokio::test]
async fn post_dispatch_transport_failure_is_unknown_and_duplicate_never_resends() {
    let fixture = fixture("post-dispatch-crash", CRASH_AFTER_SEND_ADAPTER_PY, false);
    let mut connector = Connector::load(fixture.config.clone()).expect("load connector");
    initialize(&mut connector).await;
    let dispatch_id = "7".repeat(64);
    let fingerprint = "6".repeat(64);
    let params = dispatch_params(&dispatch_id, &fingerprint, "req-1", "ambiguous prompt");
    let error = connector
        .handle("adapter.dispatch", params.clone(), Some(scope()))
        .await
        .expect_err("crash after send must not report success");
    assert_eq!(error.code, ErrorCode::Disconnected);
    assert_eq!(send_count(&fixture.counter), 1);

    let duplicate = connector
        .handle("adapter.dispatch", params.clone(), Some(scope()))
        .await
        .expect("duplicate must return durable ambiguity record");
    assert_eq!(duplicate["status"], "outcome_unknown", "{duplicate}");
    assert_eq!(duplicate["deduplicated"], true, "{duplicate}");
    assert_eq!(
        send_count(&fixture.counter),
        1,
        "duplicate не должен повторять send"
    );

    let raw = std::fs::read_to_string(fixture.state.join("journal.json")).expect("journal");
    assert!(
        raw.contains("\"unknown\""),
        "journal обязан хранить unknown: {raw}"
    );
    assert!(
        !raw.contains("\"failed\""),
        "journal не должен писать failed: {raw}"
    );
    let _ = std::fs::remove_dir_all(&fixture.root);
}
