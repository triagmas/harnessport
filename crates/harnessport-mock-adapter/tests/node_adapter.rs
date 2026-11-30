//! Контракт «Core ↔ адаптер на другом языке»: Node.js mock (B3).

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
    let adapter = ProcessAdapter::from_manifest_path(&manifest_path)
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
    // Манифест с литеральным аргументом и флагом: ни то, ни другое не должно
    // превращаться в файловый путь при загрузке.
    let directory = std::env::temp_dir().join(format!("manifest-args-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("tmp");
    let adapter_dir = repository_root().join("adapters/node-mock");
    let script = adapter_dir.join("index.mjs");
    let manifest = serde_json::json!({
        "id": "harnessport-node-mock-args",
        "kind": "engine-adapter",
        "version": "0.1.0",
        "sdk_api": "1",
        "engine": "node-mock",
        // argv как есть: путь к скрипту относительный, литерал "production" и
        // флаг --no-warnings не трогаем.
        "entry": ["node", "--no-warnings", script.display().to_string(), "production"],
        "permissions": ["session.read"],
    });
    let manifest_path = directory.join("manifest.json");
    std::fs::write(&manifest_path, manifest.to_string()).expect("манифест на диск");

    let mut adapter = ProcessAdapter::from_manifest_path(&manifest_path)
        .await
        .expect("адаптер стартует по манифесту");
    let arguments = adapter
        .call("argv", serde_json::json!({}))
        .await
        .expect("argv");
    let values: Vec<&str> = arguments
        .as_array()
        .expect("массив")
        .iter()
        .filter_map(|item| item.as_str())
        .collect();
    assert_eq!(
        values,
        vec!["production"],
        "литеральный аргумент не должен переписываться в путь: {values:?}"
    );
    adapter.shutdown().await;
    let _ = std::fs::remove_dir_all(&directory);
}
