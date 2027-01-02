//! R5: Core ↔ Codex/OpenCode adapters через production ProcessAdapter.

use harnessport_core::events::RequestLedger;
use harnessport_core::grants::{Grant, GrantScope, GrantStore};
use harnessport_core::plugin_process::ProcessAdapter;
use harnessport_core::ports::plugin::PluginPort;
use harnessport_protocol::capability::{Capability, CapabilitySet};
use harnessport_protocol::errors::ErrorCode;
use harnessport_protocol::identity::{EngineInstallationRef, EnvironmentId, SessionRef};
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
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
    std::fs::write(&m, format!(r#"{{"id":"harnessport-{engine}-fixture","kind":"engine-adapter","version":"0.1.0","sdk_api":"1","engine":"{engine}","entry":["node","wrapper.mjs"],"permissions":["session.read","history.read","session.watch"]}}"#)).unwrap();
    m
}
fn opencode_wrapper(
    dir: &std::path::Path,
    endpoint: Option<&str>,
    cli: &str,
) -> std::path::PathBuf {
    let index = repo().join("adapters/opencode/index.mjs");
    let w = dir.join("wrapper.mjs");
    let endpoint_line = endpoint
        .map(|value| {
            format!(
                "process.env.HARNESSPORT_OPENCODE_ENDPOINT = {};\n",
                serde_json::to_string(value).unwrap()
            )
        })
        .unwrap_or_default();
    std::fs::write(&w, format!(
        "process.env.HARNESSPORT_OPENCODE_ENVIRONMENT = 'env-opencode';\nprocess.env.HARNESSPORT_OPENCODE_INSTALLATION = 'opencode-install';\nprocess.env.HARNESSPORT_OPENCODE_CLI_PATHS = {};\nprocess.env.HARNESSPORT_OPENCODE_DATA = {};\n{endpoint_line}await import({});\n",
        serde_json::to_string(cli).unwrap(),
        serde_json::to_string(&dir.join("absent-data").display().to_string()).unwrap(),
        serde_json::to_string(&format!("file:///{}", index.display().to_string().replace('\\', "/"))).unwrap()
    )).unwrap();
    let m = dir.join("manifest.json");
    std::fs::write(&m, r#"{"id":"harnessport-opencode-fixture","kind":"engine-adapter","version":"0.1.0","sdk_api":"1","engine":"opencode","entry":["node","wrapper.mjs"],"permissions":["session.read","history.read","session.watch"]}"#).unwrap();
    m
}

fn start_attach_server_with_detect() -> (std::process::Child, String) {
    let mut child = Command::new("node")
        .arg(repo().join("adapters/opencode/test/attach-server.mjs"))
        .env("MOCK_DETECT", "1")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    (child, format!("http://127.0.0.1:{}", line.trim()))
}

fn start_attach_server() -> (std::process::Child, String) {
    let mut child = Command::new("node")
        .arg(repo().join("adapters/opencode/test/attach-server.mjs"))
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    (child, format!("http://127.0.0.1:{}", line.trim()))
}

fn start_mock_server(large: bool) -> (std::process::Child, String) {
    let mut command = Command::new("node");
    command
        .arg(repo().join("adapters/opencode/test/mock-server.mjs"))
        .stdout(Stdio::piped());
    if large {
        command.env("MOCK_LARGE", "1");
    }
    let mut child = command.spawn().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    (child, format!("http://127.0.0.1:{}", line.trim()))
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

fn grant_for(permission: &str, env: &str, installation: &str, engine: &str, native: &str) -> Grant {
    Grant {
        id: format!("g-{env}-{permission}-{native}"),
        permission: permission.to_string(),
        scope: GrantScope {
            environment_id: EnvironmentId::new(env).unwrap(),
            installation_id: Some(installation.to_string()),
            engine_id: Some(engine.to_string()),
            session_ref: Some(SessionRef {
                installation: EngineInstallationRef {
                    environment_id: EnvironmentId::new(env).unwrap(),
                    engine_id: engine.to_string(),
                    installation_id: installation.to_string(),
                },
                native_session_id: native.to_string(),
                project_id: None,
            }),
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
            caps(&["session.read", "history.read", "session.watch"]),
            GrantStore::from(vec![
                grant_env("session.read", "env-codex"),
                grant("session.read"),
                grant("session.watch"),
                grant("history.read"),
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
    let _ = std::fs::remove_dir_all(root);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn opencode_manifest_typed_unavailable() {
    let dir = unique("opencode-typed");
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = opencode_wrapper(&dir, None, "");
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
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn opencode_mock_http_typed_core_contract() {
    let (mut server, endpoint) = start_mock_server(false);
    let dir = unique("opencode-mock");
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = opencode_wrapper(&dir, Some(&endpoint), "");
    let ledger = Arc::new(Mutex::new(RequestLedger::new()));
    let mut adapter = ProcessAdapter::from_manifest_path_memory_only(&manifest, ledger)
        .await
        .unwrap()
        .with_policy(
            caps(&["session.read", "history.read", "session.watch"]),
            GrantStore::from(vec![
                grant_env("session.read", "env-opencode"),
                grant_for(
                    "history.read",
                    "env-opencode",
                    "opencode-install",
                    "opencode",
                    "ses_mock",
                ),
            ]),
        );
    let env = EnvironmentId::new("env-opencode").unwrap();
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
    let history = adapter
        .get_history(SessionRef {
            installation: EngineInstallationRef {
                environment_id: EnvironmentId::new("env-opencode").unwrap(),
                engine_id: "opencode".to_string(),
                installation_id: "opencode-install".to_string(),
            },
            native_session_id: "ses_mock".to_string(),
            project_id: None,
        })
        .await
        .unwrap();
    assert_eq!(
        history
            .get("messages")
            .and_then(|v| v.as_array())
            .unwrap()
            .len(),
        2
    );
    let _ = server.kill();
    let _ = server.wait();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn opencode_found_but_unconfigured_is_unsupported() {
    let dir = unique("opencode-found");
    std::fs::create_dir_all(&dir).unwrap();
    let bin = dir.join(if cfg!(windows) {
        "opencode.exe"
    } else {
        "opencode"
    });
    std::fs::write(&bin, b"x").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let manifest = opencode_wrapper(&dir, None, &bin.display().to_string());
    let ledger = Arc::new(Mutex::new(RequestLedger::new()));
    let mut adapter = ProcessAdapter::from_manifest_path_memory_only(&manifest, ledger)
        .await
        .unwrap()
        .with_policy(
            caps(&["session.read", "session.watch"]),
            GrantStore::from(vec![grant_env("session.read", "env-opencode")]),
        );
    let env = EnvironmentId::new("env-opencode").unwrap();
    let detected = adapter.detect(env.clone()).await.unwrap();
    assert!(detected.iter().all(|c| !c.supported));
    let listed = adapter.list_sessions(env).await;
    assert!(matches!(listed, Err(e) if e.code == ErrorCode::Unsupported));
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn codex_oversized_history_is_typed_and_next_request_survives() {
    let root = unique("codex-frame");
    let dir = root.join("2026/05/01");
    std::fs::create_dir_all(&dir).unwrap();
    let text = "x".repeat(90_000);
    let mut records = vec![
        r#"{"type":"session_meta","ordinal":0,"timestamp":"2026-05-01T00:00:00.000Z","payload":{"id":"codex-frame","cwd":"/f","cli_version":"0.172.0"}}"#.to_string(),
    ];
    for i in 0..15 {
        records.push(format!(r#"{{"type":"response_item","ordinal":{i},"payload":{{"type":"message","role":"user","content":[{{"type":"input_text","text":"{text}"}}]}}}}"#));
    }
    std::fs::write(
        dir.join("rollout-2026-05-01T00-00-00-codex-frame.jsonl"),
        records.join("\n") + "\n",
    )
    .unwrap();
    let wdir = unique("codex-frame-w");
    std::fs::create_dir_all(&wdir).unwrap();
    let manifest = wrapper(&wdir, "codex", "codex", "HARNESSPORT_CODEX_SESSIONS", &root);
    let ledger = Arc::new(Mutex::new(RequestLedger::new()));
    let mut adapter = ProcessAdapter::from_manifest_path_memory_only(&manifest, ledger)
        .await
        .unwrap()
        .with_policy(
            caps(&["session.read", "history.read", "session.watch"]),
            GrantStore::from(vec![
                grant_env("session.read", "env-codex"),
                grant("session.read"),
                grant_for(
                    "history.read",
                    "env-codex",
                    "codex-install",
                    "codex",
                    "codex-frame",
                ),
            ]),
        );
    let history = adapter
        .get_history(SessionRef {
            installation: EngineInstallationRef {
                environment_id: EnvironmentId::new("env-codex").unwrap(),
                engine_id: "codex".to_string(),
                installation_id: "codex-install".to_string(),
            },
            native_session_id: "codex-frame".to_string(),
            project_id: None,
        })
        .await;
    assert!(
        matches!(&history, Err(e) if e.code == ErrorCode::Unsupported),
        "unexpected: {history:?}"
    );
    let listed = adapter
        .list_sessions(EnvironmentId::new("env-codex").unwrap())
        .await
        .unwrap();
    assert_eq!(
        listed
            .get("sessions")
            .and_then(|v| v.as_array())
            .unwrap()
            .len(),
        1
    );
    let _ = std::fs::remove_dir_all(root);
    let _ = std::fs::remove_dir_all(wdir);
}

#[tokio::test]
async fn opencode_oversized_history_is_typed_and_next_request_survives() {
    let (mut server, endpoint) = start_mock_server(true);
    let dir = unique("opencode-frame");
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = opencode_wrapper(&dir, Some(&endpoint), "");
    let ledger = Arc::new(Mutex::new(RequestLedger::new()));
    let mut adapter = ProcessAdapter::from_manifest_path_memory_only(&manifest, ledger)
        .await
        .unwrap()
        .with_policy(
            caps(&["session.read", "history.read", "session.watch"]),
            GrantStore::from(vec![
                grant_env("session.read", "env-opencode"),
                grant_for(
                    "history.read",
                    "env-opencode",
                    "opencode-install",
                    "opencode",
                    "ses_mock",
                ),
            ]),
        );
    let env = EnvironmentId::new("env-opencode").unwrap();
    let history = adapter
        .get_history(SessionRef {
            installation: EngineInstallationRef {
                environment_id: EnvironmentId::new("env-opencode").unwrap(),
                engine_id: "opencode".to_string(),
                installation_id: "opencode-install".to_string(),
            },
            native_session_id: "ses_mock".to_string(),
            project_id: None,
        })
        .await;
    assert!(matches!(history, Err(e) if e.code == ErrorCode::Unsupported));
    let listed = adapter.list_sessions(env).await.unwrap();
    assert_eq!(
        listed
            .get("sessions")
            .and_then(|v| v.as_array())
            .unwrap()
            .len(),
        1
    );
    let _ = server.kill();
    let _ = server.wait();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn opencode_observe_attach_live_events_and_controller_denied() {
    let (mut server, endpoint) = start_attach_server();
    let dir = unique("opencode-attach");
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = opencode_wrapper(&dir, Some(&endpoint), "");
    let ledger = Arc::new(Mutex::new(RequestLedger::new()));
    let mut adapter = ProcessAdapter::from_manifest_path_memory_only(&manifest, ledger)
        .await
        .unwrap()
        .with_policy(
            caps(&["session.attach", "session.control"]),
            GrantStore::from(vec![
                grant_env("session.watch", "env-opencode"),
                grant_env("session.send", "env-opencode"),
            ]),
        );
    let session = SessionRef {
        installation: EngineInstallationRef {
            environment_id: EnvironmentId::new("env-opencode").unwrap(),
            engine_id: "opencode".to_string(),
            installation_id: "opencode-install".to_string(),
        },
        native_session_id: "ses_live".to_string(),
        project_id: None,
    };
    let attachment = adapter
        .attach_session(session.clone(), "observe")
        .await
        .unwrap();
    let id = attachment
        .get("attachment_id")
        .and_then(|v| v.as_str())
        .unwrap()
        .to_string();
    assert_eq!(
        attachment.get("mode").and_then(|v| v.as_str()),
        Some("observe")
    );
    let mut events = Vec::new();
    for _ in 0..50 {
        let batch = adapter.next_attach_events(&id, 10).await.unwrap();
        events.extend(
            batch
                .get("events")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default(),
        );
        if events.len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let kinds: Vec<_> = events
        .iter()
        .filter_map(|e| e.get("kind").and_then(|v| v.as_str()))
        .collect();
    assert!(kinds.contains(&"tool.called"));
    assert!(kinds.contains(&"approval.asked"));
    let control = adapter.attach_session(session, "control").await;
    assert!(matches!(control, Err(e) if e.code == ErrorCode::Unsupported));
    adapter.detach_attachment(&id).await.unwrap();
    assert!(
        server.try_wait().unwrap().is_none(),
        "external attach server не должен быть остановлен"
    );
    let _ = server.kill();
    let _ = server.wait();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn opencode_real_detect_then_attach_and_policy_replacement_denies_poll() {
    let (mut server, endpoint) = start_attach_server_with_detect();
    let dir = unique("opencode-detect");
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = opencode_wrapper(&dir, Some(&endpoint), "");
    let ledger = Arc::new(Mutex::new(RequestLedger::new()));
    let mut adapter = ProcessAdapter::from_manifest_path_memory_only(&manifest, ledger)
        .await
        .unwrap()
        .with_policy(CapabilitySet::new(), GrantStore::new());
    let env = EnvironmentId::new("env-opencode").unwrap();
    let detected = adapter.detect(env.clone()).await.unwrap();
    assert!(
        detected
            .iter()
            .any(|c| c.name == "session.attach" && c.supported),
        "detect должен видеть SSE fixture"
    );
    // session.attach без grant обязан отказать до I/O; list здесь не проверяем.
    let unbound = SessionRef {
        installation: EngineInstallationRef {
            environment_id: env.clone(),
            engine_id: "opencode".to_string(),
            installation_id: "opencode-install".to_string(),
        },
        native_session_id: "ses_live".to_string(),
        project_id: None,
    };
    let denied = adapter.attach_session(unbound, "observe").await;
    assert!(
        matches!(denied, Err(ref e) if e.code == ErrorCode::Unsupported),
        "unexpected: {denied:?}"
    );
    let caps = CapabilitySet::from([Capability::supported("session.attach")]);
    let grants = GrantStore::from(vec![grant_env("session.watch", "env-opencode")]);
    let mut adapter = adapter.with_policy(caps.clone(), grants);
    let session = SessionRef {
        installation: EngineInstallationRef {
            environment_id: env.clone(),
            engine_id: "opencode".to_string(),
            installation_id: "opencode-install".to_string(),
        },
        native_session_id: "ses_live".to_string(),
        project_id: None,
    };
    let attachment = adapter
        .attach_session(session.clone(), "observe")
        .await
        .unwrap();
    let id = attachment
        .get("attachment_id")
        .and_then(|v| v.as_str())
        .unwrap()
        .to_string();
    let before = adapter.next_attach_events(&id, 10).await.unwrap();
    assert!(before.get("events").and_then(|v| v.as_array()).is_some());
    // policy replacement без grant: следующий poll обязан отказать
    let mut denied = adapter.replace_policy(caps, GrantStore::new()).await;
    let poll = denied.next_attach_events(&id, 10).await;
    assert!(matches!(poll, Err(e) if e.code == ErrorCode::PermissionRequired));
    // deny уже инвалидировал handle: cleanup повторно handle не раскрывает.
    let cleanup = denied.detach_attachment(&id).await;
    assert!(matches!(cleanup, Err(e) if e.code == ErrorCode::PermissionRequired));
    denied.shutdown().await;
    assert!(server.try_wait().unwrap().is_none());
    let _ = server.kill();
    let _ = server.wait();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn opencode_attach_rejects_expired_grant_and_foreign_attachment_id() {
    let dir = unique("opencode-attach-fence");
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = opencode_wrapper(&dir, Some("http://127.0.0.1:1"), "");
    let ledger = Arc::new(Mutex::new(RequestLedger::new()));
    let mut expired = grant_env("session.watch", "env-opencode");
    expired.expires_at = SystemTime::now() - Duration::from_secs(1);
    let mut adapter = ProcessAdapter::from_manifest_path_memory_only(&manifest, ledger)
        .await
        .unwrap()
        .with_policy(caps(&["session.attach"]), GrantStore::from(vec![expired]));
    let session = SessionRef {
        installation: EngineInstallationRef {
            environment_id: EnvironmentId::new("env-opencode").unwrap(),
            engine_id: "opencode".to_string(),
            installation_id: "opencode-install".to_string(),
        },
        native_session_id: "ses_live".to_string(),
        project_id: None,
    };
    let denied = adapter.attach_session(session, "observe").await;
    assert!(matches!(denied, Err(e) if e.code == ErrorCode::PermissionRequired));
    let foreign = adapter.next_attach_events("att_foreign", 10).await;
    assert!(matches!(foreign, Err(e) if e.code == ErrorCode::PermissionRequired));
    adapter.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn opencode_core_attachment_revoke_restore_denies_and_terminal_drain_works() {
    let (mut server, endpoint) = start_attach_server();
    let dir = unique("opencode-attach-revoke");
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = opencode_wrapper(&dir, Some(&endpoint), "");
    let ledger = Arc::new(Mutex::new(RequestLedger::new()));
    let caps = caps(&["session.attach"]);
    let grants = GrantStore::from(vec![grant_env("session.watch", "env-opencode")]);
    let mut adapter = ProcessAdapter::from_manifest_path_memory_only(&manifest, ledger)
        .await
        .unwrap()
        .with_policy(caps.clone(), grants.clone());
    let session = SessionRef {
        installation: EngineInstallationRef {
            environment_id: EnvironmentId::new("env-opencode").unwrap(),
            engine_id: "opencode".to_string(),
            installation_id: "opencode-install".to_string(),
        },
        native_session_id: "ses_live".to_string(),
        project_id: None,
    };
    let attachment = adapter
        .attach_session(session.clone(), "observe")
        .await
        .unwrap();
    let id = attachment
        .get("attachment_id")
        .and_then(|v| v.as_str())
        .unwrap()
        .to_string();
    let mut got = false;
    for _ in 0..20 {
        let batch = adapter.next_attach_events(&id, 10).await.unwrap();
        if !batch
            .get("events")
            .and_then(|v| v.as_array())
            .unwrap()
            .is_empty()
        {
            got = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(got);
    let mut revoked = adapter
        .replace_policy(caps.clone(), GrantStore::new())
        .await;
    let denied = revoked.next_attach_events(&id, 10).await;
    assert!(matches!(denied, Err(e) if e.code == ErrorCode::PermissionRequired));
    let mut restored = revoked.replace_policy(caps, grants).await;
    let after_restore = restored.next_attach_events(&id, 10).await;
    assert!(
        matches!(after_restore, Err(e) if e.code == ErrorCode::PermissionRequired),
        "restore не должен оживлять старый attachment"
    );
    restored.shutdown().await;
    let _ = server.kill();
    let _ = server.wait();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn opencode_core_terminal_drain_delivers_queued_events_before_closed() {
    let (mut server, endpoint) = start_attach_server_terminal();
    let dir = unique("opencode-attach-drain");
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = opencode_wrapper(&dir, Some(&endpoint), "");
    let ledger = Arc::new(Mutex::new(RequestLedger::new()));
    let mut adapter = ProcessAdapter::from_manifest_path_memory_only(&manifest, ledger)
        .await
        .unwrap()
        .with_policy(
            caps(&["session.attach"]),
            GrantStore::from(vec![grant_env("session.watch", "env-opencode")]),
        );
    let session = SessionRef {
        installation: EngineInstallationRef {
            environment_id: EnvironmentId::new("env-opencode").unwrap(),
            engine_id: "opencode".to_string(),
            installation_id: "opencode-install".to_string(),
        },
        native_session_id: "ses_live".to_string(),
        project_id: None,
    };
    let attachment = adapter.attach_session(session, "observe").await.unwrap();
    let id = attachment
        .get("attachment_id")
        .and_then(|v| v.as_str())
        .unwrap()
        .to_string();
    let mut ids = Vec::new();
    let mut closed = false;
    for _ in 0..100 {
        let batch = adapter.next_attach_events(&id, 1).await.unwrap();
        for event in batch
            .get("events")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default()
        {
            ids.push(
                event
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
            );
        }
        if batch.get("closed").and_then(|v| v.as_bool()) == Some(true) {
            closed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(closed, "terminal drain обязан завершиться closed");
    assert!(ids.contains(&"evt_core_1".to_string()));
    assert!(ids.contains(&"evt_core_2".to_string()));
    adapter.shutdown().await;
    let _ = server.kill();
    let _ = server.wait();
    let _ = std::fs::remove_dir_all(dir);
}

fn start_attach_server_terminal() -> (std::process::Child, String) {
    let mut child = Command::new("node")
        .arg(repo().join("adapters/opencode/test/attach-server.mjs"))
        .env("MOCK_TERMINAL", "1")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    (child, format!("http://127.0.0.1:{}", line.trim()))
}

#[tokio::test]
async fn opencode_policy_revoke_restore_without_poll_invalidates_attachment() {
    let (mut server, endpoint) = start_attach_server_with_detect();
    let dir = unique("opencode-attach-nopoll");
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = opencode_wrapper(&dir, Some(&endpoint), "");
    let ledger = Arc::new(Mutex::new(RequestLedger::new()));
    let caps = caps(&["session.attach"]);
    let grants = GrantStore::from(vec![grant_env("session.watch", "env-opencode")]);
    let mut adapter = ProcessAdapter::from_manifest_path_memory_only(&manifest, ledger)
        .await
        .unwrap()
        .with_policy(caps.clone(), grants.clone());
    let session = SessionRef {
        installation: EngineInstallationRef {
            environment_id: EnvironmentId::new("env-opencode").unwrap(),
            engine_id: "opencode".to_string(),
            installation_id: "opencode-install".to_string(),
        },
        native_session_id: "ses_live".to_string(),
        project_id: None,
    };
    let attachment = adapter.attach_session(session, "observe").await.unwrap();
    let id = attachment
        .get("attachment_id")
        .and_then(|v| v.as_str())
        .unwrap()
        .to_string();
    let mut got = false;
    for _ in 0..20 {
        let batch = adapter.next_attach_events(&id, 10).await.unwrap();
        if !batch
            .get("events")
            .and_then(|v| v.as_array())
            .unwrap()
            .is_empty()
        {
            got = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(got);
    // Revoke и restore БЕЗ промежуточного poll: старый handle обязан остаться мёртвым.
    let revoked = adapter
        .replace_policy(caps.clone(), GrantStore::new())
        .await;
    let mut restored = revoked.replace_policy(caps, grants).await;
    let after = restored.next_attach_events(&id, 10).await;
    assert!(
        matches!(after, Err(e) if e.code == ErrorCode::PermissionRequired),
        "restore без poll не должен выдавать старые события"
    );
    restored.shutdown().await;
    let _ = server.kill();
    let _ = server.wait();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn opencode_post_ipc_expiry_denies_buffered_batch_without_events() {
    let dir = unique("opencode-delayed-ipc");
    std::fs::create_dir_all(&dir).unwrap();
    let fixture =
        repo().join("crates/harnessport-mock-adapter/tests/fixtures/delayed-attach-adapter.mjs");
    let wrapper = dir.join("wrapper.mjs");
    std::fs::write(
        &wrapper,
        format!(
            "process.env.HARNESSPORT_TEST_NEXT_DELAY_MS = '500';\nawait import({});\n",
            serde_json::to_string(&format!(
                "file:///{}",
                fixture.display().to_string().replace('\\', "/")
            ))
            .unwrap()
        ),
    )
    .unwrap();
    let manifest = dir.join("manifest.json");
    std::fs::write(&manifest, r#"{"id":"harnessport-delayed-attach","kind":"engine-adapter","version":"0.1.0","sdk_api":"1","engine":"opencode","entry":["node","wrapper.mjs"],"permissions":["session.read","history.read","session.watch"]}"#).unwrap();
    let ledger = Arc::new(Mutex::new(RequestLedger::new()));
    let mut adapter = ProcessAdapter::from_manifest_path_memory_only(&manifest, ledger)
        .await
        .unwrap()
        .with_policy(
            caps(&["session.attach"]),
            GrantStore::from(vec![grant_env("session.watch", "env-opencode")]),
        );
    let session = SessionRef {
        installation: EngineInstallationRef {
            environment_id: EnvironmentId::new("env-opencode").unwrap(),
            engine_id: "opencode".to_string(),
            installation_id: "opencode-install".to_string(),
        },
        native_session_id: "ses_live".to_string(),
        project_id: None,
    };
    // grant короче IPC-задержки: attach успевает, poll стартует валидным, ответ приходит после expiry.
    let grant = Grant {
        id: "short-watch".to_string(),
        permission: "session.watch".to_string(),
        scope: GrantScope {
            environment_id: EnvironmentId::new("env-opencode").unwrap(),
            installation_id: Some("opencode-install".to_string()),
            engine_id: Some("opencode".to_string()),
            session_ref: Some(session.clone()),
            task_id: None,
        },
        expires_at: SystemTime::now() + Duration::from_millis(500),
    };
    adapter = adapter
        .replace_policy(caps(&["session.attach"]), GrantStore::from(vec![grant]))
        .await;
    let attachment = adapter.attach_session(session, "observe").await.unwrap();
    let id = attachment
        .get("attachment_id")
        .and_then(|v| v.as_str())
        .unwrap()
        .to_string();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let batch = adapter.next_attach_events(&id, 10).await;
    assert!(
        matches!(batch, Err(e) if e.code == ErrorCode::PermissionRequired),
        "поздний IPC-ответ обязан быть отклонён без событий"
    );
    let after = adapter.next_attach_events(&id, 10).await;
    assert!(matches!(after, Err(e) if e.code == ErrorCode::PermissionRequired));
    adapter.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn codex_history_read_grant_is_not_implied_by_session_read() {
    let root = codex_root();
    let dir = unique("codex-history-grant");
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = wrapper(&dir, "codex", "codex", "HARNESSPORT_CODEX_SESSIONS", &root);
    let ledger = Arc::new(Mutex::new(RequestLedger::new()));
    let mut adapter = ProcessAdapter::from_manifest_path_memory_only(&manifest, ledger)
        .await
        .unwrap()
        .with_policy(
            caps(&["session.read", "history.read", "session.watch"]),
            GrantStore::from(vec![
                grant_env("session.read", "env-codex"),
                grant("session.read"),
            ]),
        );
    let history = adapter.get_history(session()).await;
    assert!(
        matches!(&history, Err(e) if e.code == ErrorCode::PermissionRequired),
        "session.read не должен подразумевать history.read: {history:?}"
    );
    // List по-прежнему разрешён: отказ относится только к history.
    adapter
        .list_sessions(EnvironmentId::new("env-codex").unwrap())
        .await
        .expect("session.read list остаётся доступным");
    let _ = std::fs::remove_dir_all(root);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn opencode_history_read_grant_is_not_implied_by_session_read() {
    let (mut server, endpoint) = start_mock_server(false);
    let dir = unique("opencode-history-grant");
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = opencode_wrapper(&dir, Some(&endpoint), "");
    let ledger = Arc::new(Mutex::new(RequestLedger::new()));
    let mut adapter = ProcessAdapter::from_manifest_path_memory_only(&manifest, ledger)
        .await
        .unwrap()
        .with_policy(
            caps(&["session.read", "history.read", "session.watch"]),
            GrantStore::from(vec![grant_env("session.read", "env-opencode")]),
        );
    let history = adapter
        .get_history(SessionRef {
            installation: EngineInstallationRef {
                environment_id: EnvironmentId::new("env-opencode").unwrap(),
                engine_id: "opencode".to_string(),
                installation_id: "opencode-install".to_string(),
            },
            native_session_id: "ses_mock".to_string(),
            project_id: None,
        })
        .await;
    assert!(
        matches!(&history, Err(e) if e.code == ErrorCode::PermissionRequired),
        "session.read не должен подразумевать history.read: {history:?}"
    );
    adapter
        .list_sessions(EnvironmentId::new("env-opencode").unwrap())
        .await
        .expect("list остаётся доступным");
    let _ = server.kill();
    let _ = server.wait();
    let _ = std::fs::remove_dir_all(dir);
}
