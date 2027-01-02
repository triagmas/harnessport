//! R3: Core ↔ независимый DSH adapter через manifest v1 IPC.

use harnessport_core::events::EventLog;
use harnessport_core::plugin_process::{PluginProcess, ProcessAdapter};
use harnessport_core::ports::plugin::PluginPort;
use harnessport_protocol::errors::ErrorCode;
use harnessport_protocol::events::{EventEnvelope, EventPayload};
use harnessport_protocol::identity::{EnvironmentId, SessionRef};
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
    // Позитивный контракт watch проверяется на явном синтетическом fixture-
    // транспорте: реальный DSH/бинарники не нужны, а SDK не является
    // дефолтным fallback (без сконфигурированного транспорта — fail-closed).
    let (mut process, dir) = fixture_adapter().await;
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
                    "native_session_id": "native-a"
                },
                "maxEvents": 10,
                "timeoutMs": 500
            }),
            Some(scope("env-dsh")),
        )
        .await
        .expect("watchSession");
    let events = result
        .get("events")
        .and_then(|v| v.as_array())
        .expect("events — массив");
    assert!(!events.is_empty(), "fixture отдаёт нормализованные события");
    assert_eq!(
        result.get("transport").and_then(|v| v.as_str()),
        Some("web")
    );
    assert_eq!(
        result
            .pointer("/bounded/max_events")
            .and_then(|v| v.as_u64()),
        Some(10)
    );
    for event in events {
        assert_eq!(
            event
                .pointer("/session_ref/native_session_id")
                .and_then(|v| v.as_str()),
            Some("native-a"),
            "события принадлежат запрошенной сессии: {event:?}"
        );
    }
    let _ = std::fs::remove_dir_all(dir);
    process.shutdown().await;
}

#[tokio::test]
async fn dsh_adapter_watch_without_transports_fails_closed() {
    // Ноль доступных транспортов — честный fail-closed: SDK без бинарника не
    // считается сконфигурированным, дефолтного fallback нет.
    let (mut process, dir) = no_transport_adapter().await;
    let initialized = process
        .call("initialize", serde_json::json!({}))
        .await
        .expect("initialize");
    assert_eq!(
        initialized.get("transports"),
        Some(&serde_json::json!({"sdk": false, "web": false})),
        "недоступные транспорты не должны считаться сконфигурированными"
    );
    let error = process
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
        .expect_err("без транспортов watch должен отклоняться");
    assert_eq!(error.code, ErrorCode::Unsupported);
    assert!(
        error.message.contains("нет сконфигурированного транспорта"),
        "{}",
        error.message
    );
    let _ = std::fs::remove_dir_all(dir);
    process.shutdown().await;
}

fn unique_dir(tag: &str) -> std::path::PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("время")
        .as_nanos();
    std::env::temp_dir().join(format!("harnessport-{tag}-{}-{stamp}", std::process::id()))
}

fn dsh_wrapper(dir: &std::path::Path, env_lines: &str) -> std::path::PathBuf {
    let index = repository_root().join("adapters/dsh/index.mjs");
    let url = format!("file:///{}", index.to_string_lossy().replace('\\', "/"));
    let wrapper = dir.join("wrapper.mjs");
    std::fs::write(
        &wrapper,
        format!(
            "{env_lines}await import({});\n",
            serde_json::to_string(&url).expect("index url"),
        ),
    )
    .expect("wrapper");
    wrapper
}

async fn fixture_adapter() -> (PluginProcess, std::path::PathBuf) {
    let dir = unique_dir("dsh-follow");
    std::fs::create_dir_all(&dir).expect("fixture dir");
    let fixture = dir.join("frames.json");
    std::fs::write(
        &fixture,
        r#"{
          "native-a": [
            {"event":{"type":"turn/start"}},
            {"event":{"type":"message","role":"assistant","text":"secret-a"}},
            {"event":{"type":"turn/end"}}
          ],
          "native-b": [
            {"event":{"type":"message","role":"user","text":"secret-b"}},
            {"event":{"type":"turn/end"}}
          ]
        }"#,
    )
    .expect("fixture json");
    // Явно отключаем реальный SDK-бинарник и web-base, чтобы host env/PATH не
    // могли выбрать настоящий DSH; остаётся только синтетический fixture.
    let missing_bin = dir.join("missing-dsh-bin");
    let env_lines = format!(
        "process.env.HARNESSPORT_DSH_BIN = {};\nprocess.env.HARNESSPORT_DSH_WEB_BASE = '';\nprocess.env.HARNESSPORT_DSH_FOLLOW_FIXTURE = {};\n",
        serde_json::to_string(&missing_bin.display().to_string()).expect("bin path"),
        serde_json::to_string(&fixture.display().to_string()).expect("fixture path"),
    );
    let wrapper = dsh_wrapper(&dir, &env_lines);
    let process = PluginProcess::spawn(&["node".to_string(), wrapper.display().to_string()])
        .await
        .expect("fixture adapter стартует");
    (process, dir)
}

