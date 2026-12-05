//! R3: Core ↔ независимый DSH adapter через manifest v1 IPC.

use harnessport_core::plugin_process::{PluginProcess, ProcessAdapter};
use harnessport_core::ports::plugin::PluginPort;
use harnessport_protocol::errors::ErrorCode;
use harnessport_protocol::identity::EnvironmentId;
use harnessport_protocol::ipc::RequestScope;

fn repository_root() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
}

async fn dsh_process() -> PluginProcess {
    let script = repository_root().join("adapters/dsh/index.mjs");
    assert!(script.exists(), "нет DSH-адаптера: {}", script.display());
    PluginProcess::spawn(&["node".to_string(), script.display().to_string()])
        .await
        .expect("dsh-адаптер стартует")
}

fn scope(environment: &str) -> RequestScope {
    RequestScope {
        environment_id: EnvironmentId::new(environment).expect("id"),
        installation_id: Some("dsh-install".to_string()),
        session_ref: None,
        task_id: None,
        request_id: Some("req-dsh-1".to_string()),
    }
}

#[tokio::test]
async fn dsh_adapter_initializes_and_reports_transports() {
    let mut process = dsh_process().await;
    let result = process
        .call_scoped("initialize", serde_json::json!({}), Some(scope("env-dsh")))
        .await
        .expect("initialize");
    assert_eq!(
        result.get("pluginId").and_then(|v| v.as_str()),
        Some("harnessport-dsh")
    );
    assert_eq!(result.get("sdkApi").and_then(|v| v.as_str()), Some("1"));
    // Наличие dsh в PATH зависит от машины: тип поля обязан быть boolean.
    assert!(
        result
            .pointer("/transports/sdk")
            .and_then(|v| v.as_bool())
            .is_some(),
        "transports.sdk должен быть boolean"
    );
    process.shutdown().await;
}

#[tokio::test]
async fn dsh_adapter_declares_honest_session_read_without_web() {
    let mut process = dsh_process().await;
    let result = process
        .call_scoped("detect", serde_json::json!({}), Some(scope("env-dsh")))
        .await
        .expect("detect");
    let capabilities = result.as_array().expect("capabilities");
    let read = capabilities
        .iter()
        .find(|item| item.get("name").and_then(|v| v.as_str()) == Some("session.read"))
        .expect("session.read");
    assert_eq!(read.get("supported").and_then(|v| v.as_bool()), Some(false));
    assert!(
        read.get("reason")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .contains("session/list")
    );
    process.shutdown().await;
}

#[tokio::test]
async fn dsh_adapter_rejects_foreign_environment_scope() {
    let mut process = dsh_process().await;
    let error = process
        .call_scoped(
            "sendMessage",
            serde_json::json!({
                "text": "hi",
                "requestId": "req-dsh-2",
                "sessionRef": {
                    "installation": {
                        "environment_id": "env-other",
                        "engine_id": "dsh",
                        "installation_id": "dsh-install"
                    },
                    "native_session_id": "native-1"
                }
            }),
            Some(scope("env-dsh")),
        )
        .await
        .expect_err("чужой scope");
    assert_eq!(error.code, ErrorCode::PermissionRequired);
    process.shutdown().await;
}

#[tokio::test]
async fn manifest_loader_starts_dsh_adapter_through_core_policy() {
    let path = repository_root().join("adapters/dsh/manifest.json");
    let ledger = std::sync::Arc::new(tokio::sync::Mutex::new(
        harnessport_core::events::RequestLedger::new(),
    ));
    let mut adapter = ProcessAdapter::from_manifest_path_memory_only(&path, ledger)
        .await
        .expect("манифест DSH грузится через production path");
    assert_eq!(adapter.manifest().engine.as_deref(), Some("dsh"));
    let capabilities = adapter
        .call("detect", serde_json::json!({}))
        .await
        .expect("detect");
    assert!(capabilities.as_array().is_some(), "capabilities — массив");
    adapter.shutdown().await;
}

#[tokio::test]
async fn dsh_adapter_watch_returns_bounded_normalized_events() {
    let mut process = dsh_process().await;
    let result = process
        .call_scoped(
            "watchSession",
            serde_json::json!({
                "sessionRef": {
                    "installation": {
                        "environment_id": "env-dsh",
                        "engine_id": "dsh",
                        "installation_id": "dsh-install"
                    },
                    "native_session_id": "native-1"
                },
                "maxEvents": 10,
                "timeoutMs": 500
            }),
            Some(scope("env-dsh")),
        )
        .await
        .expect("watchSession");
    assert!(result.get("events").and_then(|v| v.as_array()).is_some());
    assert_eq!(
        result.get("transport").and_then(|v| v.as_str()),
        Some("sdk")
    );
    assert_eq!(
        result
            .pointer("/bounded/max_events")
            .and_then(|v| v.as_u64()),
        Some(10)
    );
    process.shutdown().await;
}
