//! Контракт IPC: недоверенный ввод, версия, завершение процесса (R1.4).
//!
//! Core запускает мок-адаптер отдельным процессом и проверяет, что битый JSON,
//! превышение лимита кадра, неизвестная версия и смерть child возвращают
//! типизированные ошибки, а не панику.

use harnessport_core::plugin_process::PluginProcess;
use harnessport_core::plugin_process::ProcessAdapter;
use harnessport_core::ports::plugin::PluginPort;
use harnessport_protocol::errors::ErrorCode;
use harnessport_protocol::identity::EnvironmentId;
use harnessport_protocol::ipc::{MAX_FRAME_BYTES, PluginKind, PluginManifest};
use std::path::PathBuf;

fn mock_manifest() -> PluginManifest {
    PluginManifest {
        id: "harnessport-mock-adapter".to_string(),
        kind: PluginKind::EngineAdapter,
        version: "0.1.0".to_string(),
        sdk_api: "1".to_string(),
        engine: Some("mock".to_string()),
        entry: vec![env!("CARGO_BIN_EXE_harnessport-mock-adapter").to_string()],
        permissions: vec!["session.read".to_string()],
    }
}

fn environment(id: &str) -> EnvironmentId {
    EnvironmentId::new(id).expect("id окружения")
}

#[tokio::test]
async fn mock_adapter_initializes_and_reports_capabilities() {
    let mut adapter = ProcessAdapter::start(mock_manifest())
        .await
        .expect("адаптер стартует");
    let capabilities = adapter
        .detect(environment("env-mock"))
        .await
        .expect("detect работает");
    let watch = capabilities
        .iter()
        .find(|item| item.name == "session.watch")
        .expect("session.watch объявлен");
    assert!(watch.supported);
    let send = capabilities
        .iter()
        .find(|item| item.name == "session.send")
        .expect("session.send объявлен");
    assert!(!send.supported, "мок-адаптер только на чтение");
    adapter.shutdown().await;
}

#[tokio::test]
async fn mock_adapter_lists_sessions_and_history() {
    let mut adapter = ProcessAdapter::start(mock_manifest()).await.expect("старт");
    let sessions = adapter
        .list_sessions(environment("env-mock"))
        .await
        .expect("listSessions");
    let sessions = sessions
        .get("sessions")
        .and_then(|value| value.as_array())
        .expect("массив сессий");
    assert_eq!(sessions.len(), 1);
    assert_eq!(
        sessions[0].get("nativeSessionId").and_then(|v| v.as_str()),
        Some("mock-session-1")
    );

    let session = harnessport_protocol::identity::SessionRef {
        installation: harnessport_protocol::identity::EngineInstallationRef {
            environment_id: environment("env-mock"),
            engine_id: "mock".to_string(),
            installation_id: "mock-install".to_string(),
        },
        native_session_id: "mock-session-1".to_string(),
        project_id: None,
    };
    let history = adapter.get_history(session).await.expect("getHistory");
    assert_eq!(
        history.get("source").and_then(|v| v.as_str()),
        Some("mock"),
        "история помечена как mock"
    );
    adapter.shutdown().await;
}

#[tokio::test]
async fn malformed_json_from_adapter_is_typed_error() {
    // Пишем в адаптер заведомо битую строку и читаем его ответ: адаптер обязан
    // вернуть ошибку ENGINE_ERROR, а Core — не упасть.
    let mut process = PluginProcess::spawn_path(&PathBuf::from(env!(
        "CARGO_BIN_EXE_harnessport-mock-adapter"
    )))
    .await
    .expect("процесс стартует");
    process.write_raw("{not json}\n").await.expect("запись");
    let response = process.read_raw_line().await.expect("ответ на мусор");
    let json: serde_json::Value = serde_json::from_str(response.trim_end()).expect("ответ JSON");
    assert_eq!(
        json.get("error")
            .and_then(|value| value.get("code"))
            .and_then(|value| value.as_str()),
        Some("ENGINE_ERROR")
    );
    // Адаптер продолжает работать после мусора.
    let capabilities = process
        .call("detect", serde_json::json!({}))
        .await
        .expect("адаптер жив после мусора");
    assert!(
        capabilities
            .as_array()
            .is_some_and(|items| !items.is_empty())
    );
    process.shutdown().await;
}