async fn no_transport_adapter() -> (PluginProcess, std::path::PathBuf) {
    let dir = unique_dir("dsh-no-transport");
    std::fs::create_dir_all(&dir).expect("tmp dir");
    let missing_bin = dir.join("missing-dsh-bin");
    let env_lines = format!(
        "process.env.HARNESSPORT_DSH_BIN = {};\nprocess.env.HARNESSPORT_DSH_WEB_BASE = '';\n",
        serde_json::to_string(&missing_bin.display().to_string()).expect("bin path"),
    );
    let wrapper = dsh_wrapper(&dir, &env_lines);
    let process = PluginProcess::spawn(&["node".to_string(), wrapper.display().to_string()])
        .await
        .expect("adapter без транспортов стартует");
    (process, dir)
}

#[tokio::test]
async fn dsh_adapter_watch_feeds_normalized_core_events_with_session_isolation() {
    let (mut process, dir) = fixture_adapter().await;
    let mut all = serde_json::json!({});
    let mut events_by_session = std::collections::HashMap::new();
    for native in ["native-a", "native-b"] {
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
                        "native_session_id": native
                    },
                    "maxEvents": 10,
                    "timeoutMs": 500
                }),
                Some(scope("env-dsh")),
            )
            .await
            .expect("watchSession");
        assert_eq!(
            result.get("transport").and_then(|v| v.as_str()),
            Some("web")
        );
        let events = result
            .get("events")
            .and_then(|v| v.as_array())
            .cloned()
            .expect("events");
        assert!(
            !events.is_empty(),
            "{native}: ожидались события mock session/follow"
        );
        for event in &events {
            assert_eq!(
                event
                    .pointer("/session_ref/native_session_id")
                    .and_then(|v| v.as_str()),
                Some(native),
                "изоляция session_ref"
            );
        }
        events_by_session.insert(native.to_string(), events);
        all[native] = serde_json::json!(null);
    }

    let environment = EnvironmentId::new("env-dsh").expect("env");
    let mut log = EventLog::new(100);
    for (native, events) in &events_by_session {
        for (index, event) in events.iter().enumerate() {
            let session: SessionRef =
                serde_json::from_value(event.get("session_ref").cloned().expect("session_ref"))
                    .expect("SessionRef");
            let payload = match event.get("type").and_then(|v| v.as_str()) {
                Some("message") => EventPayload::Message {
                    session_ref: session.clone(),
                    message_id: format!("{native}:{index}"),
                    role: event
                        .get("role")
                        .and_then(|v| v.as_str())
                        .unwrap_or("assistant")
                        .to_string(),
                },
                Some("turn") => EventPayload::Session {
                    session_ref: session.clone(),
                    state: if event.get("state").and_then(|v| v.as_str()) == Some("started") {
                        "running".to_string()
                    } else {
                        "idle".to_string()
                    },
                },
                other => panic!("неизвестный normalized event: {other:?}"),
            };
            let envelope = EventEnvelope::new(environment.clone(), payload).with_session(session);
            log.append(envelope).expect("append");
        }
    }

    // Подписчик Core: replay_after + фильтр по session_ref (изоляция сессий).
    let replay = log.replay_after(0).expect("replay");
    assert_eq!(replay.len(), 5, "все события обеих сессий в потоке");
    let a_only: Vec<_> = replay
        .iter()
        .filter(|event| {
            event
                .session_ref
                .as_ref()
                .map(|session| session.native_session_id == "native-a")
                .unwrap_or(false)
        })
        .collect();
    assert_eq!(a_only.len(), 3);
    assert!(
        a_only
            .windows(2)
            .all(|pair| pair[0].sequence < pair[1].sequence)
    );
    assert!(
        a_only
            .iter()
            .all(|event| event.installation_id.as_deref() == Some("dsh-install"))
    );
    assert!(!a_only.iter().any(|event| {
        event
            .session_ref
            .as_ref()
            .map(|session| session.native_session_id == "native-b")
            .unwrap_or(false)
    }));
    // Текст истории не попадает в Core payload.
    for event in &replay {
        assert!(
            !format!("{event:?}").contains("secret-a")
                && !format!("{event:?}").contains("secret-b")
        );
    }
    let _ = std::fs::remove_dir_all(dir);
    process.shutdown().await;
}
