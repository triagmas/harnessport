//! R4: Core ↔ независимый Pi adapter через manifest v1 IPC (fixture SDK).

use harnessport_core::events::RequestLedger;
use harnessport_core::plugin_process::{PluginProcess, ProcessAdapter};
use harnessport_core::ports::plugin::PluginPort;
use harnessport_protocol::errors::ErrorCode;
use harnessport_protocol::identity::{EnvironmentId, SessionRef};
use harnessport_protocol::ipc::RequestScope;
use std::sync::Arc;
use tokio::sync::Mutex;

fn repository_root() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
}

fn unique_dir(tag: &str) -> std::path::PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("время")
        .as_nanos();
    std::env::temp_dir().join(format!("harnessport-{tag}-{}-{stamp}", std::process::id()))
}

fn fixture_root() -> std::path::PathBuf {
    let root = unique_dir("pi-sessions");
    let project = root.join("--proj--");
    std::fs::create_dir_all(&project).expect("project dir");
    let entries = [
        r#"{"type":"session","version":3,"id":"session-branch","timestamp":"2026-01-01T00:00:00.000Z","cwd":"/work/proj"}"#,
        r#"{"type":"message","id":"m1","parentId":null,"timestamp":"2026-01-01T00:00:01.000Z","message":{"role":"user","content":[{"type":"text","text":"q1"}]}}"#,
        r#"{"type":"message","id":"m2","parentId":"m1","timestamp":"2026-01-01T00:00:02.000Z","message":{"role":"assistant","content":[{"type":"text","text":"a1"}]}}"#,
        r#"{"type":"message","id":"m3","parentId":"m2","timestamp":"2026-01-01T00:00:03.000Z","message":{"role":"user","content":[{"type":"text","text":"branch-q"}]}}"#,
        r#"{"type":"message","id":"m4","parentId":"m2","timestamp":"2026-01-01T00:00:04.000Z","message":{"role":"user","content":[{"type":"text","text":"branch-2"}]}}"#,
    ];
    std::fs::write(
        project.join("session-branch.jsonl"),
        entries.join("\n") + "\n",
    )
    .expect("session");
    root
}

async fn pi_process(root: &std::path::Path, dir: &std::path::Path) -> PluginProcess {
    let index = repository_root().join("adapters/pi/index.mjs");
    let sdk_fixture = repository_root().join("adapters/pi/test/sdk-fixture.mjs");
    let wrapper = dir.join("wrapper.mjs");
    std::fs::write(
        &wrapper,
        format!(
            "process.env.HARNESSPORT_PI_SDK = {};\nprocess.env.HARNESSPORT_PI_SESSIONS = {};\nprocess.env.HARNESSPORT_PI_INSTALLATION = 'pi-install';\nawait import({});\n",
            serde_json::to_string(&sdk_fixture.display().to_string()).expect("sdk"),
            serde_json::to_string(&root.display().to_string()).expect("root"),
            serde_json::to_string(&format!("file:///{}", index.to_string_lossy().replace('\\', "/"))).expect("index"),
        ),
    )
    .expect("wrapper");
    PluginProcess::spawn(&["node".to_string(), wrapper.display().to_string()])
        .await
        .expect("pi-адаптер стартует")
}

fn scope(environment: &str) -> RequestScope {
    RequestScope {
        environment_id: EnvironmentId::new(environment).expect("id"),
        installation_id: Some("pi-install".to_string()),
        session_ref: None,
        task_id: None,
        request_id: Some("req-pi-1".to_string()),
    }
}

fn session() -> SessionRef {
    SessionRef {
        installation: harnessport_protocol::identity::EngineInstallationRef {
            environment_id: EnvironmentId::new("env-pi").expect("id"),
            engine_id: "pi".to_string(),
            installation_id: "pi-install".to_string(),
        },
        native_session_id: "session-branch".to_string(),
        project_id: None,
    }
}