#[tokio::test]
async fn child_exit_returns_disconnected() {
    let mut process = PluginProcess::spawn_path(&PathBuf::from(env!(
        "CARGO_BIN_EXE_harnessport-mock-adapter"
    )))
    .await
    .expect("процесс стартует");
    let stopped = process
        .call("shutdown", serde_json::json!({}))
        .await
        .expect("shutdown отвечает");
    assert_eq!(stopped.get("stopped").and_then(|v| v.as_bool()), Some(true));
    // Процесс завершился: следующий вызов даёт типизированную DISCONNECTED.
    let error = process
        .call("detect", serde_json::json!({}))
        .await
        .expect_err("процесс уже завершён");
    assert_eq!(error.code, ErrorCode::Disconnected);
}

#[tokio::test]
async fn incompatible_sdk_version_is_rejected() {
    let mut manifest = mock_manifest();
    manifest.sdk_api = "2".to_string();
    let error = ProcessAdapter::start(manifest)
        .await
        .expect_err("версия 2 несовместима");
    assert_eq!(error.code, ErrorCode::IncompatibleVersion);
}

#[tokio::test]
async fn oversized_request_is_rejected_before_write() {
    let mut process = PluginProcess::spawn_path(&PathBuf::from(env!(
        "CARGO_BIN_EXE_harnessport-mock-adapter"
    )))
    .await
    .expect("процесс стартует");
    let huge = "x".repeat(MAX_FRAME_BYTES + 8);
    let error = process
        .call("detect", serde_json::json!({ "payload": huge }))
        .await
        .expect_err("кадр сверх лимита");
    assert_eq!(error.code, ErrorCode::EngineError);
    assert!(error.message.contains("лимита"), "{}", error.message);
    process.shutdown().await;
}

#[tokio::test]
async fn adapter_survives_unknown_method() {
    let mut adapter = ProcessAdapter::start(mock_manifest()).await.expect("старт");
    let error = adapter
        .call("noSuchMethod", serde_json::json!({}))
        .await
        .expect_err("неизвестный метод");
    assert_eq!(error.code, ErrorCode::Unsupported);
    // После ошибки адаптер продолжает отвечать.
    let capabilities = adapter
        .detect(environment("env-mock"))
        .await
        .expect("адаптер жив после ошибки");
    assert!(!capabilities.is_empty());
    adapter.shutdown().await;
}

// --- A1: недоверенный входящий кадр ---

async fn spawn_process(entry: &[&str]) -> PluginProcess {
    let argv: Vec<String> = entry.iter().map(|item| item.to_string()).collect();
    PluginProcess::spawn(&argv).await.expect("child стартует")
}

#[tokio::test]
async fn oversized_frame_without_newline_is_rejected_and_child_killed() {
    // Child льёт байты без перевода строки и не завершается сам. Старая
    // реализация копила их в память до собственного таймаута; новая обязана
    // упереться в лимит 1 МиБ, не накопив его, и убить child.
    let process = spawn_process(&["sh", "-c", "while :; do printf 'xxxxxxxxxxxxxxxx'; done"]).await;
    let mut process = process.with_timeout(std::time::Duration::from_secs(5));
    let error = process
        .call("initialize", serde_json::json!({}))
        .await
        .expect_err("поток без перевода строки");
    assert_eq!(error.code, ErrorCode::EngineError);
    assert!(error.message.contains("лимита"), "{}", error.message);
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!process.is_running(), "child должен быть остановлен");
}

#[tokio::test]
async fn late_response_hits_deadline_and_kills_only_own_child() {
    let process = spawn_process(&["sh", "-c", "sleep 5; echo '{\"id\":1}'"]).await;
    let mut process = process.with_timeout(std::time::Duration::from_millis(300));
    let error = process
        .call("initialize", serde_json::json!({}))
        .await
        .expect_err("ответа нет вовремя");
    assert_eq!(error.code, ErrorCode::EngineError);
    assert!(error.message.contains("не ответил"), "{}", error.message);
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!process.is_running(), "child остановлен по deadline");
}

#[tokio::test]
async fn child_that_exits_without_answer_is_disconnected() {
    let mut process = spawn_process(&["sh", "-c", "exit 0"]).await;
    let error = process
        .call("initialize", serde_json::json!({}))
        .await
        .expect_err("ответа не будет");
    assert_eq!(error.code, ErrorCode::Disconnected);
}
