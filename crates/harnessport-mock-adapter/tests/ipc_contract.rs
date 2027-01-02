//! Контракт IPC: недоверенный ввод, версия, завершение процесса (R1.4).
//!
//! Core запускает мок-адаптер отдельным процессом и проверяет, что битый JSON,
//! превышение лимита кадра, неизвестная версия и смерть child возвращают
//! типизированные ошибки, а не панику.

use harnessport_core::plugin_process::PluginProcess;
use harnessport_core::plugin_process::ProcessAdapter;
use harnessport_core::ports::plugin::PluginPort;
use harnessport_protocol::capability::Capability;
use harnessport_protocol::errors::ErrorCode;
use harnessport_protocol::identity::EnvironmentId;
use harnessport_protocol::ipc::{MAX_FRAME_BYTES, PluginKind, PluginManifest};
use std::path::PathBuf;

fn fresh_ledger() -> std::sync::Arc<tokio::sync::Mutex<harnessport_core::events::RequestLedger>> {
    std::sync::Arc::new(tokio::sync::Mutex::new(
        harnessport_core::events::RequestLedger::new(),
    ))
}

fn mock_manifest() -> PluginManifest {
    PluginManifest {
        id: "harnessport-mock-adapter".to_string(),
        kind: PluginKind::EngineAdapter,
        version: "0.1.0".to_string(),
        sdk_api: "1".to_string(),
        engine: Some("mock".to_string()),
        entry: vec![env!("CARGO_BIN_EXE_harnessport-mock-adapter").to_string()],
        permissions: vec!["session.read".to_string(), "history.read".to_string()],
    }
}

fn environment(id: &str) -> EnvironmentId {
    EnvironmentId::new(id).expect("id окружения")
}

#[tokio::test]
async fn mock_adapter_initializes_and_reports_capabilities() {
    let mut adapter = ProcessAdapter::start_memory_only(mock_manifest(), fresh_ledger())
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
    use harnessport_core::grants::{Grant, GrantScope, GrantStore};
    use std::time::{Duration, SystemTime};
    let session_for_read = harnessport_protocol::identity::SessionRef {
        installation: harnessport_protocol::identity::EngineInstallationRef {
            environment_id: environment("env-mock"),
            engine_id: "mock".to_string(),
            installation_id: "mock-install".to_string(),
        },
        native_session_id: "mock-session-1".to_string(),
        project_id: None,
    };
    let grants = GrantStore::from([
        Grant {
            id: "grant-read-env".to_string(),
            permission: "session.read".to_string(),
            scope: GrantScope {
                environment_id: environment("env-mock"),
                installation_id: None,
                engine_id: None,
                session_ref: None,
                task_id: None,
            },
            expires_at: SystemTime::now() + Duration::from_secs(300),
        },
        Grant {
            id: "grant-read-session".to_string(),
            permission: "session.read".to_string(),
            scope: GrantScope {
                environment_id: environment("env-mock"),
                installation_id: Some("mock-install".to_string()),
                engine_id: Some("mock".to_string()),
                session_ref: Some(session_for_read.clone()),
                task_id: None,
            },
            expires_at: SystemTime::now() + Duration::from_secs(300),
        },
        Grant {
            id: "grant-history-session".to_string(),
            permission: "history.read".to_string(),
            scope: GrantScope {
                environment_id: environment("env-mock"),
                installation_id: Some("mock-install".to_string()),
                engine_id: Some("mock".to_string()),
                session_ref: Some(session_for_read.clone()),
                task_id: None,
            },
            expires_at: SystemTime::now() + Duration::from_secs(300),
        },
    ]);
    let mut adapter = ProcessAdapter::start_memory_only(mock_manifest(), fresh_ledger())
        .await
        .expect("старт")
        .with_policy(
            harnessport_protocol::capability::CapabilitySet::from([
                Capability::supported("session.read"),
                Capability::supported("history.read"),
            ]),
            grants,
        );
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

    let history = adapter
        .get_history(session_for_read)
        .await
        .expect("getHistory");
    assert_eq!(
        history.get("source").and_then(|v| v.as_str()),
        Some("mock"),
        "история помечена как mock"
    );
    adapter.shutdown().await;
}

