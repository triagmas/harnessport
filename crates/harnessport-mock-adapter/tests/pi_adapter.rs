//! R4: Core ↔ Pi adapter через production ProcessAdapter/PluginPort contract.

use harnessport_core::events::RequestLedger;
use harnessport_core::grants::{Grant, GrantScope, GrantStore};
use harnessport_core::plugin_process::ProcessAdapter;
use harnessport_core::ports::plugin::PluginPort;
use harnessport_protocol::capability::{Capability, CapabilitySet};
use harnessport_protocol::errors::ErrorCode;
use harnessport_protocol::identity::{EngineInstallationRef, EnvironmentId, SessionRef};
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tokio::sync::Mutex;

fn repository_root() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
}

fn unique_dir(tag: &str) -> std::path::PathBuf {
    let stamp = SystemTime::now()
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

fn manifest_with_wrapper(dir: &std::path::Path, root: &std::path::Path) -> std::path::PathBuf {
    let index = repository_root().join("adapters/pi/index.mjs");
    let sdk_fixture = repository_root().join("adapters/pi/test/sdk-fixture.mjs");
    let wrapper = dir.join("wrapper.mjs");
    std::fs::write(
        &wrapper,
        format!(
            "process.env.HARNESSPORT_PI_SDK = {};\nprocess.env.HARNESSPORT_PI_SESSIONS = {};\nprocess.env.HARNESSPORT_PI_ENVIRONMENT = 'env-pi';\nprocess.env.HARNESSPORT_PI_INSTALLATION = 'pi-install';\nawait import({});\n",
            serde_json::to_string(&sdk_fixture.display().to_string()).expect("sdk"),
            serde_json::to_string(&root.display().to_string()).expect("root"),
            serde_json::to_string(&format!("file:///{}", index.to_string_lossy().replace('\\', "/"))).expect("index"),
        ),
    )
    .expect("wrapper");
    let manifest = dir.join("manifest.json");
    std::fs::write(
        &manifest,
        r#"{
          "id": "harnessport-pi-fixture",
          "kind": "engine-adapter",
          "version": "0.1.0",
          "sdk_api": "1",
          "engine": "pi",
          "entry": ["node", "wrapper.mjs"],
          "permissions": ["session.read", "history.read", "session.watch"]
        }"#,
    )
    .expect("manifest");
    manifest
}

fn session() -> SessionRef {
    SessionRef {
        installation: EngineInstallationRef {
            environment_id: EnvironmentId::new("env-pi").expect("id"),
            engine_id: "pi".to_string(),
            installation_id: "pi-install".to_string(),
        },
        native_session_id: "session-branch".to_string(),
        project_id: None,
    }
}

fn grant_env(permission: &str) -> Grant {
    Grant {
        id: format!("g-env-{permission}"),
        permission: permission.to_string(),
        scope: GrantScope {
            environment_id: EnvironmentId::new("env-pi").expect("id"),
            installation_id: None,
            engine_id: None,
            session_ref: None,
            task_id: None,
        },
        expires_at: SystemTime::now() + Duration::from_secs(300),
    }
}

fn grant(permission: &str) -> Grant {
    Grant {
        id: format!("g-{permission}"),
        permission: permission.to_string(),
        scope: GrantScope {
            environment_id: EnvironmentId::new("env-pi").expect("id"),
            installation_id: Some("pi-install".to_string()),
            engine_id: Some("pi".to_string()),
            session_ref: Some(session()),
            task_id: None,
        },
        expires_at: SystemTime::now() + Duration::from_secs(300),
    }
}

async fn adapter(
    manifest: &std::path::Path,
    capabilities: &[&str],
    grants: Vec<Grant>,
) -> ProcessAdapter {
    let ledger = Arc::new(Mutex::new(RequestLedger::new()));
    let mut adapter = ProcessAdapter::from_manifest_path_memory_only(manifest, ledger)
        .await
        .expect("manifest Pi");
    let caps = CapabilitySet::from(
        capabilities
            .iter()
            .map(|name| Capability::supported(*name))
            .collect::<Vec<_>>(),
    );
    adapter = adapter.with_policy(caps, GrantStore::from(grants));
    adapter
}