#[tokio::test]
async fn pi_adapter_lists_history_and_branching_through_core() {
    let root = fixture_root();
    let dir = unique_dir("pi-adapter");
    std::fs::create_dir_all(&dir).expect("dir");
    let mut process = pi_process(&root, &dir).await;

    let init = process
        .call_scoped("initialize", serde_json::json!({}), Some(scope("env-pi")))
        .await
        .expect("initialize");
    assert_eq!(init.get("sdkApi").and_then(|v| v.as_str()), Some("1"));

    let caps = process
        .call_scoped("detect", serde_json::json!({}), Some(scope("env-pi")))
        .await
        .expect("detect");
    let caps = caps
        .get("capabilities")
        .and_then(|v| v.as_array())
        .expect("capabilities");
    let read = caps
        .iter()
        .find(|c| c.get("name").and_then(|v| v.as_str()) == Some("session.read"))
        .expect("read");
    assert_eq!(read.get("supported").and_then(|v| v.as_bool()), Some(true));
    let send = caps
        .iter()
        .find(|c| c.get("name").and_then(|v| v.as_str()) == Some("session.send"))
        .expect("send");
    assert_eq!(send.get("supported").and_then(|v| v.as_bool()), Some(false));

    let listed = process
        .call_scoped("listSessions", serde_json::json!({}), Some(scope("env-pi")))
        .await
        .expect("listSessions");
    let sessions = listed
        .get("sessions")
        .and_then(|v| v.as_array())
        .expect("sessions");
    assert_eq!(sessions.len(), 1);
    assert_eq!(
        sessions[0]
            .get("native_session_id")
            .and_then(|v| v.as_str()),
        Some("session-branch")
    );

    let history = process
        .call_scoped(
            "getHistory",
            serde_json::json!({ "sessionRef": session(), "leafId": "m3" }),
            Some(scope("env-pi")),
        )
        .await
        .expect("getHistory");
    assert_eq!(history.get("leaf_id").and_then(|v| v.as_str()), Some("m3"));
    let messages = history
        .get("messages")
        .and_then(|v| v.as_array())
        .expect("messages");
    assert_eq!(messages.len(), 3);
    let tree = history
        .get("tree")
        .and_then(|v| v.as_array())
        .expect("tree");
    assert!(
        tree.iter()
            .any(|node| node.get("id").and_then(|v| v.as_str()) == Some("m4"))
    );
    let branches = history
        .get("branches")
        .and_then(|v| v.as_array())
        .expect("branches");
    assert_eq!(branches.len(), 1);

    let watch = process
        .call_scoped(
            "watchSession",
            serde_json::json!({ "sessionRef": session(), "cursor": "m1", "maxEvents": 10 }),
            Some(scope("env-pi")),
        )
        .await
        .expect("watchSession");
    assert_eq!(
        watch.get("mode").and_then(|v| v.as_str()),
        Some("file-snapshot")
    );
    let ids: Vec<_> = watch
        .get("events")
        .and_then(|v| v.as_array())
        .expect("events")
        .iter()
        .filter_map(|event| event.get("id").and_then(|v| v.as_str()))
        .collect();
    assert_eq!(ids, vec!["m2", "m3", "m4"]);
    assert_eq!(watch.get("cursor").and_then(|v| v.as_str()), Some("m4"));

    process.shutdown().await;
    let _ = std::fs::remove_dir_all(root);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn pi_adapter_rejects_foreign_scope_and_missing_session() {
    let root = fixture_root();
    let dir = unique_dir("pi-scope");
    std::fs::create_dir_all(&dir).expect("dir");
    let mut process = pi_process(&root, &dir).await;

    let foreign = process
        .call_scoped(
            "getHistory",
            serde_json::json!({ "sessionRef": session() }),
            Some(scope("env-other")),
        )
        .await;
    assert!(matches!(foreign, Err(error) if error.code == ErrorCode::PermissionRequired));

    let mut unknown = session();
    unknown.native_session_id = "missing".to_string();
    let missing = process
        .call_scoped(
            "getHistory",
            serde_json::json!({ "sessionRef": unknown }),
            Some(scope("env-pi")),
        )
        .await;
    assert!(matches!(missing, Err(error) if error.code == ErrorCode::SessionNotFound));

    process.shutdown().await;
    let _ = std::fs::remove_dir_all(root);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn pi_manifest_loads_through_production_manifest_path() {
    let path = repository_root().join("adapters/pi/manifest.json");
    let ledger = Arc::new(Mutex::new(RequestLedger::new()));
    let mut adapter = ProcessAdapter::from_manifest_path_memory_only(&path, ledger)
        .await
        .expect("manifest Pi грузится");
    assert_eq!(adapter.manifest().engine.as_deref(), Some("pi"));
    adapter.shutdown().await;
}