#[tokio::test]
async fn mock_history_read_requires_exact_grant_not_session_read() {
    use harnessport_core::grants::{Grant, GrantScope, GrantStore};
    use std::time::{Duration, SystemTime};
    let session_for_read = session_for("mock");
    let grants = GrantStore::from([
        Grant {
            id: "grant-read-env".to_string(),
            permission: "session.read".to_string(),
            scope: GrantScope {
                environment_id: environment("env-mock"),
                installation_id: None,
                engine_id: None,
                session_ref: None,
                task_id: None,
            },
            expires_at: SystemTime::now() + Duration::from_secs(300),
        },
        Grant {
            id: "grant-read-session".to_string(),
            permission: "session.read".to_string(),
            scope: GrantScope {
                environment_id: environment("env-mock"),
                installation_id: Some("mock-install".to_string()),
                engine_id: Some("mock".to_string()),
                session_ref: Some(session_for_read.clone()),
                task_id: None,
            },
            expires_at: SystemTime::now() + Duration::from_secs(300),
        },
    ]);
    let mut adapter = ProcessAdapter::start_memory_only(mock_manifest(), fresh_ledger())
        .await
        .expect("старт")
        .with_policy(
            harnessport_protocol::capability::CapabilitySet::from([
                Capability::supported("session.read"),
                Capability::supported("history.read"),
            ]),
            grants,
        );
    let history = adapter.get_history(session_for_read).await;
    assert!(
        matches!(&history, Err(error) if error.code == ErrorCode::PermissionRequired),
        "session.read не должен подразумевать history.read: {history:?}"
    );
    let sessions = adapter
        .list_sessions(environment("env-mock"))
        .await
        .expect("list остаётся доступным");
    assert_eq!(
        sessions
            .get("sessions")
            .and_then(|value| value.as_array())
            .map(Vec::len),
        Some(1)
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
    let error = ProcessAdapter::start_memory_only(manifest, fresh_ledger())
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
async fn adapter_survives_rejected_call() {
    let mut adapter = ProcessAdapter::start_memory_only(mock_manifest(), fresh_ledger())
        .await
        .expect("старт");
    // Публичный call не пускает произвольные методы, включая мутирующие.
    let error = adapter
        .call("noSuchMethod", serde_json::json!({}))
        .await
        .expect_err("неизвестный метод недоступен");
    assert_eq!(error.code, ErrorCode::Unsupported);
    // После отказа адаптер продолжает отвечать.
    let capabilities = adapter
        .detect(environment("env-mock"))
        .await
        .expect("адаптер жив после отказа");
    assert!(!capabilities.is_empty());
    adapter.shutdown().await;
}

#[tokio::test]
async fn raw_call_cannot_bypass_send_checks() {
    // Регрессия: раньше adapter.call("sendMessage", ...) уходил в child в обход
    // capability/grant/dedupe. Теперь публичный call — только read-only.
    let adapter = ProcessAdapter::start_memory_only(mock_manifest(), fresh_ledger())
        .await
        .expect("старт");
    let session = session_for("mock");
    let mut adapter = adapter.with_policy(
        harnessport_protocol::capability::CapabilitySet::from([Capability::supported(
            "session.send",
        )]),
        grants_for(&session),
    );

    let error = adapter
        .call(
            "sendMessage",
            serde_json::json!({
                "sessionRef": session,
                "text": "в обход прав",
                "requestId": "bypass-1",
            }),
        )
        .await
        .expect_err("мутирующий метод недоступен через публичный call");
    assert_eq!(error.code, ErrorCode::Unsupported);

    let count = adapter
        .call("sendCount", serde_json::json!({}))
        .await
        .expect("счётчик");
    assert_eq!(
        count.as_u64(),
        Some(0),
        "child не получил запрос в обход проверок"
    );

    // Штатный путь с тем же разрешением работает и доходит до child один раз.
    adapter
        .send_message(
            session_for("mock"),
            "штатно".to_string(),
            "req-ok".to_string(),
        )
        .await
        .expect("типизированный путь разрешён");
    let count = adapter
        .call("sendCount", serde_json::json!({}))
        .await
        .expect("счётчик");
    assert_eq!(count.as_u64(), Some(1));
    adapter.shutdown().await;
}

// --- A1: недоверенный входящий кадр ---

async fn spawn_process(entry: &[&str]) -> PluginProcess {
    let argv: Vec<String> = entry.iter().map(|item| item.to_string()).collect();
    PluginProcess::spawn(&argv).await.expect("child стартует")
}

#[cfg(unix)]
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

#[cfg(unix)]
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

#[cfg(unix)]
#[tokio::test]
async fn child_that_exits_without_answer_is_disconnected() {
    let mut process = spawn_process(&["sh", "-c", "exit 0"]).await;
    let error = process
        .call("initialize", serde_json::json!({}))
        .await
        .expect_err("ответа не будет");
    assert_eq!(error.code, ErrorCode::Disconnected);
}

// --- A2: default-deny при отправке ---

fn mock_manifest_for_send() -> PluginManifest {
    mock_manifest()
}

fn session_for(engine: &str) -> harnessport_protocol::identity::SessionRef {
    use harnessport_protocol::identity::{EngineInstallationRef, EnvironmentId, SessionRef};
    SessionRef {
        installation: EngineInstallationRef {
            environment_id: EnvironmentId::new("env-mock").expect("id"),
            engine_id: engine.to_string(),
            installation_id: "mock-install".to_string(),
        },
        native_session_id: "mock-session-1".to_string(),
        project_id: None,
    }
}

fn grants_for(
    session: &harnessport_protocol::identity::SessionRef,
) -> harnessport_core::grants::GrantStore {
    use harnessport_core::grants::{Grant, GrantScope, GrantStore};
    use std::time::{Duration, SystemTime};
    GrantStore::from([Grant {
        id: "grant-send".to_string(),
        permission: "session.send".to_string(),
        scope: GrantScope {
            environment_id: session.installation.environment_id.clone(),
            installation_id: Some(session.installation.installation_id.clone()),
            engine_id: Some(session.installation.engine_id.clone()),
            session_ref: Some(session.clone()),
            task_id: None,
        },
        expires_at: SystemTime::now() + Duration::from_secs(300),
    }])
}

#[tokio::test]
async fn send_is_unsupported_when_capability_is_false() {
    // Мок объявляет session.send=false — отправка обязана быть UNSUPPORTED,
    // даже если grant выдан.
    use harnessport_core::grants::GrantStore;
    let adapter = ProcessAdapter::start_memory_only(mock_manifest_for_send(), fresh_ledger())
        .await
        .expect("старт");
    let session = session_for("mock");
    let mut adapter = adapter.with_policy(
        harnessport_protocol::capability::CapabilitySet::from([Capability::unsupported(
            "session.send",
            "mock adapter is read-only",
        )]),
        grants_for(&session),
    );
    let error = adapter
        .send_message(session, "привет".to_string(), "req-1".to_string())
        .await
        .expect_err("session.send=false");
    assert_eq!(error.code, ErrorCode::Unsupported);
    let _ = GrantStore::new();
    adapter.shutdown().await;
}

#[tokio::test]
async fn send_without_grant_is_permission_required() {
    let adapter = ProcessAdapter::start_memory_only(mock_manifest_for_send(), fresh_ledger())
        .await
        .expect("старт");
    let session = session_for("mock");
    let mut adapter = adapter.with_policy(
        harnessport_protocol::capability::CapabilitySet::from([Capability::supported(
            "session.send",
        )]),
        harnessport_core::grants::GrantStore::new(),
    );
    let error = adapter
        .send_message(session, "привет".to_string(), "req-1".to_string())
        .await
        .expect_err("нет grant");
    assert_eq!(error.code, ErrorCode::PermissionRequired);
    adapter.shutdown().await;
}

#[tokio::test]
async fn duplicate_request_id_is_not_resent() {
    let adapter = ProcessAdapter::start_memory_only(mock_manifest_for_send(), fresh_ledger())
        .await
        .expect("старт");
    let session = session_for("mock");
    let mut adapter = adapter.with_policy(
        harnessport_protocol::capability::CapabilitySet::from([Capability::supported(
            "session.send",
        )]),
        grants_for(&session),
    );
    let first = adapter
        .send_message(session.clone(), "раз".to_string(), "req-42".to_string())
        .await
        .expect("первая отправка");
    assert_eq!(first.get("accepted").and_then(|v| v.as_bool()), Some(true));

    let second = adapter
        .send_message(session, "два".to_string(), "req-42".to_string())
        .await
        .expect("повтор идемпотентен");
    assert_eq!(
        second.get("deduplicated").and_then(|v| v.as_bool()),
        Some(true),
        "повтор не должен уходить в адаптер"
    );
    let count = adapter
        .call("sendCount", serde_json::json!({}))
        .await
        .expect("счётчик");
    assert_eq!(
        count.as_u64(),
        Some(1),
        "адаптер получил ровно одну отправку"
    );
    adapter.shutdown().await;
}

#[tokio::test]
async fn session_of_another_engine_is_rejected() {
    let adapter = ProcessAdapter::start_memory_only(mock_manifest_for_send(), fresh_ledger())
        .await
        .expect("старт");
    let session = session_for("pi");
    let mut adapter = adapter.with_policy(
        harnessport_protocol::capability::CapabilitySet::from([Capability::supported(
            "session.send",
        )]),
        grants_for(&session),
    );
    let error = adapter
        .send_message(session, "привет".to_string(), "req-1".to_string())
        .await
        .expect_err("чужой движок");
    assert_eq!(error.code, ErrorCode::EngineError);
    adapter.shutdown().await;
}

// --- A4: изоляция env у child ---

#[tokio::test]
async fn child_does_not_inherit_core_credentials() {
    // Кладём «секрет» в окружение родителя и проверяем, что child его не видит.
    unsafe { std::env::set_var("HARNESSPORT_TEST_SECRET", "не-должен-утечь") };
    unsafe { std::env::set_var("DSH_TOKEN", "тоже-не-должен") };
    let mut adapter = ProcessAdapter::start_memory_only(mock_manifest(), fresh_ledger())
        .await
        .expect("старт");
    let env = adapter
        .call("env", serde_json::json!({}))
        .await
        .expect("env child");
    let names: Vec<&str> = env
        .as_array()
        .expect("массив имён")
        .iter()
        .filter_map(|value| value.as_str())
        .collect();
    assert!(
        !names.contains(&"HARNESSPORT_TEST_SECRET"),
        "секрет HarnessPort утёк"
    );
    assert!(!names.contains(&"DSH_TOKEN"), "токен DSH утёк");
    assert!(names.contains(&"PATH"), "PATH нужен child");
    unsafe { std::env::remove_var("HARNESSPORT_TEST_SECRET") };
    unsafe { std::env::remove_var("DSH_TOKEN") };
    adapter.shutdown().await;
}

#[tokio::test]
async fn send_with_default_policy_is_denied() {
    // Поведенческий default-deny: без объявленной capability и grant адаптер не
    // должен получать ни одной отправки. На прежнем коде тест падал (запрос
    // уходил в мок). Пустая capability-политика честно даёт UNSUPPORTED;
    // PERMISSION_REQUIRED отдельно проверяет send_without_grant_is_permission_required.
    let mut adapter = ProcessAdapter::start_memory_only(mock_manifest_for_send(), fresh_ledger())
        .await
        .expect("старт");
    let error = adapter
        .send_message(
            session_for("mock"),
            "привет".to_string(),
            "req-default".to_string(),
        )
        .await
        .expect_err("по умолчанию запрещено");
    assert_eq!(error.code, ErrorCode::Unsupported);
    let count = adapter
        .call("sendCount", serde_json::json!({}))
        .await
        .expect("счётчик");
    assert_eq!(count.as_u64(), Some(0), "мок не получил ни одной отправки");
    adapter.shutdown().await;
}
#[tokio::test]
async fn second_frame_in_one_write_is_not_lost() {
    let mut process = PluginProcess::spawn_path(&PathBuf::from(env!(
        "CARGO_BIN_EXE_harnessport-mock-adapter"
    )))
    .await
    .expect("мок стартует");
    // burst отдаёт два кадра одним write; первый — ответ на burst,
    // второй — уже готовый ответ на следующий вызов.
    let first = process
        .call("burst", serde_json::json!({}))
        .await
        .expect("первый кадр");
    assert_eq!(first.get("burst").and_then(|v| v.as_str()), Some("first"));
    let second = process
        .call("sendCount", serde_json::json!({}))
        .await
        .expect("второй кадр из того же write");
    assert_eq!(
        second.get("burst").and_then(|v| v.as_str()),
        Some("second"),
        "второй кадр прочитан, а не потерян"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn deduplication_survives_adapter_restart() {
    // ADR-0003: разрыв транспорта не разрешает повтор. Журнал общий и живёт
    // вне адаптера, поэтому новый экземпляр не отправляет тот же requestId.
    // Production-путь: адаптер собирается фабрикой CoreState, журнал не
    // передаётся вручную — иначе тест доказывал бы только «с общим журналом».
    let core_state = harnessport_core::api::CoreState::new(
        &std::env::temp_dir().join(format!("dedupe-restart-{}", std::process::id())),
    )
    .expect("состояние Core");
    let session = session_for("mock");
    let policy = || {
        (
            harnessport_protocol::capability::CapabilitySet::from([Capability::supported(
                "session.send",
            )]),
            grants_for(&session),
        )
    };

    let (capabilities, grants) = policy();
    let first_adapter = core_state
        .start_adapter(mock_manifest_for_send())
        .await
        .expect("старт 1");
    let mut first_adapter = first_adapter.with_policy(capabilities, grants);
    let first = first_adapter
        .send_message(
            session.clone(),
            "раз".to_string(),
            "req-restart".to_string(),
        )
        .await
        .expect("первая отправка");
    assert_eq!(first.get("accepted").and_then(|v| v.as_bool()), Some(true));
    let first_count = first_adapter
        .call("sendCount", serde_json::json!({}))
        .await
        .expect("счётчик первого процесса");
    assert_eq!(first_count.as_u64(), Some(1));
    first_adapter.shutdown().await;

    // Перезапуск: новый пустой процесс, тот же общий журнал.
    let (capabilities, grants) = policy();
    let second_adapter = core_state
        .start_adapter(mock_manifest_for_send())
        .await
        .expect("старт 2");
    let mut second_adapter = second_adapter.with_policy(capabilities, grants);
    let repeat = second_adapter
        .send_message(
            session.clone(),
            "два".to_string(),
            "req-restart".to_string(),
        )
        .await
        .expect("повтор после перезапуска");
    assert_eq!(
        repeat.get("deduplicated").and_then(|v| v.as_bool()),
        Some(true),
        "повтор после перезапуска не должен уходить в нативную сессию"
    );
    assert_eq!(
        repeat.get("status").and_then(|v| v.as_str()),
        Some("outcome_unknown")
    );
    let count = second_adapter
        .call("sendCount", serde_json::json!({}))
        .await
        .expect("счётчик отправок");
    assert_eq!(
        count.as_u64(),
        Some(0),
        "второй процесс не получил повторную отправку"
    );
    second_adapter.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn deduplication_survives_core_restart_with_same_state() {
    // Нативный send принят, ACK потерян, Core перезапущен с тем же --state:
    // тот же requestId не должен уйти в существующую сессию снова.
    let directory =
        std::env::temp_dir().join(format!("dedupe-core-restart-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    let session = session_for("mock");
    let policy = || {
        (
            harnessport_protocol::capability::CapabilitySet::from([Capability::supported(
                "session.send",
            )]),
            grants_for(&session),
        )
    };

    // Первый Core: отправка принята адаптером.
    let first_state = harnessport_core::api::CoreState::new(&directory).expect("Core 1");
    let (capabilities, grants) = policy();
    let mut first_adapter = first_state
        .start_adapter(mock_manifest_for_send())
        .await
        .expect("адаптер 1")
        .with_policy(capabilities, grants);
    first_adapter
        .send_message(
            session.clone(),
            "раз".to_string(),
            "req-core-restart".to_string(),
        )
        .await
        .expect("первая отправка");
    first_adapter.shutdown().await;
    // Освобождаем SQLite до имитации перезапуска.
    drop(first_adapter);
    drop(first_state);

    // Второй Core на том же каталоге состояния.
    let second_state = harnessport_core::api::CoreState::new(&directory).expect("Core 2");
    let (capabilities, grants) = policy();
    let mut second_adapter = second_state
        .start_adapter(mock_manifest_for_send())
        .await
        .expect("адаптер 2")
        .with_policy(capabilities, grants);
    let repeat = second_adapter
        .send_message(
            session.clone(),
            "два".to_string(),
            "req-core-restart".to_string(),
        )
        .await
        .expect("повтор после перезапуска Core");
    assert_eq!(
        repeat.get("deduplicated").and_then(|v| v.as_bool()),
        Some(true),
        "повтор после рестарта Core не должен уходить в сессию"
    );
    assert_eq!(
        repeat.get("status").and_then(|v| v.as_str()),
        Some("outcome_unknown"),
        "исход первой отправки неизвестен — accepted не заявляем"
    );
    let count = second_adapter
        .call("sendCount", serde_json::json!({}))
        .await
        .expect("счётчик");
    assert_eq!(
        count.as_u64(),
        Some(0),
        "второй процесс не получил отправку"
    );
    second_adapter.shutdown().await;
    drop(second_state);
    drop(second_adapter);
    std::fs::remove_dir_all(&directory).expect("очистка");
}

#[cfg(unix)]
#[tokio::test]
async fn same_request_id_in_two_engines_is_two_prompts() {
    // Ключ дедупликации включает engine: dsh и pi с одним installation_id
    // и одним requestId — разные запросы, второй не должен «схлопнуться».
    let directory = std::env::temp_dir().join(format!("dedupe-engines-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    let state = harnessport_core::api::CoreState::new(&directory).expect("Core");

    let session = |engine: &str| harnessport_protocol::identity::SessionRef {
        installation: harnessport_protocol::identity::EngineInstallationRef {
            environment_id: harnessport_protocol::identity::EnvironmentId::new("env-mock")
                .expect("id"),
            engine_id: engine.to_string(),
            installation_id: "mock-install".to_string(),
        },
        native_session_id: format!("native-{engine}"),
        project_id: None,
    };
    let manifest = |engine: &str| {
        let mut manifest = mock_manifest_for_send();
        manifest.engine = Some(engine.to_string());
        manifest
    };

    let dsh = session("dsh");
    let pi = session("pi");
    let mut dsh_adapter = state
        .start_adapter(manifest("dsh"))
        .await
        .expect("адаптер dsh")
        .with_policy(
            harnessport_protocol::capability::CapabilitySet::from([Capability::supported(
                "session.send",
            )]),
            grants_for(&dsh),
        );
    let first = dsh_adapter
        .send_message(dsh, "dsh".to_string(), "req-shared".to_string())
        .await
        .expect("dsh send");
    assert_eq!(first.get("accepted").and_then(|v| v.as_bool()), Some(true));

    let mut pi_adapter = state
        .start_adapter(manifest("pi"))
        .await
        .expect("адаптер pi")
        .with_policy(
            harnessport_protocol::capability::CapabilitySet::from([Capability::supported(
                "session.send",
            )]),
            grants_for(&pi),
        );
    let second = pi_adapter
        .send_message(pi, "pi".to_string(), "req-shared".to_string())
        .await
        .expect("pi send");
    assert_eq!(
        second.get("accepted").and_then(|v| v.as_bool()),
        Some(true),
        "второй движок с тем же requestId не должен дедуплицироваться: {second:?}"
    );
    dsh_adapter.shutdown().await;
    pi_adapter.shutdown().await;
    drop(state);
    drop(pi_adapter);
    drop(dsh_adapter);
    std::fs::remove_dir_all(&directory).expect("очистка");
}

#[cfg(unix)]
#[tokio::test]
async fn db_error_releases_ram_claim_so_retry_can_send() {
    // SQLITE_BUSY на durable claim: отправки нет, RAM-бронь снята — после
    // восстановления БД тот же requestId уходит впервые, а не «outcome_unknown».
    let directory = std::env::temp_dir().join(format!("dedupe-busy-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    let state = harnessport_core::api::CoreState::new(&directory).expect("Core");
    let session = session_for("mock");
    let mut adapter = state
        .start_adapter(mock_manifest_for_send())
        .await
        .expect("адаптер")
        .with_policy(
            harnessport_protocol::capability::CapabilitySet::from([Capability::supported(
                "session.send",
            )]),
            grants_for(&session),
        );

    let blocker = rusqlite::Connection::open(directory.join("registry.sqlite"))
        .expect("блокирующее соединение");
    blocker
        .execute_batch("BEGIN IMMEDIATE;")
        .expect("внешняя write-транзакция");

    let error = adapter
        .send_message(session.clone(), "раз".to_string(), "req-busy".to_string())
        .await
        .expect_err("БД занята — отправки нет");
    assert!(
        error.message.to_lowercase().contains("locked") || error.message.contains("busy"),
        "ожидалась ошибка блокировки: {error:?}"
    );

    blocker
        .execute_batch("ROLLBACK;")
        .expect("снять блокировку");
    drop(blocker);

    let retry = adapter
        .send_message(session, "раз".to_string(), "req-busy".to_string())
        .await
        .expect("после восстановления БД отправка проходит");
    assert_eq!(
        retry.get("accepted").and_then(|v| v.as_bool()),
        Some(true),
        "ложной брони быть не должно: {retry:?}"
    );
    adapter.shutdown().await;
    drop(state);
    drop(adapter);
    std::fs::remove_dir_all(&directory).expect("очистка");
}

#[cfg(unix)]
#[tokio::test]
async fn legacy_claim_without_engine_blocks_retry_end_to_end() {
    // Апгрейд: старая бронь (engine='') не знает движка. Повтор того же
    // requestId через новый send-путь НЕ должен уйти в нативную сессию.
    let directory = std::env::temp_dir().join(format!("dedupe-legacy-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    let state = harnessport_core::api::CoreState::new(&directory).expect("Core");
    {
        let connection =
            rusqlite::Connection::open(directory.join("registry.sqlite")).expect("conn");
        connection
            .execute(
                "INSERT INTO request_ledger
                     (environment_id, installation_id, engine_id, request_id)
                 VALUES ('env-mock', 'mock-install', '', 'req-legacy')",
                [],
            )
            .expect("legacy claim");
    }
    let session = session_for("mock");
    let mut adapter = state
        .start_adapter(mock_manifest_for_send())
        .await
        .expect("адаптер")
        .with_policy(
            harnessport_protocol::capability::CapabilitySet::from([Capability::supported(
                "session.send",
            )]),
            grants_for(&session),
        );
    let repeat = adapter
        .send_message(session, "повтор".to_string(), "req-legacy".to_string())
        .await
        .expect("повтор");
    assert_eq!(
        repeat.get("deduplicated").and_then(|v| v.as_bool()),
        Some(true),
        "legacy-бронь должна блокировать повтор: {repeat:?}"
    );
    assert_eq!(
        repeat.get("status").and_then(|v| v.as_str()),
        Some("outcome_unknown"),
        "исход неизвестен, accepted не заявляем"
    );
    let count = adapter
        .call("sendCount", serde_json::json!({}))
        .await
        .expect("счётчик");
    assert_eq!(count.as_u64(), Some(0), "в сессию ничего не отправлено");
    adapter.shutdown().await;
    drop(state);
    drop(adapter);
    std::fs::remove_dir_all(&directory).expect("очистка");
}

#[tokio::test]
async fn raw_call_cannot_bypass_history_permissions() {
    // session.read выдан, но getHistory/listSessions через публичный call всё
    // равно запрещены: типизированный путь проверяет grant и scope.
    let adapter = ProcessAdapter::start_memory_only(mock_manifest(), fresh_ledger())
        .await
        .expect("старт");
    let session = session_for("mock");
    let mut adapter = adapter.with_policy(
        harnessport_protocol::capability::CapabilitySet::from([
            Capability::supported("session.read"),
            Capability::supported("history.read"),
        ]),
        harnessport_core::grants::GrantStore::new(),
    );
    let history = adapter
        .call(
            "getHistory",
            serde_json::json!({ "sessionRef": session.clone() }),
        )
        .await
        .expect_err("raw getHistory запрещён");
    assert_eq!(history.code, ErrorCode::PermissionRequired);
    let sessions = adapter
        .call("listSessions", serde_json::json!({}))
        .await
        .expect_err("raw listSessions запрещён");
    assert_eq!(sessions.code, ErrorCode::PermissionRequired);

    // Типизированный путь без grant — тоже отказ (default deny).
    let error = adapter
        .get_history(session)
        .await
        .expect_err("нет grant session.read");
    assert_eq!(error.code, ErrorCode::PermissionRequired);
    adapter.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn pending_claim_after_cancellation_is_retryable() {
    // Отмена future между броней и отправкой оставляет status='pending':
    // ничего не ушло, поэтому повтор обязан отправить, а затем заблокировать
    // следующий повтор (dispatched).
    let directory = std::env::temp_dir().join(format!("dedupe-pending-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    let state = harnessport_core::api::CoreState::new(&directory).expect("Core");
    {
        let connection =
            rusqlite::Connection::open(directory.join("registry.sqlite")).expect("conn");
        connection
            .execute(
                "INSERT INTO request_ledger
                     (environment_id, installation_id, engine_id, request_id, status)
                 VALUES ('env-mock', 'mock-install', 'mock', 'req-cancel', 'pending')",
                [],
            )
            .expect("pending claim");
    }
    let session = session_for("mock");
    let mut adapter = state
        .start_adapter(mock_manifest_for_send())
        .await
        .expect("адаптер")
        .with_policy(
            harnessport_protocol::capability::CapabilitySet::from([Capability::supported(
                "session.send",
            )]),
            grants_for(&session),
        );
    let sent = adapter
        .send_message(session.clone(), "раз".to_string(), "req-cancel".to_string())
        .await
        .expect("ретрай pending");
    assert_eq!(
        sent.get("accepted").and_then(|v| v.as_bool()),
        Some(true),
        "pending означает «не отправлено» — повтор должен уйти: {sent:?}"
    );
    let count = adapter
        .call("sendCount", serde_json::json!({}))
        .await
        .expect("счётчик");
    assert_eq!(count.as_u64(), Some(1), "отправка ровно одна");

    let repeat = adapter
        .send_message(session, "два".to_string(), "req-cancel".to_string())
        .await
        .expect("повтор");
    assert_eq!(
        repeat.get("deduplicated").and_then(|v| v.as_bool()),
        Some(true),
        "после отправки бронь dispatched: {repeat:?}"
    );
    adapter.shutdown().await;
    drop(state);
    drop(adapter);
    std::fs::remove_dir_all(&directory).expect("очистка");
}

#[cfg(unix)]
#[tokio::test]
async fn cancelled_caller_recovers_after_lease() {
    // Вызывающего отменяют на границе claim → dispatch (задача брони ждёт
    // реестр). Строка остаётся pending; немедленный повтор получит
    // deduplicated до истечения lease (eventual recovery, не мгновенный
    // rollback): guard создаётся только после await claim.
    let directory = std::env::temp_dir().join(format!("dedupe-cancel-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    let state = harnessport_core::api::CoreState::new(&directory).expect("Core");
    let session = session_for("mock");
    let adapter = state
        .start_adapter(mock_manifest_for_send())
        .await
        .expect("адаптер")
        .with_policy(
            harnessport_protocol::capability::CapabilitySet::from([Capability::supported(
                "session.send",
            )]),
            grants_for(&session),
        );
    let adapter = std::sync::Arc::new(tokio::sync::Mutex::new(adapter));

    // Держим реестр: claim-задача встаёт на блокировке, вызывающий отменяется.
    let registry = std::sync::Arc::clone(&state.registry);
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let holder = std::thread::spawn(move || {
        let guard = registry.lock().expect("registry");
        locked_tx.send(()).expect("signal");
        std::thread::sleep(std::time::Duration::from_millis(300));
        drop(guard);
    });
    locked_rx.recv().expect("реестр занят");

    let sender = tokio::spawn({
        let adapter = std::sync::Arc::clone(&adapter);
        let session = session.clone();
        async move {
            let mut adapter = adapter.lock().await;
            adapter
                .send_message(session, "раз".to_string(), "req-cancel-send".to_string())
                .await
        }
    });
    tokio::time::sleep(std::time::Duration::from_millis(60)).await;
    sender.abort();
    let _ = sender.await;
    holder.join().expect("holder");

    let mut status = String::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if let Ok(connection) = rusqlite::Connection::open(directory.join("registry.sqlite")) {
            if let Ok(found) = connection.query_row(
                "SELECT status FROM request_ledger
                 WHERE environment_id = 'env-mock' AND installation_id = 'mock-install'
                   AND engine_id = 'mock' AND request_id = 'req-cancel-send'",
                [],
                |row| row.get::<_, String>(0),
            ) {
                status = found;
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(!status.is_empty(), "бронь должна появиться после claim");
    assert_eq!(
        status, "pending",
        "отмена до отправки не должна оставлять dispatched"
    );

    // Повтор: pending означает «не отправлено». Пока lease прежнего владельца
    // жив, бронь не отдаётся (защита от двух Core); после истечения — отправка.
    let mut adapter = adapter.lock().await;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(12);
    let retry = loop {
        let attempt = adapter
            .send_message(
                session.clone(),
                "раз".to_string(),
                "req-cancel-send".to_string(),
            )
            .await
            .expect("ретрай");
        if attempt.get("accepted").and_then(|v| v.as_bool()) == Some(true) {
            break attempt;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "lease должен истечь и разрешить повтор: {attempt:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    };
    assert_eq!(
        retry.get("accepted").and_then(|v| v.as_bool()),
        Some(true),
        "pending-бронь ретраебельна после lease: {retry:?}"
    );
    let count = adapter
        .call("sendCount", serde_json::json!({}))
        .await
        .expect("счётчик");
    assert_eq!(count.as_u64(), Some(1), "ровно одна отправка");
    let repeat = adapter
        .send_message(session, "два".to_string(), "req-cancel-send".to_string())
        .await
        .expect("повтор");
    assert_eq!(
        repeat.get("deduplicated").and_then(|v| v.as_bool()),
        Some(true),
        "после отправки повтор запрещён: {repeat:?}"
    );
    adapter.shutdown().await;
    drop(state);
    drop(adapter);
    std::fs::remove_dir_all(&directory).expect("очистка");
}

#[tokio::test]
async fn history_of_another_engine_is_rejected() {
    let adapter = ProcessAdapter::start_memory_only(mock_manifest(), fresh_ledger())
        .await
        .expect("старт");
    let foreign = harnessport_protocol::identity::SessionRef {
        installation: harnessport_protocol::identity::EngineInstallationRef {
            environment_id: environment("env-mock"),
            engine_id: "dsh".to_string(),
            installation_id: "mock-install".to_string(),
        },
        native_session_id: "native-foreign".to_string(),
        project_id: None,
    };
    let mut adapter = adapter.with_policy(
        harnessport_protocol::capability::CapabilitySet::from([
            Capability::supported("session.read"),
            Capability::supported("history.read"),
        ]),
        harnessport_core::grants::GrantStore::new(),
    );
    let error = adapter
        .get_history(foreign)
        .await
        .expect_err("чужой движок отклоняется до grant-проверки");
    assert_eq!(error.code, ErrorCode::EngineError);
    adapter.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn post_handoff_cancel_keeps_adapter_connected() {
    // Отмена вызывающего ПОСЛЕ передачи процесса задаче: отправка доигрывает,
    // адаптер остаётся рабочим (процесс живёт в общем слоте, не в future).
    let directory = std::env::temp_dir().join(format!("dedupe-post-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    let state = harnessport_core::api::CoreState::new(&directory).expect("Core");
    let session = session_for("mock");
    let adapter = state
        .start_adapter(mock_manifest_for_send())
        .await
        .expect("адаптер")
        .with_policy(
            harnessport_protocol::capability::CapabilitySet::from([Capability::supported(
                "session.send",
            )]),
            grants_for(&session),
        );
    let adapter = std::sync::Arc::new(tokio::sync::Mutex::new(adapter));
    let sender = tokio::spawn({
        let adapter = std::sync::Arc::clone(&adapter);
        let session = session.clone();
        async move {
            let mut adapter = adapter.lock().await;
            adapter
                .send_message(session, "раз".to_string(), "req-post".to_string())
                .await
        }
    });
    // Ждём dispatched: handoff состоялся, задача владеет отправкой.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if let Ok(connection) = rusqlite::Connection::open(directory.join("registry.sqlite")) {
            let dispatched: bool = connection
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM request_ledger
                     WHERE request_id = 'req-post' AND status = 'dispatched')",
                    [],
                    |row| row.get(0),
                )
                .unwrap_or(false);
            if dispatched {
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    sender.abort();
    let _ = sender.await;

    // Процесс не убит: адаптер отвечает и отправляет новые запросы.
    let mut adapter = adapter.lock().await;
    let mut count = 0;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        count = adapter
            .call("sendCount", serde_json::json!({}))
            .await
            .expect("адаптер жив после отмены")
            .as_u64()
            .unwrap_or(0);
        if count == 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(count, 1, "отправка ровно одна");
    let next = adapter
        .send_message(session, "два".to_string(), "req-post-2".to_string())
        .await
        .expect("новый запрос после отмены");
    assert_eq!(
        next.get("accepted").and_then(|v| v.as_bool()),
        Some(true),
        "адаптер обязан остаться подключённым: {next:?}"
    );
    adapter.shutdown().await;
    drop(state);
    drop(adapter);
    std::fs::remove_dir_all(&directory).expect("очистка");
}

#[cfg(unix)]
#[tokio::test]
async fn two_adapters_same_request_send_once() {
    // Два адаптера (как два Core) на одной БД: lease не даёт отправить дважды.
    let directory = std::env::temp_dir().join(format!("dedupe-two-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    let state = harnessport_core::api::CoreState::new(&directory).expect("Core");
    let session = session_for("mock");
    let mut first = state
        .start_adapter(mock_manifest_for_send())
        .await
        .expect("адаптер 1")
        .with_policy(
            harnessport_protocol::capability::CapabilitySet::from([Capability::supported(
                "session.send",
            )]),
            grants_for(&session),
        );
    let mut second = state
        .start_adapter(mock_manifest_for_send())
        .await
        .expect("адаптер 2")
        .with_policy(
            harnessport_protocol::capability::CapabilitySet::from([Capability::supported(
                "session.send",
            )]),
            grants_for(&session),
        );
    let (a, b) = tokio::join!(
        first.send_message(session.clone(), "раз".to_string(), "req-two".to_string()),
        second.send_message(session.clone(), "раз".to_string(), "req-two".to_string()),
    );
    let accepted = [&a, &b]
        .iter()
        .filter(|r| {
            r.as_ref()
                .ok()
                .and_then(|v| v.get("accepted"))
                .and_then(|v| v.as_bool())
                == Some(true)
        })
        .count();
    assert_eq!(accepted, 1, "ровно один send: {a:?} / {b:?}");
    let count_a = first
        .call("sendCount", serde_json::json!({}))
        .await
        .expect("count a")
        .as_u64()
        .unwrap_or(0);
    let count_b = second
        .call("sendCount", serde_json::json!({}))
        .await
        .expect("count b")
        .as_u64()
        .unwrap_or(0);
    assert_eq!(count_a + count_b, 1, "два IPC send недопустимы");
    first.shutdown().await;
    second.shutdown().await;
    drop(state);
    drop(second);
    drop(first);
    std::fs::remove_dir_all(&directory).expect("очистка");
}

#[tokio::test]
async fn runtime_provider_manifest_is_rejected_by_adapter() {
    let mut manifest = mock_manifest();
    manifest.kind = harnessport_protocol::ipc::PluginKind::RuntimeProvider;
    manifest.engine = None;
    let error = ProcessAdapter::start_memory_only(manifest, fresh_ledger())
        .await
        .expect_err("RuntimeProvider не обслуживается ProcessAdapter");
    assert_eq!(error.code, ErrorCode::Unsupported);
}

#[cfg(unix)]
#[tokio::test]
async fn db_refusal_releases_ram_so_retry_after_release_works() {
    // pending-строка чужого владельца блокирует HTTP-бронь; после её удаления
    // тот же Core обязан принять запрос, а не помнить отказ в RAM.
    let directory = std::env::temp_dir().join(format!("dedupe-ram-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    let state = harnessport_core::api::CoreState::new(&directory).expect("Core");
    {
        let connection =
            rusqlite::Connection::open(directory.join("registry.sqlite")).expect("conn");
        connection
            .execute(
                "INSERT INTO request_ledger
                     (environment_id, installation_id, engine_id, request_id, status, owner_token)
                 VALUES ('env-mock', 'install-1', 'dsh', 'req-ram', 'pending', 'other')",
                [],
            )
            .expect("pending");
    }
    let refused = state
        .claim_request("env-mock", "install-1", "req-ram")
        .expect("первая попытка");
    assert!(!refused, "pending-строка блокирует HTTP-бронь");
    {
        let connection =
            rusqlite::Connection::open(directory.join("registry.sqlite")).expect("conn");
        connection
            .execute(
                "DELETE FROM request_ledger WHERE request_id = 'req-ram'",
                [],
            )
            .expect("release");
    }
    let retried = state
        .claim_request("env-mock", "install-1", "req-ram")
        .expect("повтор после снятия строки");
    assert!(retried, "RAM-бронь не должна помнить отказ БД");
    drop(state);
    std::fs::remove_dir_all(&directory).expect("очистка");
}

#[cfg(unix)]
#[tokio::test]
async fn final_dispatch_gate_denial_after_ledger_wait_blocks_ipc_and_duplicate() {
    // Финальный admission fence вызывается внутри owned send-задачи после
    // durable mark/RAM-ledger/process-lock и до IPC. Держим RAM-ledger guard,
    // дожидаемся dispatched-строки, затем отзываем policy: отправка обязана
    // завершиться PermissionRequired без единого IPC, а повтор — deduplicated.
    use harnessport_protocol::capability::CapabilitySet;
    use harnessport_protocol::errors::PortError;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let directory = std::env::temp_dir().join(format!("dedupe-final-fence-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    let state = harnessport_core::api::CoreState::new(&directory).expect("Core");
    let session = session_for("mock");
    let deny = Arc::new(AtomicBool::new(false));
    let gate_deny = Arc::clone(&deny);
    let adapter = state
        .start_adapter(mock_manifest_for_send())
        .await
        .expect("адаптер")
        .with_policy(
            CapabilitySet::from([Capability::supported("session.send")]),
            grants_for(&session),
        )
        .with_dispatch_gate(move || {
            if gate_deny.load(Ordering::SeqCst) {
                Err(PortError::permission_required(
                    "policy revoked before dispatch",
                ))
            } else {
                Ok(())
            }
        });
    let adapter_slot = Arc::new(tokio::sync::Mutex::new(adapter));

    // Захватываем RAM-ledger ДО отправки: воркер дойдёт до dispatched-строки
    // в SQLite и остановится на ожидании ledger-guard, не дойдя до финального
    // gate и IPC.
    let ledger = state.idempotency_ledger();
    let ledger_guard = ledger.lock().await;
    let send_slot = Arc::clone(&adapter_slot);
    let send_task = tokio::spawn(async move {
        let mut adapter = send_slot.lock().await;
        adapter
            .send_message(
                session.clone(),
                "раз".to_string(),
                "req-final-fence".to_string(),
            )
            .await
    });

    let connection = rusqlite::Connection::open(directory.join("registry.sqlite")).expect("conn");
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let status: Option<String> = connection
            .query_row(
                "SELECT status FROM request_ledger
                 WHERE environment_id = 'env-mock' AND installation_id = 'mock-install'
                   AND engine_id = 'mock' AND request_id = 'req-final-fence'",
                [],
                |row| row.get(0),
            )
            .ok();
        if status.as_deref() == Some("dispatched") {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "dispatched-строка не появилась: {status:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }

    deny.store(true, Ordering::SeqCst);
    drop(ledger_guard);
    let error = send_task
        .await
        .expect("send task")
        .expect_err("финальный gate обязан отклонить отправку");
    assert_eq!(error.code, ErrorCode::PermissionRequired, "{error:?}");
    assert_eq!(error.message, "policy revoked before dispatch");

    {
        let mut adapter = adapter_slot.lock().await;
        let count = adapter
            .call("sendCount", serde_json::json!({}))
            .await
            .expect("счётчик");
        assert_eq!(count.as_u64(), Some(0), "отказ fence не должен делать IPC");
    }
    {
        let ledger = state.idempotency_ledger();
        assert!(
            ledger.lock().await.is_empty(),
            "RAM-бронь должна быть снята после финального отказа"
        );
    }
    let status: String = connection
        .query_row(
            "SELECT status FROM request_ledger
             WHERE environment_id = 'env-mock' AND installation_id = 'mock-install'
               AND engine_id = 'mock' AND request_id = 'req-final-fence'",
            [],
            |row| row.get(0),
        )
        .expect("dispatched-строка остаётся");
    assert_eq!(
        status, "dispatched",
        "durable dispatched остаётся и блокирует повтор"
    );

    let duplicate = {
        let mut adapter = adapter_slot.lock().await;
        adapter
            .send_message(
                session.clone(),
                "два".to_string(),
                "req-final-fence".to_string(),
            )
            .await
            .expect("повтор после dispatched — deduplicated, не ошибка")
    };
    assert_eq!(
        duplicate.get("deduplicated").and_then(|v| v.as_bool()),
        Some(true),
        "{duplicate:?}"
    );
    assert_eq!(
        duplicate.get("status").and_then(|v| v.as_str()),
        Some("outcome_unknown"),
        "{duplicate:?}"
    );
    {
        let mut adapter = adapter_slot.lock().await;
        let count = adapter
            .call("sendCount", serde_json::json!({}))
            .await
            .expect("счётчик");
        assert_eq!(
            count.as_u64(),
            Some(0),
            "повтор после отказа не должен отправлять"
        );
        adapter.shutdown().await;
    }
    drop(connection);
    drop(adapter_slot);
    drop(state);
    std::fs::remove_dir_all(&directory).expect("очистка");
}

fn write_manifest_file(dir: &std::path::Path, value: &serde_json::Value) -> PathBuf {
    let path = dir.join("manifest.json");
    std::fs::write(&path, serde_json::to_vec(value).expect("manifest json")).expect("manifest");
    path
}

fn mock_manifest_value(engine: &str) -> serde_json::Value {
    serde_json::json!({
        "id": "harnessport-mock-adapter",
        "kind": "engine-adapter",
        "version": "0.1.0",
        "sdk_api": "1",
        "engine": engine,
        "entry": [env!("CARGO_BIN_EXE_harnessport-mock-adapter")],
        "permissions": ["session.read", "history.read"]
    })
}

#[tokio::test]
async fn strict_manifest_revalidation_blocks_foreign_engine_and_invalid_shape_before_spawn() {
    let directory =
        std::env::temp_dir().join(format!("dedupe-strict-manifest-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("tmp");
    let state = harnessport_core::api::CoreState::new(&directory).expect("Core");

    // Валидный манифест с точным engine запускает адаптер.
    let valid = write_manifest_file(&directory, &mock_manifest_value("mock"));
    let mut adapter = state
        .start_adapter_from_manifest_path_for_engine(&valid, "mock")
        .await
        .expect("валидный манифест запускается");
    adapter.shutdown().await;

    // Чужой engine отклоняется до spawn (PermissionRequired, не ошибка spawn).
    let foreign = write_manifest_file(&directory, &mock_manifest_value("dsh"));
    let error = state
        .start_adapter_from_manifest_path_for_engine(&foreign, "mock")
        .await
        .expect_err("manifest.engine обязан совпасть с binding");
    assert_eq!(error.code, ErrorCode::PermissionRequired, "{error:?}");
    assert!(
        error.message.contains("manifest.engine"),
        "{}",
        error.message
    );

    // Неизвестное поле файла — strict parse до spawn.
    let mut unknown = mock_manifest_value("mock");
    unknown["extra"] = serde_json::json!(true);
    let unknown_path = write_manifest_file(&directory, &unknown);
    let error = state
        .start_adapter_from_manifest_path_for_engine(&unknown_path, "mock")
        .await
        .expect_err("unknown field");
    assert_eq!(error.code, ErrorCode::InvalidInput, "{error:?}");
    assert!(error.message.contains("unknown field"), "{}", error.message);

    // Битый JSON и чужой kind — fail-closed до spawn.
    std::fs::write(&unknown_path, r#"{"id":"broken"#).expect("broken");
    let error = state
        .start_adapter_from_manifest_path_for_engine(&unknown_path, "mock")
        .await
        .expect_err("malformed JSON");
    assert_eq!(error.code, ErrorCode::InvalidInput, "{error:?}");
    assert!(error.message.contains("манифест JSON"), "{}", error.message);

    let mut runtime = mock_manifest_value("mock");
    runtime["kind"] = serde_json::json!("runtime-provider");
    runtime["engine"] = serde_json::Value::Null;
    let runtime_path = write_manifest_file(&directory, &runtime);
    let error = state
        .start_adapter_from_manifest_path_for_engine(&runtime_path, "mock")
        .await
        .expect_err("RuntimeProvider rejected");
    assert_eq!(error.code, ErrorCode::Unsupported, "{error:?}");
    assert!(error.message.contains("EngineAdapter"), "{}", error.message);

    // Подмена файла после конфигурации: повторный запуск снова читает и
    // проверяет strict-манифест и отклоняет запуск до spawn.
    let changed = write_manifest_file(&directory, &mock_manifest_value("dsh"));
    let error = state
        .start_adapter_from_manifest_path_for_engine(&changed, "mock")
        .await
        .expect_err("подменённый engine отклонён");
    assert_eq!(error.code, ErrorCode::PermissionRequired, "{error:?}");

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let real = write_manifest_file(&directory, &mock_manifest_value("mock"));
        let link = directory.join("link-manifest.json");
        let _ = std::fs::remove_file(&link);
        symlink(&real, &link).expect("symlink");
        let error = state
            .start_adapter_from_manifest_path_for_engine(&link, "mock")
            .await
            .expect_err("symlink отклоняется");
        assert_eq!(error.code, ErrorCode::PermissionRequired, "{error:?}");
        assert!(
            error.message.contains("не обычный файл"),
            "{}",
            error.message
        );
    }

    drop(state);
    std::fs::remove_dir_all(&directory).expect("очистка");
}
