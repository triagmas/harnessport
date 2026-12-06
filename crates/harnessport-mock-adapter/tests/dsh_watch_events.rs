//! R3: production-путь watchSession → EventEnvelope → Core EventLog →
//! реальный GET /v1/events с изоляцией environment/installation/session.

use harnessport_core::api::{CoreState, build_router};
use harnessport_core::grants::{Grant, GrantScope, GrantStore};
use harnessport_core::ports::plugin::PluginPort;
use harnessport_protocol::capability::{Capability, CapabilitySet};
use harnessport_protocol::identity::{EngineInstallationRef, EnvironmentId, SessionRef};
use std::net::SocketAddr;
use std::time::{Duration, SystemTime};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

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

fn fixture_manifest(dir: &std::path::Path) -> std::path::PathBuf {
    std::fs::create_dir_all(dir).expect("fixture dir");
    let frames = dir.join("frames.json");
    std::fs::write(
        &frames,
        r#"{
          "native-a": [
            {"event":{"type":"turn/start"}},
            {"event":{"type":"message","role":"assistant","text":"secret-a"}},
            {"event":{"type":"turn/end"}}
          ],
          "native-b": [
            {"event":{"type":"message","role":"user","text":"secret-b"}},
            {"event":{"type":"turn/end"}}
          ],
          "native-c": [
            {"event":{"type":"message","role":"assistant","text":"secret-c"}}
          ]
        }"#,
    )
    .expect("frames");
    let index = repository_root().join("adapters/dsh/index.mjs");
    let url = format!("file:///{}", index.to_string_lossy().replace('\\', "/"));
    let wrapper = dir.join("wrapper.mjs");
    std::fs::write(
        &wrapper,
        format!(
            "process.env.HARNESSPORT_DSH_FOLLOW_FIXTURE = {};\nawait import({});\n",
            serde_json::to_string(&frames.display().to_string()).expect("frames path"),
            serde_json::to_string(&url).expect("index url"),
        ),
    )
    .expect("wrapper");
    let manifest = dir.join("manifest.json");
    std::fs::write(
        &manifest,
        r#"{
          "id": "harnessport-dsh-fixture",
          "kind": "engine-adapter",
          "version": "0.1.0",
          "sdk_api": "1",
          "engine": "dsh",
          "entry": ["node", "wrapper.mjs"],
          "permissions": ["session.read", "session.watch", "session.send"]
        }"#,
    )
    .expect("manifest");
    manifest
}

fn session(environment: &str, native: &str) -> SessionRef {
    SessionRef {
        installation: EngineInstallationRef {
            environment_id: EnvironmentId::new(environment).expect("env"),
            engine_id: "dsh".to_string(),
            installation_id: "dsh-install".to_string(),
        },
        native_session_id: native.to_string(),
        project_id: None,
    }
}

fn watch_grant(reference: &SessionRef) -> Grant {
    Grant {
        id: format!("watch-{}", reference.native_session_id),
        permission: "session.watch".to_string(),
        scope: GrantScope {
            environment_id: reference.installation.environment_id.clone(),
            installation_id: Some(reference.installation.installation_id.clone()),
            engine_id: Some("dsh".to_string()),
            session_ref: Some(reference.clone()),
            task_id: None,
        },
        expires_at: SystemTime::now() + Duration::from_secs(300),
    }
}

async fn spawn_api(state: CoreState, state_dir: &std::path::Path) -> (SocketAddr, String) {
    let token = std::fs::read_to_string(state_dir.join("api-token"))
        .expect("token")
        .trim()
        .to_string();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("addr");
    let router = build_router(state);
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (address, token)
}

async fn get(address: SocketAddr, path: &str, token: &str) -> String {
    let mut stream = TcpStream::connect(address).await.expect("connect");
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.expect("write");
    let mut buffer = Vec::new();
    let _ = tokio::time::timeout(Duration::from_millis(800), stream.read_to_end(&mut buffer)).await;
    String::from_utf8_lossy(&buffer).to_string()
}

fn events(response: &str) -> Vec<serde_json::Value> {
    response
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|value| value.get("event_id").is_some())
        .collect()
}

