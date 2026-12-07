//! R5: Core ↔ Codex/OpenCode adapters через production ProcessAdapter.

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

fn repo() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
}
fn unique(tag: &str) -> std::path::PathBuf {
    let stamp = SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!("harnessport-{tag}-{}-{stamp}", std::process::id()))
}
fn codex_root() -> std::path::PathBuf {
    let root = unique("codex-sessions");
    let dir = root.join("2026/01/01");
    std::fs::create_dir_all(&dir).unwrap();
    let records = [
        r#"{"type":"session_meta","ordinal":0,"timestamp":"2026-01-01T00:00:00.000Z","payload":{"id":"codex-1","cwd":"/work","cli_version":"0.172.0","model_provider":"openai"}}"#,
        r#"{"type":"response_item","ordinal":1,"timestamp":"2026-01-01T00:00:01.000Z","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"hello"}]}}"#,
        r#"{"type":"response_item","ordinal":2,"timestamp":"2026-01-01T00:00:02.000Z","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"hi"}]}}"#,
    ];
    std::fs::write(
        dir.join("rollout-2026-01-01T00-00-00-codex-1.jsonl"),
        records.join("\n") + "\n",
    )
    .unwrap();
    root
}
fn wrapper(
    dir: &std::path::Path,
    engine: &str,
    env: &str,
    root_env: &str,
    root: &std::path::Path,
) -> std::path::PathBuf {
    let index = repo().join(format!("adapters/{engine}/index.mjs"));
    let w = dir.join("wrapper.mjs");
    std::fs::write(&w, format!(
        "process.env.{root_env} = {};\nprocess.env.HARNESSPORT_{}_ENVIRONMENT = 'env-{}';\nprocess.env.HARNESSPORT_{}_INSTALLATION = '{}-install';\nawait import({});\n",
        serde_json::to_string(&root.display().to_string()).unwrap(), engine.to_uppercase(), env, engine.to_uppercase(), engine,
        serde_json::to_string(&format!("file:///{}", index.display().to_string().replace('\\', "/"))).unwrap()
    )).unwrap();
    let m = dir.join("manifest.json");
    std::fs::write(&m, format!(r#"{{"id":"harnessport-{engine}-fixture","kind":"engine-adapter","version":"0.1.0","sdk_api":"1","engine":"{engine}","entry":["node","wrapper.mjs"],"permissions":["session.read","session.watch"]}}"#)).unwrap();
    m
}
fn session() -> SessionRef {
    SessionRef {
        installation: EngineInstallationRef {
            environment_id: EnvironmentId::new("env-codex").unwrap(),
            engine_id: "codex".to_string(),
            installation_id: "codex-install".to_string(),
        },
        native_session_id: "codex-1".to_string(),
        project_id: None,
    }
}
fn grant_env(permission: &str, env: &str) -> Grant {
    Grant {
        id: format!("g-env-{permission}"),
        permission: permission.to_string(),
        scope: GrantScope {
            environment_id: EnvironmentId::new(env).unwrap(),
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
            environment_id: EnvironmentId::new("env-codex").unwrap(),
            installation_id: Some("codex-install".to_string()),
            engine_id: Some("codex".to_string()),
            session_ref: Some(session()),
            task_id: None,
        },
        expires_at: SystemTime::now() + Duration::from_secs(300),
    }
}
fn caps(names: &[&str]) -> CapabilitySet {
    CapabilitySet::from(
        names
            .iter()
            .map(|n| Capability::supported(*n))
            .collect::<Vec<_>>(),
    )
}

#[tokio::test]
async fn codex_typed_contract_detect_list_history_watch() {
    let root = codex_root();
    let dir = unique("codex-typed");
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = wrapper(&dir, "codex", "codex", "HARNESSPORT_CODEX_SESSIONS", &root);
    let ledger = Arc::new(Mutex::new(RequestLedger::new()));
    let mut adapter = ProcessAdapter::from_manifest_path_memory_only(&manifest, ledger)
        .await
        .unwrap()
        .with_policy(
            caps(&["session.read", "session.watch"]),
            GrantStore::from(vec![
                grant_env("session.read", "env-codex"),
                grant("session.read"),
                grant("session.watch"),
            ]),
        );
    let env = EnvironmentId::new("env-codex").unwrap();
    let detected = adapter.detect(env.clone()).await.unwrap();
    assert!(
        detected
            .iter()
            .any(|c| c.name == "session.read" && c.supported)
    );
    let listed = adapter.list_sessions(env).await.unwrap();
    assert_eq!(
        listed
            .get("sessions")
            .and_then(|v| v.as_array())
            .unwrap()
            .len(),
        1
    );
    let history = adapter.get_history(session()).await.unwrap();
    assert_eq!(
        history
            .get("messages")
            .and_then(|v| v.as_array())
            .unwrap()
            .len(),
        2
    );
    let events = adapter.watch_events(session(), 10).await.unwrap();
    assert_eq!(events.len(), 2);
    adapter.shutdown().await;
    let _ = std::fs::remove_dir_all(root);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn codex_denies_foreign_scope_and_unsupported() {
    let root = codex_root();
    let dir = unique("codex-deny");
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = wrapper(&dir, "codex", "codex", "HARNESSPORT_CODEX_SESSIONS", &root);
    let ledger = Arc::new(Mutex::new(RequestLedger::new()));
    let mut adapter = ProcessAdapter::from_manifest_path_memory_only(&manifest, ledger)
        .await
        .unwrap()
        .with_policy(
            caps(&["session.read", "session.watch"]),
            GrantStore::from(vec![grant_env("session.read", "env-codex")]),
        );
    let foreign = adapter
        .list_sessions(EnvironmentId::new("env-other").unwrap())
        .await;
    assert!(matches!(foreign, Err(e) if e.code == ErrorCode::PermissionRequired));
    let send = adapter
        .send_message(session(), "x".into(), "r".into())
        .await;
    assert!(matches!(send, Err(e) if e.code == ErrorCode::Unsupported));
    adapter.shutdown().await;
    let _ = std::fs::remove_dir_all(root);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn opencode_manifest_typed_unavailable() {
    let dir = unique("opencode-typed");
    std::fs::create_dir_all(&dir).unwrap();
    let absent = dir.join("absent-data");
    let manifest = wrapper(
        &dir,
        "opencode",
        "opencode",
        "HARNESSPORT_OPENCODE_DATA",
        &absent,
    );
    let ledger = Arc::new(Mutex::new(RequestLedger::new()));
    let mut adapter = ProcessAdapter::from_manifest_path_memory_only(&manifest, ledger)
        .await
        .unwrap()
        .with_policy(
            caps(&["session.read", "session.watch"]),
            GrantStore::from(vec![grant_env("session.read", "env-opencode")]),
        );
    let detected = adapter
        .detect(EnvironmentId::new("env-opencode").unwrap())
        .await
        .unwrap();
    assert!(detected.iter().all(|c| !c.supported));
    let listed = adapter
        .list_sessions(EnvironmentId::new("env-opencode").unwrap())
        .await;
    assert!(matches!(listed, Err(e) if e.code == ErrorCode::NotInstalled));
    adapter.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}