#[tokio::test]
async fn pi_typed_core_contract_detect_list_history_watch() {
    let root = fixture_root();
    let dir = unique_dir("pi-typed");
    std::fs::create_dir_all(&dir).expect("dir");
    let manifest = manifest_with_wrapper(&dir, &root);
    let mut process = adapter(
        &manifest,
        &["session.read", "history.read", "session.watch"],
        vec![
            grant_env("session.read"),
            grant("session.read"),
            grant("session.watch"),
            grant("history.read"),
        ],
    )
    .await;
    let env = EnvironmentId::new("env-pi").expect("env");

    // Typed detect: Vec<Capability>, а не произвольный JSON-объект.
    let capabilities = process.detect(env.clone()).await.expect("typed detect");
    assert!(
        capabilities
            .iter()
            .any(|cap| cap.name == "session.read" && cap.supported)
    );
    assert!(
        capabilities
            .iter()
            .any(|cap| cap.name == "session.watch" && cap.supported)
    );
    assert!(
        capabilities
            .iter()
            .any(|cap| cap.name == "session.send" && !cap.supported)
    );

    let listed = process.list_sessions(env).await.expect("list_sessions");
    let sessions = listed
        .get("sessions")
        .and_then(|v| v.as_array())
        .expect("sessions");
    assert_eq!(sessions.len(), 1);

    let history = process.get_history(session()).await.expect("get_history");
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

    let events = process
        .watch_events(session(), 10)
        .await
        .expect("watch_events");
    let ids: Vec<_> = events
        .iter()
        .filter_map(|event| event.get("id").and_then(|v| v.as_str()))
        .collect();
    assert_eq!(ids, vec!["m1", "m2", "m3", "m4"]);
    process.shutdown().await;
    let _ = std::fs::remove_dir_all(root);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn pi_core_denies_foreign_scope_and_unsupported_capabilities() {
    let root = fixture_root();
    let dir = unique_dir("pi-deny");
    std::fs::create_dir_all(&dir).expect("dir");
    let manifest = manifest_with_wrapper(&dir, &root);

    let mut read_only = adapter(
        &manifest,
        &["session.read", "history.read"],
        vec![grant_env("session.read"), grant("session.read")],
    )
    .await;
    let foreign = read_only
        .list_sessions(EnvironmentId::new("env-other").expect("env"))
        .await;
    assert!(matches!(foreign, Err(error) if error.code == ErrorCode::PermissionRequired));
    let send = read_only
        .send_message(session(), "x".to_string(), "r1".to_string())
        .await;
    assert!(matches!(send, Err(error) if error.code == ErrorCode::Unsupported));
    let resume = read_only
        .call(
            "resumeSession",
            serde_json::json!({ "sessionRef": session() }),
        )
        .await;
    assert!(matches!(resume, Err(error) if error.code == ErrorCode::Unsupported));

    // Нет capability session.watch — Core обязан отказать до вызова адаптера.
    let mut no_watch = adapter(
        &manifest,
        &["session.read", "history.read"],
        vec![grant("session.read")],
    )
    .await;
    let denied = no_watch.watch_events(session(), 10).await;
    assert!(matches!(denied, Err(error) if error.code == ErrorCode::Unsupported));

    // Нет grant session.read — PermissionRequired.
    let mut no_grant = adapter(&manifest, &["session.read", "history.read"], Vec::new()).await;
    let denied = no_grant.get_history(session()).await;
    assert!(matches!(denied, Err(error) if error.code == ErrorCode::PermissionRequired));

    read_only.shutdown().await;
    no_watch.shutdown().await;
    no_grant.shutdown().await;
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

#[tokio::test]
async fn pi_history_read_grant_is_not_implied_by_session_read() {
    let root = fixture_root();
    let dir = unique_dir("pi-history-grant");
    std::fs::create_dir_all(&dir).expect("dir");
    let manifest = manifest_with_wrapper(&dir, &root);
    let mut process = adapter(
        &manifest,
        &["session.read", "history.read", "session.watch"],
        vec![grant_env("session.read"), grant("session.read")],
    )
    .await;
    let history = process.get_history(session()).await;
    assert!(
        matches!(&history, Err(error) if error.code == ErrorCode::PermissionRequired),
        "session.read не должен подразумевать history.read: {history:?}"
    );
    process
        .list_sessions(EnvironmentId::new("env-pi").expect("env"))
        .await
        .expect("list остаётся доступным");
    process.shutdown().await;
    let _ = std::fs::remove_dir_all(root);
    let _ = std::fs::remove_dir_all(dir);
}