#[tokio::test]
async fn production_watch_ingestion_is_scoped_through_events_api() {
    let dir = unique_dir("watch-ingest");
    // Windows: CoreState сам создаёт защищённый DACL только в доверенном
    // родителе; Unix: заранее 0700.
    #[cfg(windows)]
    let state_dir = {
        let base = std::env::var_os("USERPROFILE")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(".harnessport-r3-tests");
        std::fs::create_dir_all(&base).expect("trusted test root");
        base.join(format!(
            "state-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("время")
                .as_nanos()
        ))
    };
    #[cfg(unix)]
    let state_dir = {
        let state_dir = dir.join("state");
        std::fs::create_dir_all(&state_dir).expect("state dir");
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&state_dir, std::fs::Permissions::from_mode(0o700))
            .expect("state perms");
        state_dir
    };
    let state = CoreState::new(&state_dir).expect("core state");
    let manifest = fixture_manifest(&dir.join("adapter"));
    let a = session("env-dsh", "native-a");
    let b = session("env-dsh", "native-b");
    let c = session("env-other", "native-c");
    let grants = GrantStore::from([watch_grant(&a), watch_grant(&b), watch_grant(&c)]);
    let mut adapter = state
        .start_adapter_from_manifest_path(&manifest)
        .await
        .expect("manifest adapter")
        .with_policy(
            CapabilitySet::from([Capability::supported("session.watch")]),
            grants,
        );

    let a_events = state
        .ingest_watch_events(&mut adapter, &a, 10)
        .await
        .expect("ingest a");
    let b_events = state
        .ingest_watch_events(&mut adapter, &b, 10)
        .await
        .expect("ingest b");
    let c_events = state
        .ingest_watch_events(&mut adapter, &c, 10)
        .await
        .expect("ingest c");
    assert_eq!(a_events.len(), 3);
    assert_eq!(b_events.len(), 2);
    assert_eq!(c_events.len(), 1);

    let (address, token) = spawn_api(state, &state_dir).await;

    let all = events(&get(address, "/v1/events?cursor=0", &token).await);
    assert_eq!(all.len(), 6);
    assert!(
        all.iter()
            .all(|event| event["installation_id"] == "dsh-install")
    );

    let env_dsh = events(
        &get(
            address,
            "/v1/events?cursor=0&environment_id=env-dsh",
            &token,
        )
        .await,
    );
    assert_eq!(env_dsh.len(), 5);
    assert!(
        env_dsh
            .iter()
            .all(|event| event["environment_id"] == "env-dsh")
    );
    let sessions: std::collections::HashSet<_> = env_dsh
        .iter()
        .filter_map(|event| event.pointer("/session_ref/native_session_id"))
        .filter_map(|value| value.as_str())
        .collect();
    assert_eq!(
        sessions,
        std::collections::HashSet::from(["native-a", "native-b"])
    );
    assert!(!sessions.contains("native-c"));

    let env_other = events(
        &get(
            address,
            "/v1/events?cursor=0&environment_id=env-other",
            &token,
        )
        .await,
    );
    assert_eq!(env_other.len(), 1);
    assert_eq!(
        env_other[0]
            .pointer("/session_ref/native_session_id")
            .and_then(|v| v.as_str()),
        Some("native-c")
    );

    let only_a = events(&get(address, "/v1/events?cursor=0&session_id=native-a", &token).await);
    assert_eq!(only_a.len(), 3);
    assert!(only_a.iter().all(|event| {
        event
            .pointer("/session_ref/native_session_id")
            .and_then(|v| v.as_str())
            == Some("native-a")
    }));

    let cross = events(
        &get(
            address,
            "/v1/events?cursor=0&environment_id=env-other&session_id=native-a",
            &token,
        )
        .await,
    );
    assert!(
        cross.is_empty(),
        "сессия a не должна появляться в env-other"
    );

    let unknown = events(
        &get(
            address,
            "/v1/events?cursor=0&installation_id=other-install",
            &token,
        )
        .await,
    );
    assert!(unknown.is_empty());

    // Текст истории не попал в production payload.
    let raw = get(address, "/v1/events?cursor=0", &token).await;
    assert!(!raw.contains("secret-a") && !raw.contains("secret-b") && !raw.contains("secret-c"));

    adapter.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}
