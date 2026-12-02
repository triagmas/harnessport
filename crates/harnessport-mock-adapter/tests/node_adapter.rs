//! Контракт «Core ↔ адаптер на другом языке»: Node.js mock (B3).

use harnessport_core::plugin_process::{PluginProcess, ProcessAdapter};
use harnessport_core::ports::plugin::PluginPort;
use harnessport_protocol::errors::ErrorCode;
use harnessport_protocol::identity::EnvironmentId;
use harnessport_protocol::ipc::RequestScope;

fn fresh_ledger() -> std::sync::Arc<tokio::sync::Mutex<harnessport_core::events::RequestLedger>> {
    std::sync::Arc::new(tokio::sync::Mutex::new(
        harnessport_core::events::RequestLedger::new(),
    ))
}

fn repository_root() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
}

async fn node_process() -> PluginProcess {
    let script = repository_root().join("adapters/node-mock/index.mjs");
    assert!(script.exists(), "нет Node-адаптера: {}", script.display());
    PluginProcess::spawn(&["node".to_string(), script.display().to_string()])
        .await
        .expect("node-адаптер стартует")
}

fn scope() -> RequestScope {
    RequestScope {
        environment_id: EnvironmentId::new("env-node").expect("id"),
        installation_id: Some("node-mock-install".to_string()),
        session_ref: None,
        task_id: None,
        request_id: Some("req-node-1".to_string()),
    }
}

#[tokio::test]
async fn node_adapter_initializes_and_reports_sdk_api() {
    let mut process = node_process().await;
    let result = process
        .call_scoped("initialize", serde_json::json!({}), Some(scope()))
        .await
        .expect("initialize");
    assert_eq!(result.get("sdkApi").and_then(|v| v.as_str()), Some("1"));
    assert_eq!(
        result.get("pluginId").and_then(|v| v.as_str()),
        Some("harnessport-node-mock")
    );
    process.shutdown().await;
}

#[tokio::test]
async fn node_adapter_declares_read_only_capabilities() {
    let mut process = node_process().await;
    let result = process
        .call_scoped("detect", serde_json::json!({}), Some(scope()))
        .await
        .expect("detect");
    let capabilities = result.as_array().expect("capabilities — массив");
    let send = capabilities
        .iter()
        .find(|item| item.get("name").and_then(|v| v.as_str()) == Some("session.send"))
        .expect("session.send объявлен");
    assert_eq!(send.get("supported").and_then(|v| v.as_bool()), Some(false));
    process.shutdown().await;
}

#[tokio::test]
async fn node_adapter_rejects_send_as_unsupported() {
    let mut process = node_process().await;
    let error = process
        .call_scoped(
            "sendMessage",
            serde_json::json!({ "text": "привет", "requestId": "req-node-1" }),
            Some(scope()),
        )
        .await
        .expect_err("session.send=false");
    assert_eq!(error.code, ErrorCode::Unsupported);
    process.shutdown().await;
}

#[tokio::test]
async fn node_adapter_lists_and_reads_sessions() {
    let mut process = node_process().await;
    let listed = process
        .call_scoped("listSessions", serde_json::json!({}), Some(scope()))
        .await
        .expect("listSessions");
    let sessions = listed
        .get("sessions")
        .and_then(|value| value.as_array())
        .expect("sessions");
    assert_eq!(sessions.len(), 1);
    // Core передаёт область в scope; Node-адаптер читает именно её.
    assert_eq!(
        sessions[0]
            .pointer("/installation/environment_id")
            .and_then(|value| value.as_str()),
        Some("env-node"),
        "окружение пришло из scope, а не угадано"
    );
    let history = process
        .call_scoped("getHistory", serde_json::json!({}), Some(scope()))
        .await
        .expect("getHistory");
    assert_eq!(
        history.get("source").and_then(|v| v.as_str()),
        Some("node-mock")
    );
    process.shutdown().await;
}

#[tokio::test]
async fn node_adapter_manifest_passes_validation() {
    let manifest_text =
        std::fs::read_to_string(repository_root().join("adapters/node-mock/manifest.json"))
            .expect("манифест Node-адаптера");
    let manifest: harnessport_protocol::ipc::PluginManifest =
        serde_json::from_str(&manifest_text).expect("манифест парсится");
    manifest.validate().expect("манифест валиден");
    // Неизвестное разрешение ломает валидацию и здесь.
    let mut broken = manifest.clone();
    broken.permissions.push("root.everything".to_string());
    let error = broken.validate().expect_err("unknown permission");
    assert_eq!(error.code, ErrorCode::Unsupported);
}

#[tokio::test]
async fn node_adapter_starts_through_manifest_loading_path() {
    // Не собираем argv руками: Core читает manifest.json и разрешает
    // относительный entry от каталога манифеста. Если относительный путь
    // сломан, тест обязан упасть, даже когда абсолютный запуск работает.
    let manifest_path = repository_root().join("adapters/node-mock/manifest.json");
    let adapter = ProcessAdapter::from_manifest_path_memory_only(&manifest_path, fresh_ledger())
        .await
        .expect("адаптер стартует по манифесту");
    let mut adapter = adapter;
    let caps = adapter
        .detect(EnvironmentId::new("env-node").expect("id"))
        .await
        .expect("detect через манифест");
    assert!(
        caps.iter()
            .any(|cap| cap.name == "session.send" && !cap.supported)
    );
    adapter.shutdown().await;
}

#[tokio::test]
async fn manifest_arguments_are_not_rewritten_to_paths() {
    // Аргументы проверяются через штатный detect и тестовую фикстуру:
    // публичный allowlist ProcessAdapter::call не расширяется.
    let directory = std::env::temp_dir().join(format!("manifest-args-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("tmp");
    let fixture = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("argv-adapter.mjs");
    let manifest = serde_json::json!({
        "id": "harnessport-argv-fixture",
        "kind": "engine-adapter",
        "version": "0.1.0",
        "sdk_api": "1",
        "engine": "argv-fixture",
        "entry": ["node", "--no-warnings", fixture.display().to_string(), "production"],
        "permissions": ["session.read"],
    });
    let manifest_path = directory.join("manifest.json");
    std::fs::write(&manifest_path, manifest.to_string()).expect("манифест на диск");

    let mut adapter =
        ProcessAdapter::from_manifest_path_memory_only(&manifest_path, fresh_ledger())
            .await
            .expect("фикстура стартует по манифесту");
    let capabilities = adapter
        .detect(EnvironmentId::new("env-argv").expect("id"))
        .await
        .expect("detect");
    let reason = capabilities
        .first()
        .and_then(|capability| capability.reason.clone())
        .expect("reason с аргументами");
    assert_eq!(
        reason, "production",
        "литеральный аргумент не должен переписываться в путь: {reason:?}"
    );
    adapter.shutdown().await;
    let _ = std::fs::remove_dir_all(&directory);
}
