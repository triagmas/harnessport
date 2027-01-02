//! R7 headless integration: one user request per Task, scoped replay, tools,
//! approvals and deny/revoke behavior through the real loopback API.

use harnessport_core::api::{CoreState, WatchBinding, build_router};
use harnessport_core::grants::{Grant, GrantScope, GrantStore};
use harnessport_core::r7_config::BindingEnv;
use harnessport_core::registry::Registry;
use harnessport_protocol::identity::{
    EngineInstallationRef, EnvironmentDescriptor, EnvironmentId, EnvironmentKind, EnvironmentState,
    HostOs, SessionRef,
};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        #[cfg(windows)]
        let base = std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(".harnessport-r7-tests");
        #[cfg(not(windows))]
        let base = std::env::temp_dir();
        let path = base.join(format!(
            "harnessport-r7-api-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .expect("clock")
                .as_nanos(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        #[cfg(windows)]
        {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("tmp parent");
            }
            harnessport_core::win_acl::ensure_secure_dir(&path).expect("secure dir");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::create_dir_all(&path).expect("tmp");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        }
        Self(path)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn session() -> SessionRef {
    SessionRef {
        installation: EngineInstallationRef {
            environment_id: EnvironmentId::new("env-r7").expect("env"),
            engine_id: "r7-fixture".to_string(),
            installation_id: "r7-install".to_string(),
        },
        native_session_id: "ses_r7".to_string(),
        project_id: Some("proj-r7".to_string()),
    }
}

fn dsh_session() -> SessionRef {
    SessionRef {
        installation: EngineInstallationRef {
            environment_id: EnvironmentId::new("env-r7").expect("env"),
            engine_id: "dsh".to_string(),
            installation_id: "dsh-install".to_string(),
        },
        native_session_id: "web-1".to_string(),
        project_id: None,
    }
}

fn environment_scope(permission: &str) -> Grant {
    Grant {
        id: format!("r7-env-{permission}"),
        permission: permission.to_string(),
        scope: GrantScope {
            environment_id: EnvironmentId::new("env-r7").expect("env"),
            installation_id: None,
            engine_id: None,
            session_ref: None,
            task_id: None,
        },
        expires_at: SystemTime::now() + Duration::from_secs(120),
    }
}

fn scope(permission: &str) -> Grant {
    Grant {
        id: format!("r7-{permission}"),
        permission: permission.to_string(),
        scope: GrantScope {
            environment_id: EnvironmentId::new("env-r7").expect("env"),
            installation_id: Some("r7-install".to_string()),
            engine_id: Some("r7-fixture".to_string()),
            session_ref: Some(session()),
            task_id: None,
        },
        expires_at: SystemTime::now() + Duration::from_secs(120),
    }
}

fn manifest(
    dir: &std::path::Path,
    send: bool,
    accepted_only: bool,
    counter: Option<&std::path::Path>,
    bad_send: Option<&str>,
) -> PathBuf {
    manifest_with_env(dir, send, accepted_only, counter, bad_send, &[])
}

fn manifest_with_env(
    dir: &std::path::Path,
    send: bool,
    accepted_only: bool,
    counter: Option<&std::path::Path>,
    bad_send: Option<&str>,
    extra_env: &[(&str, &str)],
) -> PathBuf {
    let fixture =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/r7-adapter.mjs");
    let wrapper = dir.join("mode-wrapper.mjs");
    let counter = counter
        .map(|path| path.display().to_string())
        .unwrap_or_default();
    let mut lines = format!(
        "process.env.R7_FIXTURE_SEND = '{}';\nprocess.env.R7_FIXTURE_ACCEPTED_ONLY = '{}';\nprocess.env.R7_FIXTURE_BAD_SESSION = '{}';\nprocess.env.R7_SEND_COUNTER = {};\n",
        if send { "1" } else { "0" },
        if accepted_only { "1" } else { "0" },
        bad_send.unwrap_or(""),
        serde_json::to_string(&counter).expect("json"),
    );
    for (key, value) in extra_env {
        // JSON-кодируем и ключ, и значение: строки вроде legacy/foreign/
        // malformed/unsupported не должны превращаться в JS-идентификаторы.
        lines.push_str(&format!(
            "process.env[{}] = {};\n",
            serde_json::to_string(key).expect("json"),
            serde_json::to_string(value).expect("json"),
        ));
    }
    lines.push_str(&format!(
        "await import({});\n",
        serde_json::to_string(&format!(
            "file:///{}",
            fixture.display().to_string().replace('\\', "/")
        ))
        .expect("json")
    ));
    std::fs::write(&wrapper, lines).expect("wrapper");
    let entry = serde_json::to_string(&wrapper.display().to_string()).expect("json");
    let path = dir.join("manifest.json");
    std::fs::write(
        &path,
        format!(
            r#"{{"id":"r7-fixture","kind":"engine-adapter","version":"0.1.0","sdk_api":"1","engine":"r7-fixture","entry":["node",{entry}],"permissions":["session.read","history.read","session.send"]}}"#
        ),
    )
    .expect("manifest");
    path
}

#[allow(clippy::too_many_arguments)]
async fn start_custom(
    dir: &std::path::Path,
    grants: GrantStore,
    send: bool,
    accepted_only: bool,
    counter: Option<&std::path::Path>,
    bad_send: Option<&str>,
) -> (SocketAddr, String, Arc<Mutex<Registry>>) {
    start_custom_env(dir, grants, send, accepted_only, counter, bad_send, &[]).await
}

#[allow(clippy::too_many_arguments)]
async fn start_custom_env(
    dir: &std::path::Path,
    grants: GrantStore,
    send: bool,
    accepted_only: bool,
    counter: Option<&std::path::Path>,
    bad_send: Option<&str>,
    extra_env: &[(&str, &str)],
) -> (SocketAddr, String, Arc<Mutex<Registry>>) {
    let (address, token, registry, _server) = start_custom_env_handle(
        dir,
        grants,
        send,
        accepted_only,
        counter,
        bad_send,
        extra_env,
    )
    .await;
    (address, token, registry)
}

#[allow(clippy::too_many_arguments)]
async fn start_custom_env_handle(
    dir: &std::path::Path,
    grants: GrantStore,
    send: bool,
    accepted_only: bool,
    counter: Option<&std::path::Path>,
    bad_send: Option<&str>,
    extra_env: &[(&str, &str)],
) -> (
    SocketAddr,
    String,
    Arc<Mutex<Registry>>,
    tokio::task::JoinHandle<()>,
) {
    let state = CoreState::new(dir).expect("state");
    let binding = WatchBinding {
        manifest: manifest_with_env(dir, send, accepted_only, counter, bad_send, extra_env),
        environment_id: EnvironmentId::new("env-r7").expect("env"),
        installation_id: "r7-install".to_string(),
        engine_id: "r7-fixture".to_string(),
    };
    state.set_watch_binding(Some(binding.clone()));
    state.set_r7_bindings(vec![binding]);
    state.set_r7_environments(vec![EnvironmentDescriptor {
        id: EnvironmentId::new("env-r7").expect("env"),
        host_os: HostOs::Linux,
        kind: EnvironmentKind::WslDistro,
        locator: "fixture://r7".to_string(),
        state: EnvironmentState::Online,
    }]);
    state.set_r7_grants(grants);
    state.set_r7_mcp_server(PathBuf::from(env!("CARGO_BIN_EXE_harnessport-mcp-echo")));
    state.enable_r7_fixture_approvals();
    state.recover_r7_tasks().expect("recover");
    state.discover_r7().await.expect("discovery");
    let registry = state.registry.clone();
    let token = std::fs::read_to_string(dir.join("api-token"))
        .expect("token")
        .trim()
        .to_string();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("addr");
    let router = build_router(state);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (address, token, registry, server)
}

async fn start_with(
    dir: &std::path::Path,
    grants: GrantStore,
    send: bool,
) -> (SocketAddr, String, Arc<Mutex<Registry>>) {
    start_custom(dir, grants, send, false, None, None).await
}

async fn start(dir: &std::path::Path, grants: GrantStore) -> (SocketAddr, String) {
    let (address, token, _) = start_with(dir, grants, true).await;
    (address, token)
}

async fn request(address: SocketAddr, raw: &str) -> String {
    let mut stream = TcpStream::connect(address).await.expect("connect");
    stream.write_all(raw.as_bytes()).await.expect("write");
    let mut buffer = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(8), stream.read_to_end(&mut buffer)).await;
    String::from_utf8_lossy(&buffer).to_string()
}

fn get(path: &str, token: &str) -> String {
    format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    )
}

async fn post(address: SocketAddr, path: &str, token: &str, body: &str) -> String {
    let raw = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    request(address, &raw).await
}

fn body(response: &str) -> &str {
    response
        .split_once("\r\n\r\n")
        .map(|(_, body)| body)
        .unwrap_or("")
}

#[tokio::test]
async fn r7_headless_flow_tasks_events_tools_approvals_and_security() {
    let dir = TempDir::new();
    let grants = GrantStore::from(vec![
        environment_scope("session.read"),
        scope("history.read"),
        scope("session.send"),
        scope("session.read"),
        scope("session.watch"),
        scope("task.read"),
        scope("task.cancel"),
        scope("tool.provide"),
        scope("tool.observe"),
        scope("tool.approve"),
    ]);
    let (address, token) = start(&dir.0, grants).await;
    let task_body = format!(
        r#"{{"session_ref":{},"request_id":"req-1","text":"do one request"}}"#,
        serde_json::to_string(&session()).expect("json")
    );

    let created = post(address, "/v1/tasks", &token, &task_body).await;
    assert!(created.starts_with("HTTP/1.1 202"), "{created}");
    let created_json: serde_json::Value = serde_json::from_str(body(&created)).expect("task json");
    assert_eq!(created_json["state"], "completed");
    assert_eq!(created_json["result"]["sendCount"], 1);
    let task_id = created_json["task"]["task_id"]
        .as_str()
        .expect("task id")
        .to_string();

    // Один requestId = одна задача и один native send; повтор отдаёт запись.
    let duplicate = post(address, "/v1/tasks", &token, &task_body).await;
    assert!(duplicate.starts_with("HTTP/1.1 200"), "{duplicate}");
    let duplicate_json: serde_json::Value = serde_json::from_str(body(&duplicate)).expect("json");
    assert_eq!(
        duplicate_json["result"]["sendCount"], 1,
        "второй send запрещён"
    );
    assert_eq!(
        duplicate_json["task"]["task_id"],
        created_json["task"]["task_id"]
    );

    let single = request(address, &get(&format!("/v1/tasks/{task_id}"), &token)).await;
    assert!(single.starts_with("HTTP/1.1 200"), "{single}");
    assert!(body(&single).contains("\"completed\""), "{single}");

    let events = request(address, &get("/v1/events?cursor=0", &token)).await;
    assert!(events.starts_with("HTTP/1.1 200"), "{events}");
    assert!(
        events.contains(&task_id),
        "scoped replay обязан вернуть task events: {events}"
    );
    assert!(events.contains("\"task\""), "{events}");

    let history = post(
        address,
        "/v1/sessions/history",
        &token,
        &format!(
            r#"{{"session_ref":{}}}"#,
            serde_json::to_string(&session()).expect("json")
        ),
    )
    .await;
    assert!(history.starts_with("HTTP/1.1 200"), "{history}");
    assert!(body(&history).contains("fixture answer"), "{history}");
    assert!(body(&history).contains("\"persisted\":false"), "{history}");

    let attach = post(
        address,
        "/v1/sessions/attach",
        &token,
        &format!(
            r#"{{"session_ref":{}}}"#,
            serde_json::to_string(&session()).expect("json")
        ),
    )
    .await;
    assert!(attach.starts_with("HTTP/1.1 200"), "{attach}");
    let attachment_id =
        serde_json::from_str::<serde_json::Value>(body(&attach)).expect("json")["attachment_id"]
            .as_str()
            .expect("attachment id")
            .to_string();
    let poll = post(
        address,
        &format!("/v1/sessions/{attachment_id}/poll"),
        &token,
        r#"{"max_events":10}"#,
    )
    .await;
    assert!(poll.starts_with("HTTP/1.1 200"), "{poll}");
    assert!(body(&poll).contains("events"), "{poll}");
    let detach = post(
        address,
        &format!("/v1/sessions/{attachment_id}/detach"),
        &token,
        "{}",
    )
    .await;
    assert!(detach.starts_with("HTTP/1.1 200"), "{detach}");

    let tools = request(address, &get("/v1/tools", &token)).await;
    assert!(body(&tools).contains("\"echo\""), "{tools}");
    let provision_body = format!(
        r#"{{"session_ref":{},"tool_id":"echo","ttl_ms":30000}}"#,
        serde_json::to_string(&session()).expect("json")
    );
    let provision = post(address, "/v1/mcp/provisions", &token, &provision_body).await;
    assert!(provision.starts_with("HTTP/1.1 200"), "{provision}");
    let provision_json: serde_json::Value = serde_json::from_str(body(&provision)).expect("json");
    let provision_id = provision_json["id"].as_str().expect("id").to_string();
    assert!(provision_json["tools"]["tools"].is_array());

    let call = post(
        address,
        &format!("/v1/mcp/provisions/{provision_id}/call"),
        &token,
        r#"{"arguments":{"text":"hello-r7"}}"#,
    )
    .await;
    assert!(call.starts_with("HTTP/1.1 200"), "{call}");
    assert!(body(&call).contains("hello-r7"), "{call}");
    assert!(body(&call).contains("mcp-jsonrpc-2"), "{call}");

    let unprovide = post(
        address,
        &format!("/v1/mcp/provisions/{provision_id}/unprovide"),
        &token,
        "{}",
    )
    .await;
    assert!(unprovide.starts_with("HTTP/1.1 200"), "{unprovide}");
    let after = post(
        address,
        &format!("/v1/mcp/provisions/{provision_id}/call"),
        &token,
        r#"{"arguments":{"text":"x"}}"#,
    )
    .await;
    assert!(after.starts_with("HTTP/1.1 404"), "{after}");

    let approval_body = format!(
        r#"{{"kind":"approval","session_ref":{},"action":"bash","options":["allow","deny"]}}"#,
        serde_json::to_string(&session()).expect("json")
    );
    let approval = post(address, "/v1/approvals", &token, &approval_body).await;
    assert!(approval.starts_with("HTTP/1.1 201"), "{approval}");
    let approval_json: serde_json::Value = serde_json::from_str(body(&approval)).expect("json");
    let approval_id = approval_json["item"]["id"]
        .as_str()
        .expect("id")
        .to_string();
    let pending = request(address, &get("/v1/approvals?session_id=ses_r7", &token)).await;
    assert!(pending.contains(&approval_id), "{pending}");
    let resolved = post(
        address,
        &format!("/v1/approvals/{approval_id}/resolve"),
        &token,
        r#"{"decision":"allow"}"#,
    )
    .await;
    assert!(resolved.starts_with("HTTP/1.1 200"), "{resolved}");
    assert!(
        body(&resolved).contains("\"native_applied\":false"),
        "{resolved}"
    );

    let cancel = post(
        address,
        &format!("/v1/tasks/{task_id}/cancel"),
        &token,
        "{}",
    )
    .await;
    assert!(cancel.starts_with("HTTP/1.1 409"), "{cancel}");

    let anonymous = request(address, &get("/v1/tasks", "")).await;
    assert!(anonymous.starts_with("HTTP/1.1 401"), "{anonymous}");
    let meta = request(address, &get("/v1/r7", &token)).await;
    assert!(meta.contains("NOT_VERIFIED"), "{meta}");
    assert!(meta.contains("UNSUPPORTED"), "{meta}");

    let engines = request(address, &get("/v1/engines", &token)).await;
    assert!(engines.starts_with("HTTP/1.1 200"), "{engines}");
    assert!(engines.contains("r7-fixture"), "{engines}");
    let projects = request(address, &get("/v1/projects", &token)).await;
    assert!(projects.contains("proj-r7"), "{projects}");
}

#[tokio::test]
async fn r7_denies_without_grants_and_requires_send_capability() {
    let dir = TempDir::new();
    let (address, token) = start(
        &dir.0,
        GrantStore::from(vec![
            environment_scope("session.read"),
            environment_scope("history.read"),
        ]),
    )
    .await;
    let body = format!(
        r#"{{"session_ref":{},"request_id":"req-denied","text":"x"}}"#,
        serde_json::to_string(&session()).expect("json")
    );
    let denied = post(address, "/v1/tasks", &token, &body).await;
    assert!(denied.starts_with("HTTP/1.1 403"), "{denied}");
    let provision = post(
        address,
        "/v1/mcp/provisions",
        &token,
        &format!(
            r#"{{"session_ref":{},"tool_id":"echo"}}"#,
            serde_json::to_string(&session()).expect("json")
        ),
    )
    .await;
    assert!(provision.starts_with("HTTP/1.1 403"), "{provision}");
    let foreign = format!(
        r#"{{"session_ref":{},"request_id":"req-foreign","text":"x"}}"#,
        serde_json::to_string(&SessionRef {
            native_session_id: "ses_other".to_string(),
            ..session()
        })
        .expect("json")
    );
    let foreign_response = post(address, "/v1/tasks", &token, &foreign).await;
    assert!(
        foreign_response.starts_with("HTTP/1.1 403"),
        "{foreign_response}"
    );
}

#[tokio::test]
async fn r7_unsupported_send_is_failed_not_completed() {
    let dir = TempDir::new();
    let (address, token, _) = start_with(
        &dir.0,
        GrantStore::from(vec![
            environment_scope("session.read"),
            scope("session.send"),
            scope("task.read"),
        ]),
        false,
    )
    .await;
    let task_body = format!(
        r#"{{"session_ref":{},"request_id":"req-no-send","text":"x"}}"#,
        serde_json::to_string(&session()).expect("json")
    );
    let unsupported = post(address, "/v1/tasks", &token, &task_body).await;
    assert!(unsupported.starts_with("HTTP/1.1 501"), "{unsupported}");
    assert!(body(&unsupported).contains("UNSUPPORTED"), "{unsupported}");
    let task_id = serde_json::from_str::<serde_json::Value>(body(&unsupported))
        .expect("json")["task"]["task_id"]
        .as_str()
        .expect("id")
        .to_string();
    let task = request(address, &get(&format!("/v1/tasks/{task_id}"), &token)).await;
    assert!(
        task.contains("failed"),
        "unsupported send не должен выглядеть completed: {task}"
    );
    let model_body = format!(
        r#"{{"session_ref":{},"request_id":"req-model","text":"x","model":"other"}}"#,
        serde_json::to_string(&session()).expect("json")
    );
    let model = post(address, "/v1/tasks", &token, &model_body).await;
    assert!(model.starts_with("HTTP/1.1 501"), "{model}");
}

#[tokio::test]
async fn r7_tasks_are_durable_and_interrupted_state_is_recovered() {
    let dir = TempDir::new();
    let (address, token, registry) = start_with(
        &dir.0,
        GrantStore::from(vec![
            environment_scope("session.read"),
            scope("session.send"),
        ]),
        true,
    )
    .await;
    let task_body = format!(
        r#"{{"session_ref":{},"request_id":"req-durable","text":"persist"}}"#,
        serde_json::to_string(&session()).expect("json")
    );
    let response = post(address, "/v1/tasks", &token, &task_body).await;
    assert!(response.starts_with("HTTP/1.1 202"), "{response}");
    let task_id = serde_json::from_str::<serde_json::Value>(body(&response)).expect("json")["task"]
        ["task_id"]
        .as_str()
        .expect("id")
        .to_string();
    let stored = registry
        .lock()
        .expect("registry")
        .get_r7_task(&task_id)
        .expect("read")
        .expect("task");
    assert_eq!(stored.state, "completed");
    // Имитация рестарта: working-задача не должна выглядеть успешной.
    registry
        .lock()
        .expect("registry")
        .update_r7_task(&task_id, "working", None, None, None, false)
        .expect("update");
    let recovered = registry
        .lock()
        .expect("registry")
        .recover_r7_tasks()
        .expect("recover");
    assert_eq!(recovered, 1);
    let after = registry
        .lock()
        .expect("registry")
        .get_r7_task(&task_id)
        .expect("read")
        .expect("task");
    assert_eq!(after.state, "disconnected");
}

#[tokio::test]
async fn r7_concurrent_duplicate_sends_once_and_changed_payload_conflicts() {
    let dir = TempDir::new();
    let counter = dir.0.join("send-counter.log");
    let (address, token, _) = start_custom(
        &dir.0,
        GrantStore::from(vec![
            environment_scope("session.read"),
            scope("session.send"),
            scope("task.read"),
        ]),
        true,
        false,
        Some(&counter),
        None,
    )
    .await;
    let task_body = format!(
        r#"{{"session_ref":{},"request_id":"req-concurrent","text":"one payload"}}"#,
        serde_json::to_string(&session()).expect("json")
    );
    let (first, second) = tokio::join!(
        post(address, "/v1/tasks", &token, &task_body),
        post(address, "/v1/tasks", &token, &task_body)
    );
    assert!(
        (first.starts_with("HTTP/1.1 202") && second.starts_with("HTTP/1.1 200"))
            || (first.starts_with("HTTP/1.1 200") && second.starts_with("HTTP/1.1 202")),
        "duplicate: {first} / {second}"
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    let sends = std::fs::read_to_string(&counter).unwrap_or_default();
    assert_eq!(
        sends.lines().count(),
        1,
        "native send должен быть ровно один"
    );
    let changed = format!(
        r#"{{"session_ref":{},"request_id":"req-concurrent","text":"changed payload"}}"#,
        serde_json::to_string(&session()).expect("json")
    );
    let conflict = post(address, "/v1/tasks", &token, &changed).await;
    assert!(conflict.starts_with("HTTP/1.1 409"), "{conflict}");
    tokio::time::sleep(Duration::from_millis(100)).await;
    let sends = std::fs::read_to_string(&counter).unwrap_or_default();
    assert_eq!(
        sends.lines().count(),
        1,
        "conflict не должен отправлять повторно"
    );
}

#[tokio::test]
async fn r7_accepted_only_is_unknown_not_completed_and_not_redispatched() {
    let dir = TempDir::new();
    let counter = dir.0.join("send-counter.log");
    let (address, token, _) = start_custom(
        &dir.0,
        GrantStore::from(vec![
            environment_scope("session.read"),
            scope("session.send"),
            scope("task.read"),
        ]),
        true,
        true,
        Some(&counter),
        None,
    )
    .await;
    let task_body = format!(
        r#"{{"session_ref":{},"request_id":"req-accepted","text":"ack only"}}"#,
        serde_json::to_string(&session()).expect("json")
    );
    let response = post(address, "/v1/tasks", &token, &task_body).await;
    assert!(response.starts_with("HTTP/1.1 202"), "{response}");
    let value: serde_json::Value = serde_json::from_str(body(&response)).expect("json");
    assert_eq!(
        value["state"], "unknown",
        "accepted-only без completion path: {response}"
    );
    let duplicate = post(address, "/v1/tasks", &token, &task_body).await;
    assert!(duplicate.starts_with("HTTP/1.1 200"), "{duplicate}");
    let duplicate_value: serde_json::Value = serde_json::from_str(body(&duplicate)).expect("json");
    assert_eq!(duplicate_value["state"], "unknown", "{duplicate}");
    let sends = std::fs::read_to_string(&counter).unwrap_or_default();
    assert_eq!(sends.lines().count(), 1, "повторный send запрещён");
}

#[tokio::test]
async fn r7_accepted_false_is_unknown_not_completed_and_not_redispatched() {
    let dir = TempDir::new();
    let counter = dir.0.join("send-counter.log");
    let (address, token, _) = start_custom_env(
        &dir.0,
        GrantStore::from(vec![
            environment_scope("session.read"),
            scope("session.send"),
            scope("task.read"),
        ]),
        true,
        false,
        Some(&counter),
        None,
        &[("R7_FIXTURE_ACCEPTED_FALSE", "1")],
    )
    .await;
    let task_body = format!(
        r#"{{"session_ref":{},"request_id":"req-not-accepted","text":"rejected upstream"}}"#,
        serde_json::to_string(&session()).expect("json")
    );
    let response = post(address, "/v1/tasks", &token, &task_body).await;
    assert!(response.starts_with("HTTP/1.1 502"), "{response}");
    let value: serde_json::Value = serde_json::from_str(body(&response)).expect("json");
    assert_eq!(
        value["state"], "unknown",
        "accepted:false не completed/accepted: {response}"
    );
    let duplicate = post(address, "/v1/tasks", &token, &task_body).await;
    assert!(duplicate.starts_with("HTTP/1.1 200"), "{duplicate}");
    let duplicate_value: serde_json::Value = serde_json::from_str(body(&duplicate)).expect("json");
    assert_eq!(duplicate_value["state"], "unknown", "{duplicate}");
    let sends = std::fs::read_to_string(&counter).unwrap_or_default();
    assert_eq!(sends.lines().count(), 1, "повторный send запрещён");
}

#[tokio::test]
async fn r7_history_returns_versioned_projected_document() {
    let dir = TempDir::new();
    let (address, token) = start(
        &dir.0,
        GrantStore::from(vec![
            environment_scope("session.read"),
            environment_scope("history.read"),
        ]),
    )
    .await;
    let body_json = format!(
        r#"{{"session_ref":{}}}"#,
        serde_json::to_string(&session()).expect("json")
    );
    let response = post(address, "/v1/sessions/history", &token, &body_json).await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let value: serde_json::Value = serde_json::from_str(body(&response)).expect("json");
    assert_eq!(value["schema"], "harnessport.history.v1", "{value}");
    assert_eq!(
        value["session_ref"],
        serde_json::json!(session()),
        "{value}"
    );
    assert_eq!(value["source"], "r7-fixture", "{value}");
    assert_eq!(value["persisted"], false, "{value}");
    assert_eq!(value["native"], "NOT_VERIFIED", "{value}");
    assert_eq!(value["truncated"], false, "{value}");
    assert_eq!(value["message_count"], 2, "{value}");
    assert_eq!(
        value["messages"],
        serde_json::json!([
            {"message_id": "m1", "role": "user", "text": "fixture question"},
            {"message_id": "m2", "role": "assistant", "text": "fixture answer"}
        ]),
        "{value}"
    );
}

#[tokio::test]
async fn r7_history_projection_is_bounded_and_marks_truncation() {
    let dir = TempDir::new();
    let (address, token, _) = start_custom_env(
        &dir.0,
        GrantStore::from(vec![
            environment_scope("session.read"),
            environment_scope("history.read"),
        ]),
        false,
        false,
        None,
        None,
        &[
            ("R7_FIXTURE_HISTORY_COUNT", "100"),
            ("R7_FIXTURE_HISTORY_TEXT_LEN", "10"),
        ],
    )
    .await;
    let body_json = format!(
        r#"{{"session_ref":{}}}"#,
        serde_json::to_string(&session()).expect("json")
    );
    let response = post(address, "/v1/sessions/history", &token, &body_json).await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let value: serde_json::Value = serde_json::from_str(body(&response)).expect("json");
    let messages = value["messages"].as_array().expect("messages");
    assert_eq!(messages.len(), 64, "проекция ограничена 64 сообщениями");
    assert_eq!(value["message_count"], 64, "{value}");
    assert_eq!(value["truncated"], true, "{value}");
    let total: usize = messages
        .iter()
        .map(|message| message["text"].as_str().expect("text").len())
        .sum();
    assert!(total <= 64 * 1024, "total={total}");
}

#[tokio::test]
async fn r7_history_fails_closed_on_noncanonical_documents() {
    for mode in ["legacy", "foreign", "malformed", "unsupported"] {
        let dir = TempDir::new();
        let trace = dir.0.join(format!("history-{mode}.trace"));
        let trace_text = trace.to_str().expect("trace path").to_string();
        let (address, token, _) = start_custom_env(
            &dir.0,
            GrantStore::from(vec![
                environment_scope("session.read"),
                environment_scope("history.read"),
            ]),
            false,
            false,
            None,
            None,
            &[
                ("R7_FIXTURE_HISTORY_MODE", mode),
                ("R7_FIXTURE_HISTORY_TRACE", &trace_text),
            ],
        )
        .await;
        let body_json = format!(
            r#"{{"session_ref":{}}}"#,
            serde_json::to_string(&session()).expect("json")
        );
        let response = post(address, "/v1/sessions/history", &token, &body_json).await;
        assert!(
            response.starts_with("HTTP/1.1 501"),
            "mode={mode}: {response}"
        );
        assert!(
            !response.contains("fixture question") && !response.contains("fixture answer"),
            "mode={mode}: история утекла: {response}"
        );
        let trace_log = std::fs::read_to_string(&trace)
            .unwrap_or_else(|error| panic!("mode={mode}: trace не создан: {error}"));
        assert!(
            trace_log
                .lines()
                .any(|line| line == format!("start:{mode}")),
            "mode={mode}: fixture не выполнился с нужным режимом: {trace_log}"
        );
        if mode == "unsupported" {
            assert!(
                !trace_log.contains("getHistory:"),
                "mode={mode}: getHistory не должен вызываться при неподдержанной capability: {trace_log}"
            );
        } else {
            assert!(
                trace_log
                    .lines()
                    .any(|line| line == format!("getHistory:{mode}")),
                "mode={mode}: getHistory fixture не выполнился: {trace_log}"
            );
        }
    }
}

#[tokio::test]
async fn r7_dsh_mixed_sdk_web_reports_history_unsupported_not_empty_success() {
    let dir = TempDir::new();
    let manifest = dir.0.join("dsh-manifest.json");
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/r7-dsh-mixed-adapter.mjs");
    std::fs::write(
        &manifest,
        format!(
            r#"{{"id":"harnessport-dsh","kind":"engine-adapter","version":"0.1.0","sdk_api":"1","engine":"dsh","entry":["node",{}],"permissions":["session.read","history.read","session.send"]}}"#,
            serde_json::to_string(&fixture.display().to_string()).expect("json")
        ),
    )
    .expect("manifest");
    let state = CoreState::new(&dir.0).expect("state");
    let binding = WatchBinding {
        manifest,
        environment_id: EnvironmentId::new("env-r7").expect("env"),
        installation_id: "dsh-install".to_string(),
        engine_id: "dsh".to_string(),
    };
    state.set_watch_binding(Some(binding.clone()));
    state.set_r7_bindings(vec![binding]);
    state.set_r7_environments(vec![EnvironmentDescriptor {
        id: EnvironmentId::new("env-r7").expect("env"),
        host_os: HostOs::Linux,
        kind: EnvironmentKind::WslDistro,
        locator: "fixture://r7-dsh".to_string(),
        state: EnvironmentState::Online,
    }]);
    state.set_r7_grants(GrantStore::from(vec![
        environment_scope("session.read"),
        environment_scope("history.read"),
    ]));
    state.set_r7_mcp_server(PathBuf::from(env!("CARGO_BIN_EXE_harnessport-mcp-echo")));
    state.enable_r7_fixture_approvals();
    state.recover_r7_tasks().expect("recover");
    state.discover_r7().await.expect("discovery");
    let token = std::fs::read_to_string(dir.0.join("api-token"))
        .expect("token")
        .trim()
        .to_string();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("addr");
    let router = build_router(state);
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let engines = request(address, &get("/v1/engines", &token)).await;
    assert!(engines.starts_with("HTTP/1.1 200"), "{engines}");
    let engines_json: serde_json::Value = serde_json::from_str(body(&engines)).expect("json");
    let engine = engines_json["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|item| item["engine_id"] == "dsh")
        .expect("dsh engine");
    let history_cap = engine["capabilities"]
        .as_array()
        .expect("capabilities")
        .iter()
        .find(|item| item["name"] == "history.read")
        .expect("history.read capability");
    assert_eq!(
        history_cap["supported"], false,
        "discovered web sessions must not advertise SDK own-process history: {history_cap}"
    );
    assert!(history_cap["limits"].is_null(), "{history_cap}");
    assert_eq!(engine["sessions"][0]["native_session_id"], "web-1");

    let history_body = format!(
        r#"{{"session_ref":{}}}"#,
        serde_json::to_string(&dsh_session()).expect("json")
    );
    let response = post(address, "/v1/sessions/history", &token, &history_body).await;
    assert!(
        response.starts_with("HTTP/1.1 501"),
        "mixed DSH history must be explicit UNSUPPORTED: {response}"
    );
    assert!(body(&response).contains("UNSUPPORTED"), "{response}");
    assert!(
        !body(&response).contains("harnessport.history.v1"),
        "must not return an empty canonical history as success: {response}"
    );
}

#[tokio::test]
async fn r7_task_events_require_task_read_scope() {
    let dir = TempDir::new();
    let (address, token, _) = start_custom(
        &dir.0,
        GrantStore::from(vec![
            environment_scope("session.read"),
            scope("session.send"),
        ]),
        true,
        false,
        None,
        None,
    )
    .await;
    let task_body = format!(
        r#"{{"session_ref":{},"request_id":"req-private","text":"private"}}"#,
        serde_json::to_string(&session()).expect("json")
    );
    let created = post(address, "/v1/tasks", &token, &task_body).await;
    assert!(created.starts_with("HTTP/1.1 202"), "{created}");
    let task_id = serde_json::from_str::<serde_json::Value>(body(&created)).expect("json")["task"]
        ["task_id"]
        .as_str()
        .expect("id")
        .to_string();
    let task = request(address, &get(&format!("/v1/tasks/{task_id}"), &token)).await;
    assert!(task.starts_with("HTTP/1.1 403"), "{task}");
    let unfiltered = request(address, &get("/v1/events?cursor=0", &token)).await;
    assert!(
        !unfiltered.contains(&task_id),
        "unfiltered replay утёк Task: {unfiltered}"
    );
    let filtered = request(
        address,
        &get(&format!("/v1/events?cursor=0&task_id={task_id}"), &token),
    )
    .await;
    assert!(filtered.starts_with("HTTP/1.1 403"), "{filtered}");
}

#[tokio::test]
async fn r7_mcp_grant_expiry_blocks_call_and_schema_is_enforced() {
    let dir = TempDir::new();
    let (address, token) = start(
        &dir.0,
        GrantStore::from(vec![
            environment_scope("session.read"),
            environment_scope("tool.provide"),
        ]),
    )
    .await;
    let provision_body = format!(
        r#"{{"session_ref":{},"tool_id":"echo","ttl_ms":1000}}"#,
        serde_json::to_string(&session()).expect("json")
    );
    let provision = post(address, "/v1/mcp/provisions", &token, &provision_body).await;
    assert!(provision.starts_with("HTTP/1.1 200"), "{provision}");
    let provision_id =
        serde_json::from_str::<serde_json::Value>(body(&provision)).expect("json")["id"]
            .as_str()
            .expect("id")
            .to_string();
    let malformed = post(
        address,
        &format!("/v1/mcp/provisions/{provision_id}/call"),
        &token,
        r#"{"arguments":{"text":"x","extra":1}}"#,
    )
    .await;
    assert!(malformed.starts_with("HTTP/1.1 400"), "{malformed}");
    tokio::time::sleep(Duration::from_millis(1300)).await;
    let expired = post(
        address,
        &format!("/v1/mcp/provisions/{provision_id}/call"),
        &token,
        r#"{"arguments":{"text":"x"}}"#,
    )
    .await;
    assert!(
        expired.starts_with("HTTP/1.1 403") || expired.starts_with("HTTP/1.1 404"),
        "{expired}"
    );
}

#[tokio::test]
async fn r7_recovery_skips_live_owner_and_recovers_dead_owner_after_reopen() {
    let dir = TempDir::new();
    let (address, token, _registry, server) = start_custom_env_handle(
        &dir.0,
        GrantStore::from(vec![
            environment_scope("session.read"),
            scope("session.send"),
            scope("task.read"),
        ]),
        true,
        false,
        None,
        None,
        &[],
    )
    .await;
    let task_body = format!(
        r#"{{"session_ref":{},"request_id":"req-recover","text":"recover"}}"#,
        serde_json::to_string(&session()).expect("json")
    );
    let response = post(address, "/v1/tasks", &token, &task_body).await;
    assert!(response.starts_with("HTTP/1.1 202"), "{response}");
    let task_id = serde_json::from_str::<serde_json::Value>(body(&response)).expect("json")["task"]
        ["task_id"]
        .as_str()
        .expect("id")
        .to_string();
    // Имитируем закрытый процесс-владелец: рабочий state + мёртвый pid.
    let database = dir.0.join("registry.sqlite");
    let connection = rusqlite::Connection::open(&database).expect("sqlite");
    connection
        .execute(
            "UPDATE tasks SET state = 'working' WHERE task_id = ?1",
            rusqlite::params![task_id],
        )
        .expect("task working");
    connection
        .execute(
            "UPDATE r7_task_meta SET owner_pid = 999999 WHERE task_id = ?1",
            rusqlite::params![task_id],
        )
        .expect("owner");
    drop(connection);
    // Закрываем первый Core-процесс: OS-lock освобождается, затем новый
    // Core открывает то же состояние (реальный повторный open).
    server.abort();
    let _ = server.await;
    let reopened = CoreState::new(&dir.0).expect("reopen");
    let recovered = reopened.recover_r7_tasks().expect("recover");
    assert_eq!(recovered, 1);
    let record = reopened
        .registry
        .lock()
        .expect("registry")
        .get_r7_task(&task_id)
        .expect("read")
        .expect("task");
    assert_eq!(record.state, "disconnected");
}

#[tokio::test]
async fn r7_mcp_revoke_removes_handle_and_restore_does_not_revive_it() {
    let dir = TempDir::new();
    let grants = GrantStore::from(vec![
        environment_scope("session.read"),
        environment_scope("tool.provide"),
    ]);
    let state = CoreState::new(&dir.0).expect("state");
    let binding = WatchBinding {
        manifest: manifest(&dir.0, true, false, None, None),
        environment_id: EnvironmentId::new("env-r7").expect("env"),
        installation_id: "r7-install".to_string(),
        engine_id: "r7-fixture".to_string(),
    };
    state.set_watch_binding(Some(binding.clone()));
    state.set_r7_bindings(vec![binding]);
    state.set_r7_environments(vec![EnvironmentDescriptor {
        id: EnvironmentId::new("env-r7").expect("env"),
        host_os: HostOs::Linux,
        kind: EnvironmentKind::WslDistro,
        locator: "fixture://r7".to_string(),
        state: EnvironmentState::Online,
    }]);
    state.set_r7_grants(grants.clone());
    state.set_r7_mcp_server(PathBuf::from(env!("CARGO_BIN_EXE_harnessport-mcp-echo")));
    state.discover_r7().await.expect("discovery");
    let control = state.clone();
    let token = std::fs::read_to_string(dir.0.join("api-token"))
        .expect("token")
        .trim()
        .to_string();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("addr");
    let router = build_router(state);
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let provision_body = format!(
        r#"{{"session_ref":{},"tool_id":"echo","ttl_ms":1000}}"#,
        serde_json::to_string(&session()).expect("json")
    );
    let provision = post(address, "/v1/mcp/provisions", &token, &provision_body).await;
    assert!(provision.starts_with("HTTP/1.1 200"), "{provision}");
    let id = serde_json::from_str::<serde_json::Value>(body(&provision)).expect("json")["id"]
        .as_str()
        .expect("id")
        .to_string();
    control.set_r7_grants(GrantStore::new());
    // Revoke→restore без промежуточного вызова: старый handle не оживает.
    control.set_r7_grants(grants);
    let metadata = request(address, &get(&format!("/v1/mcp/provisions/{id}"), &token)).await;
    assert!(
        metadata.starts_with("HTTP/1.1 403") || metadata.starts_with("HTTP/1.1 404"),
        "GET provision не должен считать старый handle active: {metadata}"
    );
    let restored = post(
        address,
        &format!("/v1/mcp/provisions/{id}/call"),
        &token,
        r#"{"arguments":{"text":"x"}}"#,
    )
    .await;
    assert!(
        restored.starts_with("HTTP/1.1 403") || restored.starts_with("HTTP/1.1 404"),
        "restore не должен оживлять старый handle: {restored}"
    );
}

#[tokio::test]
async fn r7_attachments_have_core_owned_handles_and_free_terminal_slots() {
    let dir = TempDir::new();
    let (address, token, _) = start_with(
        &dir.0,
        GrantStore::from(vec![
            environment_scope("session.read"),
            environment_scope("session.watch"),
        ]),
        true,
    )
    .await;
    let attach_body = format!(
        r#"{{"session_ref":{}}}"#,
        serde_json::to_string(&session()).expect("json")
    );
    let first = post(address, "/v1/sessions/attach", &token, &attach_body).await;
    let second = post(address, "/v1/sessions/attach", &token, &attach_body).await;
    assert!(first.starts_with("HTTP/1.1 200"), "{first}");
    assert!(second.starts_with("HTTP/1.1 200"), "{second}");
    let first_json: serde_json::Value = serde_json::from_str(body(&first)).expect("json");
    let second_json: serde_json::Value = serde_json::from_str(body(&second)).expect("json");
    let first_id = first_json["attachment_id"]
        .as_str()
        .expect("id")
        .to_string();
    let second_id = second_json["attachment_id"]
        .as_str()
        .expect("id")
        .to_string();
    assert_ne!(first_id, second_id, "HTTP handles должны быть уникальны");
    assert_eq!(first_json["native_attachment_id"], "att-1");
    assert_eq!(second_json["native_attachment_id"], "att-1");
    let poll_first = post(
        address,
        &format!("/v1/sessions/{first_id}/poll"),
        &token,
        r#"{"max_events":10}"#,
    )
    .await;
    let poll_second = post(
        address,
        &format!("/v1/sessions/{second_id}/poll"),
        &token,
        r#"{"max_events":10}"#,
    )
    .await;
    assert!(poll_first.starts_with("HTTP/1.1 200"), "{poll_first}");
    assert!(poll_second.starts_with("HTTP/1.1 200"), "{poll_second}");
    // Закрытый terminal поток освобождает слот; повторный attach проходит.
    let drain = post(
        address,
        &format!("/v1/sessions/{first_id}/poll"),
        &token,
        r#"{"max_events":10}"#,
    )
    .await;
    assert!(drain.starts_with("HTTP/1.1 200"), "{drain}");
    assert!(body(&drain).contains("\"closed\":true"), "{drain}");
    let replacement = post(address, "/v1/sessions/attach", &token, &attach_body).await;
    assert!(replacement.starts_with("HTTP/1.1 200"), "{replacement}");
}

#[tokio::test]
async fn r7_attachment_idle_expiry_cleans_process_without_poll() {
    let dir = TempDir::new();
    let mut short = environment_scope("session.watch");
    // Запас на холодный старт adapter-процесса (Windows CI ~1s), чтобы attach
    // успевал пройти до expiry, а reaper затем очистил его без poll.
    short.expires_at = SystemTime::now() + Duration::from_secs(3);
    let (address, token) = start(
        &dir.0,
        GrantStore::from(vec![environment_scope("session.read"), short]),
    )
    .await;
    let attach_body = format!(
        r#"{{"session_ref":{}}}"#,
        serde_json::to_string(&session()).expect("json")
    );
    let attach = post(address, "/v1/sessions/attach", &token, &attach_body).await;
    assert!(attach.starts_with("HTTP/1.1 200"), "{attach}");
    let id =
        serde_json::from_str::<serde_json::Value>(body(&attach)).expect("json")["attachment_id"]
            .as_str()
            .expect("id")
            .to_string();
    tokio::time::sleep(Duration::from_millis(3600)).await;
    let poll = post(
        address,
        &format!("/v1/sessions/{id}/poll"),
        &token,
        r#"{"max_events":10}"#,
    )
    .await;
    // 404 (а не 403) доказывает, что handle уже удалён reaper-ом: 403 выдаёт
    // собственная expiry-проверка poll, то есть без этого различия тест не
    // подтверждал бы cleanup без poll.
    assert!(
        poll.starts_with("HTTP/1.1 404"),
        "attachment должен быть удалён reaper-ом до первого poll: {poll}"
    );
    // Слот освобождён: новый attach при новой (истёкшей) политике не проверяем,
    // но отсутствие BUSY подтверждает cleanup.
    assert!(!poll.contains("лимит active attachments"), "{poll}");
}

#[tokio::test]
async fn r7_duplicate_without_task_read_does_not_replay_stored_result() {
    let dir = TempDir::new();
    let (address, token, _) = start_with(
        &dir.0,
        GrantStore::from(vec![
            environment_scope("session.read"),
            scope("session.send"),
        ]),
        true,
    )
    .await;
    let body = format!(
        r#"{{"session_ref":{},"request_id":"req-no-read","text":"x"}}"#,
        serde_json::to_string(&session()).expect("json")
    );
    let first = post(address, "/v1/tasks", &token, &body).await;
    assert!(first.starts_with("HTTP/1.1 202"), "{first}");
    let second = post(address, "/v1/tasks", &token, &body).await;
    assert!(
        second.starts_with("HTTP/1.1 403"),
        "повтор без task.read не должен отдавать сохранённый результат: {second}"
    );
}

#[tokio::test]
async fn r7_discovery_surfaces_bounded_partial_with_explicit_reason() {
    let dir = TempDir::new();
    let state = CoreState::new(&dir.0).expect("state");
    let binding = WatchBinding {
        manifest: manifest_with_env(
            &dir.0,
            true,
            false,
            None,
            None,
            &[
                ("R7_FIXTURE_LIST_TRUNCATED", "1"),
                ("R7_FIXTURE_LIST_REASON", "max_scan_bytes"),
            ],
        ),
        environment_id: EnvironmentId::new("env-r7").expect("env"),
        installation_id: "r7-install".to_string(),
        engine_id: "r7-fixture".to_string(),
    };
    state.set_watch_binding(Some(binding.clone()));
    state.set_r7_bindings(vec![binding]);
    state.set_r7_environments(vec![EnvironmentDescriptor {
        id: EnvironmentId::new("env-r7").expect("env"),
        host_os: HostOs::Linux,
        kind: EnvironmentKind::WslDistro,
        locator: "fixture://r7".to_string(),
        state: EnvironmentState::Online,
    }]);
    state.set_r7_grants(GrantStore::from(vec![environment_scope("session.read")]));
    state.discover_r7().await.expect("discovery");
    let token = std::fs::read_to_string(dir.0.join("api-token"))
        .expect("token")
        .trim()
        .to_string();
    let address = serve(state.clone()).await;
    let engines = request(address, &get("/v1/engines", &token)).await;
    assert!(engines.starts_with("HTTP/1.1 200"), "{engines}");
    let json: serde_json::Value = serde_json::from_str(body(&engines)).expect("json");
    let engine = &json["items"][0];
    assert_eq!(engine["sessions"].as_array().expect("sessions").len(), 1);
    assert_eq!(engine["truncated"], true);
    assert_eq!(engine["reason"], "max_scan_bytes");
}

#[tokio::test]
async fn r7_discovery_without_grant_does_not_spawn_and_fails_closed() {
    let dir = TempDir::new();
    let state = CoreState::new(&dir.0).expect("state");
    let binding = WatchBinding {
        manifest: manifest(&dir.0, true, false, None, None),
        environment_id: EnvironmentId::new("env-r7").expect("env"),
        installation_id: "r7-install".to_string(),
        engine_id: "r7-fixture".to_string(),
    };
    state.set_r7_bindings(vec![binding]);
    let error = state
        .discover_r7()
        .await
        .expect_err("без grant discovery запрещён");
    assert_eq!(
        error.code,
        harnessport_protocol::errors::ErrorCode::PermissionRequired
    );
}

#[tokio::test]
async fn r7_approval_replay_requires_tool_observe() {
    let dir = TempDir::new();
    let state = CoreState::new(&dir.0).expect("state");
    let binding = WatchBinding {
        manifest: manifest(&dir.0, true, false, None, None),
        environment_id: EnvironmentId::new("env-r7").expect("env"),
        installation_id: "r7-install".to_string(),
        engine_id: "r7-fixture".to_string(),
    };
    state.set_watch_binding(Some(binding.clone()));
    state.set_r7_bindings(vec![binding]);
    state.set_r7_environments(vec![EnvironmentDescriptor {
        id: EnvironmentId::new("env-r7").expect("env"),
        host_os: HostOs::Linux,
        kind: EnvironmentKind::WslDistro,
        locator: "fixture://r7".to_string(),
        state: EnvironmentState::Online,
    }]);
    let seed_grants = GrantStore::from(vec![
        environment_scope("session.read"),
        scope("tool.observe"),
        scope("tool.approve"),
    ]);
    state.set_r7_grants(seed_grants);
    state.enable_r7_fixture_approvals();
    state.discover_r7().await.expect("discovery");
    let control = state.clone();
    let token = std::fs::read_to_string(dir.0.join("api-token"))
        .expect("token")
        .trim()
        .to_string();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("addr");
    let router = build_router(state);
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let seed = post(
        address,
        "/v1/approvals",
        &token,
        &format!(
            r#"{{"kind":"approval","session_ref":{},"action":"fixture","options":["allow","deny"]}}"#,
            serde_json::to_string(&session()).expect("json")
        ),
    )
    .await;
    assert!(seed.starts_with("HTTP/1.1 201"), "{seed}");
    let approval_id = serde_json::from_str::<serde_json::Value>(body(&seed)).expect("json")["item"]
        ["id"]
        .as_str()
        .expect("id")
        .to_string();
    control.set_r7_grants(GrantStore::from(vec![
        environment_scope("session.read"),
        scope("task.read"),
    ]));
    let replay = request(address, &get("/v1/events?cursor=0", &token)).await;
    assert!(replay.starts_with("HTTP/1.1 200"), "{replay}");
    assert!(
        !replay.contains(&approval_id),
        "approval replay без tool.observe утёк: {replay}"
    );
}

#[tokio::test]
async fn r7_task_specific_grants_authorize_read_and_cancel() {
    let dir = TempDir::new();
    let state = CoreState::new(&dir.0).expect("state");
    let binding = WatchBinding {
        manifest: manifest(&dir.0, true, false, None, None),
        environment_id: EnvironmentId::new("env-r7").expect("env"),
        installation_id: "r7-install".to_string(),
        engine_id: "r7-fixture".to_string(),
    };
    state.set_watch_binding(Some(binding.clone()));
    state.set_r7_bindings(vec![binding]);
    state.set_r7_environments(vec![EnvironmentDescriptor {
        id: EnvironmentId::new("env-r7").expect("env"),
        host_os: HostOs::Linux,
        kind: EnvironmentKind::WslDistro,
        locator: "fixture://r7".to_string(),
        state: EnvironmentState::Online,
    }]);
    state.set_r7_grants(GrantStore::from(vec![
        environment_scope("session.read"),
        scope("session.send"),
    ]));
    state.discover_r7().await.expect("discovery");
    let control = state.clone();
    let token = std::fs::read_to_string(dir.0.join("api-token"))
        .expect("token")
        .trim()
        .to_string();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("addr");
    let router = build_router(state);
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let task_body = format!(
        r#"{{"session_ref":{},"request_id":"req-task-scope","text":"x"}}"#,
        serde_json::to_string(&session()).expect("json")
    );
    let created = post(address, "/v1/tasks", &token, &task_body).await;
    assert!(created.starts_with("HTTP/1.1 202"), "{created}");
    let task_id = serde_json::from_str::<serde_json::Value>(body(&created)).expect("json")["task"]
        ["task_id"]
        .as_str()
        .expect("id")
        .to_string();
    let mut read = scope("task.read");
    read.scope.task_id = Some(task_id.clone());
    let mut cancel = scope("task.cancel");
    cancel.scope.task_id = Some(task_id.clone());
    control.set_r7_grants(GrantStore::from(vec![
        environment_scope("session.read"),
        read,
        cancel,
    ]));
    let fetched = request(address, &get(&format!("/v1/tasks/{task_id}"), &token)).await;
    assert!(fetched.starts_with("HTTP/1.1 200"), "{fetched}");
    let cancelled = post(
        address,
        &format!("/v1/tasks/{task_id}/cancel"),
        &token,
        "{}",
    )
    .await;
    assert!(
        cancelled.starts_with("HTTP/1.1 409"),
        "task.cancel task-scope должен пройти permission и дать terminal conflict: {cancelled}"
    );
    control.enable_r7_fixture_approvals();
    let mut observe = scope("tool.observe");
    observe.scope.task_id = Some(task_id.clone());
    let mut approve = scope("tool.approve");
    approve.scope.task_id = Some(task_id.clone());
    control.set_r7_grants(GrantStore::from(vec![
        environment_scope("session.read"),
        read_for(&task_id, "task.read"),
        read_for(&task_id, "task.cancel"),
        observe,
        approve,
    ]));
    let seeded = post(
        address,
        "/v1/approvals",
        &token,
        &format!(
            r#"{{"kind":"approval","session_ref":{},"task_id":"{task_id}","action":"fixture","options":["allow","deny"]}}"#,
            serde_json::to_string(&session()).expect("json")
        ),
    )
    .await;
    assert!(seeded.starts_with("HTTP/1.1 201"), "{seeded}");
    let approval_id =
        serde_json::from_str::<serde_json::Value>(body(&seeded)).expect("json")["item"]["id"]
            .as_str()
            .expect("id")
            .to_string();
    let resolved = post(
        address,
        &format!("/v1/approvals/{approval_id}/resolve"),
        &token,
        r#"{"decision":"allow"}"#,
    )
    .await;
    assert!(resolved.starts_with("HTTP/1.1 200"), "{resolved}");
    let scoped_events = request(
        address,
        &get(&format!("/v1/events?cursor=0&task_id={task_id}"), &token),
    )
    .await;
    assert!(scoped_events.starts_with("HTTP/1.1 200"), "{scoped_events}");
    assert!(
        scoped_events.contains(&approval_id) && scoped_events.contains(&task_id),
        "approval event должен нести task_id и проходить task-scoped tool.observe: {scoped_events}"
    );
    control.set_r7_grants(GrantStore::from(vec![
        environment_scope("session.read"),
        read_for(&task_id, "task.read"),
        read_for(&task_id, "task.cancel"),
    ]));
    let denied_events = request(
        address,
        &get(&format!("/v1/events?cursor=0&task_id={task_id}"), &token),
    )
    .await;
    assert!(
        denied_events.starts_with("HTTP/1.1 403"),
        "без tool.observe approval event не должен отдаваться: {denied_events}"
    );
    let approvals = request(address, &get("/v1/approvals", &token)).await;
    assert!(
        !approvals.contains(&approval_id),
        "list approvals без task-scoped tool.observe утёк: {approvals}"
    );
}

fn read_for(task_id: &str, permission: &str) -> Grant {
    let mut grant = scope(permission);
    grant.scope.task_id = Some(task_id.to_string());
    grant
}

#[tokio::test]
async fn r7_terminal_response_requires_full_matching_session_identity() {
    for mode in ["foreign", "missing"] {
        let dir = TempDir::new();
        let (address, token, _) = start_custom(
            &dir.0,
            GrantStore::from(vec![
                environment_scope("session.read"),
                scope("session.send"),
                scope("task.read"),
            ]),
            true,
            false,
            None,
            Some(mode),
        )
        .await;
        let request_body = format!(
            r#"{{"session_ref":{},"request_id":"req-{mode}","text":"x"}}"#,
            serde_json::to_string(&session()).expect("json")
        );
        let response = post(address, "/v1/tasks", &token, &request_body).await;
        assert!(
            response.starts_with("HTTP/1.1 502"),
            "terminal response mode={mode} должен быть UNKNOWN: {response}"
        );
        let value: serde_json::Value = serde_json::from_str(body(&response)).expect("json");
        assert_eq!(value["state"], "unknown", "mode={mode}: {response}");
        assert!(value["result"].is_null(), "mode={mode}: {response}");
    }
}

fn env_scoped(permission: &str, expires_at: SystemTime) -> Grant {
    let mut grant = environment_scope(permission);
    grant.expires_at = expires_at;
    grant
}

fn discover_state(dir: &std::path::Path, grants: GrantStore, list_delay_ms: u64) -> CoreState {
    let state = CoreState::new(dir).expect("state");
    let binding = WatchBinding {
        manifest: manifest_with_env(
            dir,
            true,
            false,
            None,
            None,
            &[("R7_FIXTURE_LIST_DELAY_MS", &list_delay_ms.to_string())],
        ),
        environment_id: EnvironmentId::new("env-r7").expect("env"),
        installation_id: "r7-install".to_string(),
        engine_id: "r7-fixture".to_string(),
    };
    state.set_r7_bindings(vec![binding]);
    state.set_r7_environments(vec![EnvironmentDescriptor {
        id: EnvironmentId::new("env-r7").expect("env"),
        host_os: HostOs::Linux,
        kind: EnvironmentKind::WslDistro,
        locator: "fixture://r7".to_string(),
        state: EnvironmentState::Online,
    }]);
    state.set_r7_grants(grants);
    state
}

async fn serve(state: CoreState) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("addr");
    let router = build_router(state);
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    address
}

async fn assert_no_unauthorized_discovery(
    state: &CoreState,
    address: SocketAddr,
    token: &str,
    label: &str,
) {
    let sessions = state
        .registry
        .lock()
        .expect("registry")
        .list_sessions()
        .expect("sessions");
    assert!(
        sessions.is_empty(),
        "{label}: отклонённый discovery не должен писать сессии в Registry: {sessions:?}"
    );
    let engines = request(address, &get("/v1/engines", token)).await;
    assert!(
        engines.contains("\"items\":[]"),
        "{label}: discovered не должен публиковать сессии: {engines}"
    );
}

#[tokio::test]
async fn r7_discovery_expiry_during_list_persists_nothing() {
    let dir = TempDir::new();
    let state = discover_state(
        &dir.0,
        GrantStore::from(vec![env_scoped(
            "session.read",
            SystemTime::now() + Duration::from_millis(400),
        )]),
        1200,
    );
    let token = std::fs::read_to_string(dir.0.join("api-token"))
        .expect("token")
        .trim()
        .to_string();
    let address = serve(state.clone()).await;
    let error = state
        .discover_r7()
        .await
        .expect_err("expiry во время listSessions должен запретить discovery");
    assert_eq!(
        error.code,
        harnessport_protocol::errors::ErrorCode::PermissionRequired,
        "{error:?}"
    );
    assert_no_unauthorized_discovery(&state, address, &token, "expiry").await;
}

#[tokio::test]
async fn r7_discovery_revoke_during_list_persists_nothing() {
    let dir = TempDir::new();
    let state = discover_state(
        &dir.0,
        GrantStore::from(vec![
            environment_scope("session.read"),
            environment_scope("history.read"),
        ]),
        800,
    );
    let token = std::fs::read_to_string(dir.0.join("api-token"))
        .expect("token")
        .trim()
        .to_string();
    let address = serve(state.clone()).await;
    let control = state.clone();
    let worker = tokio::spawn(async move { state.discover_r7().await });
    tokio::time::sleep(Duration::from_millis(250)).await;
    control.set_r7_grants(GrantStore::new());
    let error = worker
        .await
        .expect("join")
        .expect_err("revoke во время discovery должен запретить публикацию");
    assert_eq!(
        error.code,
        harnessport_protocol::errors::ErrorCode::PermissionRequired,
        "{error:?}"
    );
    assert_no_unauthorized_discovery(&control, address, &token, "revoke").await;
}

#[tokio::test]
async fn r7_history_snapshot_blocks_delayed_result_after_revoke() {
    let dir = TempDir::new();
    let state = CoreState::new(&dir.0).expect("state");
    let binding = WatchBinding {
        manifest: manifest_with_env(
            &dir.0,
            true,
            false,
            None,
            None,
            &[("R7_FIXTURE_HISTORY_DELAY_MS", "1200")],
        ),
        environment_id: EnvironmentId::new("env-r7").expect("env"),
        installation_id: "r7-install".to_string(),
        engine_id: "r7-fixture".to_string(),
    };
    state.set_watch_binding(Some(binding.clone()));
    state.set_r7_bindings(vec![binding]);
    state.set_r7_environments(vec![EnvironmentDescriptor {
        id: EnvironmentId::new("env-r7").expect("env"),
        host_os: HostOs::Linux,
        kind: EnvironmentKind::WslDistro,
        locator: "fixture://r7".to_string(),
        state: EnvironmentState::Online,
    }]);
    state.set_r7_grants(GrantStore::from(vec![
        environment_scope("session.read"),
        environment_scope("history.read"),
        scope("session.read"),
        scope("history.read"),
    ]));
    state.discover_r7().await.expect("discovery");
    let token = std::fs::read_to_string(dir.0.join("api-token"))
        .expect("token")
        .trim()
        .to_string();
    let address = serve(state.clone()).await;
    let control = state.clone();
    let history_body = format!(
        r#"{{"session_ref":{}}}"#,
        serde_json::to_string(&session()).expect("json")
    );
    let worker =
        tokio::spawn(
            async move { post(address, "/v1/sessions/history", &token, &history_body).await },
        );
    tokio::time::sleep(Duration::from_millis(300)).await;
    control.set_r7_grants(GrantStore::new());
    let response = worker.await.expect("history join");
    assert!(
        response.starts_with("HTTP/1.1 403"),
        "отозванный snapshot не должен отдавать историю: {response}"
    );
    assert!(
        !response.contains("fixture question"),
        "сообщения истории утекли после revoke: {response}"
    );
    assert!(
        response.contains("истёк во время history"),
        "403 должен приходить из post-IPC snapshot-проверки: {response}"
    );
}

fn installation_binding(
    dir: &std::path::Path,
    installation: &str,
    session_id: &str,
    list_delay_ms: u64,
) -> WatchBinding {
    let manifest_dir = dir.join(installation);
    std::fs::create_dir_all(&manifest_dir).expect("manifest dir");
    WatchBinding {
        manifest: manifest_with_env(
            &manifest_dir,
            true,
            false,
            None,
            None,
            &[
                // manifest_with_env JSON-кодирует значения extra_env; сюда
                // передаём сырые строки, иначе в env попадут кавычки.
                ("R7_FIXTURE_INSTALLATION", installation),
                ("R7_FIXTURE_SESSION", session_id),
                ("R7_FIXTURE_LIST_DELAY_MS", &list_delay_ms.to_string()),
            ],
        ),
        environment_id: EnvironmentId::new("env-r7").expect("env"),
        installation_id: installation.to_string(),
        engine_id: "r7-fixture".to_string(),
    }
}

fn discovery_env(state: &CoreState, bindings: Vec<WatchBinding>) {
    state.set_r7_bindings(bindings);
    state.set_r7_environments(vec![EnvironmentDescriptor {
        id: EnvironmentId::new("env-r7").expect("env"),
        host_os: HostOs::Linux,
        kind: EnvironmentKind::WslDistro,
        locator: "fixture://r7".to_string(),
        state: EnvironmentState::Online,
    }]);
}

#[tokio::test]
async fn r7_discovery_two_installations_in_one_environment_are_distinct() {
    let dir = TempDir::new();
    let state = CoreState::new(&dir.0).expect("state");
    discovery_env(
        &state,
        vec![
            installation_binding(&dir.0, "inst-a", "ses-a", 0),
            installation_binding(&dir.0, "inst-b", "ses-b", 0),
        ],
    );
    state.set_r7_grants(GrantStore::from(vec![
        environment_scope("session.read"),
        environment_scope("history.read"),
    ]));
    state.discover_r7().await.expect("discovery");
    let token = std::fs::read_to_string(dir.0.join("api-token"))
        .expect("token")
        .trim()
        .to_string();
    let address = serve(state.clone()).await;
    let engines = request(address, &get("/v1/engines", &token)).await;
    assert!(engines.starts_with("HTTP/1.1 200"), "{engines}");
    let value: serde_json::Value = serde_json::from_str(body(&engines)).expect("json");
    let items = value["items"].as_array().expect("items");
    assert_eq!(
        items.len(),
        2,
        "две независимые установки одного окружения должны попасть в engines: {engines}"
    );
    for (installation, session_id) in [("inst-a", "ses-a"), ("inst-b", "ses-b")] {
        let engine = items
            .iter()
            .find(|item| item["installation_id"] == installation)
            .unwrap_or_else(|| panic!("установка {installation} отсутствует: {engines}"));
        assert_eq!(
            engine["sessions"][0]["installation"]["installation_id"], installation,
            "{engines}"
        );
        assert_eq!(
            engine["sessions"][0]["native_session_id"], session_id,
            "{engines}"
        );
    }
    let stored = state
        .registry
        .lock()
        .expect("registry")
        .list_sessions()
        .expect("sessions");
    assert_eq!(stored.len(), 2, "{stored:?}");
    let installations: Vec<&str> = stored
        .iter()
        .map(|record| record.session.installation.installation_id.as_str())
        .collect();
    assert!(installations.contains(&"inst-a") && installations.contains(&"inst-b"));
}

#[tokio::test]
async fn r7_discovery_replaced_binding_is_rejected_without_publication() {
    let dir = TempDir::new();
    let state = CoreState::new(&dir.0).expect("state");
    let original = installation_binding(&dir.0, "inst-a", "ses-a", 900);
    discovery_env(&state, vec![original]);
    state.set_r7_grants(GrantStore::from(vec![
        environment_scope("session.read"),
        environment_scope("history.read"),
    ]));
    let token = std::fs::read_to_string(dir.0.join("api-token"))
        .expect("token")
        .trim()
        .to_string();
    let address = serve(state.clone()).await;
    let control = state.clone();
    let worker = tokio::spawn(async move { state.discover_r7().await });
    tokio::time::sleep(Duration::from_millis(250)).await;
    control.set_r7_bindings(vec![installation_binding(&dir.0, "inst-b", "ses-b", 0)]);
    let error = worker
        .await
        .expect("join")
        .expect_err("замена binding во время discovery должна отклонять результат");
    assert_eq!(
        error.code,
        harnessport_protocol::errors::ErrorCode::PermissionRequired,
        "{error:?}"
    );
    assert_no_unauthorized_discovery(&control, address, &token, "replaced-binding").await;
}

#[tokio::test]
async fn r7_history_requires_explicit_history_read_not_broad_session_read() {
    let dir = TempDir::new();
    let (address, token) = start(
        &dir.0,
        GrantStore::from(vec![
            environment_scope("session.read"),
            scope("session.read"),
        ]),
    )
    .await;
    let body_json = format!(
        r#"{{"session_ref":{}}}"#,
        serde_json::to_string(&session()).expect("json")
    );
    let response = post(address, "/v1/sessions/history", &token, &body_json).await;
    assert!(
        response.starts_with("HTTP/1.1 403"),
        "history без history.read обязан быть 403: {response}"
    );
    assert!(
        body(&response).contains("history.read"),
        "отказ должен объяснять требуемый grant history.read: {response}"
    );
    assert!(
        !body(&response).contains("fixture answer")
            && !body(&response).contains("fixture question"),
        "история не должна утекать при отказе: {response}"
    );
}

#[tokio::test]
async fn r7_post_dispatch_failure_is_not_failed_and_duplicate_is_idempotent() {
    for (mode, expected) in [("disconnect", "disconnected"), ("malformed", "unknown")] {
        let dir = TempDir::new();
        let counter = dir.0.join(format!("send-counter-{mode}"));
        let (address, token, _) = start_custom_env(
            &dir.0,
            GrantStore::from(vec![
                environment_scope("session.read"),
                scope("session.send"),
                scope("task.read"),
            ]),
            true,
            false,
            Some(&counter),
            None,
            &[("R7_FIXTURE_SEND_MODE", mode)],
        )
        .await;
        let task_body = format!(
            r#"{{"session_ref":{},"request_id":"req-post-{mode}","text":"post-dispatch ambiguity"}}"#,
            serde_json::to_string(&session()).expect("json")
        );
        let first = post(address, "/v1/tasks", &token, &task_body).await;
        assert!(
            first.starts_with("HTTP/1.1 202") || first.starts_with("HTTP/1.1 502"),
            "mode={mode}: {first}"
        );
        let value: serde_json::Value = serde_json::from_str(body(&first)).expect("json");
        assert_eq!(
            value["state"], expected,
            "mode={mode}: после фактической отправки нельзя объявлять failed: {first}"
        );
        let task_id = value["task"]["task_id"]
            .as_str()
            .expect("task id")
            .to_string();
        let trace = std::fs::read_to_string(&counter).expect("counter");
        assert_eq!(
            trace.lines().filter(|line| *line == "send").count(),
            1,
            "mode={mode}: fixture send должен выполниться ровно один раз"
        );

        let duplicate = post(address, "/v1/tasks", &token, &task_body).await;
        assert!(
            duplicate.starts_with("HTTP/1.1 200"),
            "mode={mode}: повтор обязан вернуть durable запись: {duplicate}"
        );
        let duplicate_value: serde_json::Value =
            serde_json::from_str(body(&duplicate)).expect("json");
        assert_eq!(duplicate_value["task"]["task_id"], task_id, "mode={mode}");
        assert_eq!(duplicate_value["state"], expected, "mode={mode}");
        let trace_after = std::fs::read_to_string(&counter).expect("counter");
        assert_eq!(
            trace_after.lines().filter(|line| *line == "send").count(),
            1,
            "mode={mode}: duplicate не должен повторять send"
        );
    }
}

#[tokio::test]
async fn malformed_and_nested_ipc_responses_become_typed_unavailable_not_crash() {
    for mode in ["malformed", "nested"] {
        let dir = TempDir::new();
        let (address, token, _) = start_custom_env(
            &dir.0,
            GrantStore::from(vec![environment_scope("session.read"), scope("task.read")]),
            true,
            false,
            None,
            None,
            &[("R7_FIXTURE_DETECT_MODE", mode)],
        )
        .await;
        let engines = request(address, &get("/v1/engines", &token)).await;
        assert!(
            engines.starts_with("HTTP/1.1 200"),
            "mode={mode}: {engines}"
        );
        let parsed: serde_json::Value = serde_json::from_str(body(&engines)).expect("engines json");
        let items = parsed["items"].as_array().expect("items");
        assert_eq!(items.len(), 1, "mode={mode}: {parsed}");
        assert_eq!(items[0]["status"], "unavailable", "mode={mode}: {parsed}");
        assert_eq!(
            items[0]["error"]["code"], "ENGINE_ERROR",
            "mode={mode}: ошибка парсинга должна быть typed: {parsed}"
        );
        assert_eq!(
            items[0]["sessions"].as_array().map(Vec::len),
            Some(0),
            "mode={mode}: частичных сессий быть не должно: {parsed}"
        );
        assert!(
            !body(&engines).contains("recursion") && !body(&engines).contains("broken-json"),
            "mode={mode}: сырой парсер/пейлоад не утекает: {engines}"
        );
        // Core продолжает обслуживать API после битого IPC-ответа адаптера.
        let health = request(address, &get("/v1/health", &token)).await;
        assert!(health.starts_with("HTTP/1.1 200"), "mode={mode}: {health}");
        assert!(health.contains("ok"), "mode={mode}: {health}");
    }
}

#[tokio::test]
async fn r7_dropped_http_client_does_not_leave_task_working() {
    let dir = TempDir::new();
    let counter = dir.0.join("send-counter");
    let grants = GrantStore::from(vec![
        environment_scope("session.read"),
        scope("session.send"),
        scope("task.read"),
        scope("task.cancel"),
    ]);
    let (address, token, _) = start_custom_env(
        &dir.0,
        grants,
        true,
        false,
        Some(&counter),
        None,
        &[("R7_FIXTURE_DELAY_MS", "700")],
    )
    .await;
    let task_body = format!(
        r#"{{"session_ref":{},"request_id":"req-client-drop","text":"must finish once"}}"#,
        serde_json::to_string(&session()).expect("json")
    );
    let raw = format!(
        "POST /v1/tasks HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{task_body}",
        task_body.len()
    );
    let mut stream = TcpStream::connect(address).await.expect("connect");
    stream.write_all(raw.as_bytes()).await.expect("write");
    stream.flush().await.expect("flush");
    // Даём Core durable claim и начало fixture send, затем обрываем HTTP.
    tokio::time::sleep(Duration::from_millis(180)).await;
    drop(stream);
    // Ждём дольше задержки fixture; handler не должен навечно оставить working.
    tokio::time::sleep(Duration::from_millis(1000)).await;

    let listed = request(address, &get("/v1/tasks", &token)).await;
    assert!(listed.starts_with("HTTP/1.1 200"), "{listed}");
    let json: serde_json::Value = serde_json::from_str(body(&listed)).expect("json");
    let task = json["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|item| item["task"]["request_id"] == "req-client-drop")
        .expect("task after dropped client");
    let state = task["state"].as_str().expect("state");
    assert!(
        ["completed", "unknown", "disconnected", "failed"].contains(&state),
        "задача не должна остаться working после обрыва клиента: {task}"
    );
    assert_ne!(
        state, "failed",
        "fixture send был принят: нельзя объявлять failed"
    );
    let sends = std::fs::read_to_string(&counter).unwrap_or_default();
    assert_eq!(
        sends.lines().count(),
        1,
        "send должен быть выполнен ровно один раз"
    );
}

#[tokio::test]
async fn r7_stalled_send_transport_finishes_unknown_not_working() {
    let dir = TempDir::new();
    let counter = dir.0.join("stall-counter");
    let grants = GrantStore::from(vec![
        environment_scope("session.read"),
        scope("session.send"),
        scope("task.read"),
        scope("task.cancel"),
    ]);
    // Fixture принимает send и зависает дольше bounded adapter call timeout:
    // задача обязана получить unknown по deadline, а не остаться working.
    let (address, token, _) = start_custom_env(
        &dir.0,
        grants,
        true,
        false,
        Some(&counter),
        None,
        &[("R7_FIXTURE_DELAY_MS", "20000")],
    )
    .await;
    let task_body = format!(
        r#"{{"session_ref":{},"request_id":"req-stalled","text":"stall"}}"#,
        serde_json::to_string(&session()).expect("json")
    );
    let started = std::time::Instant::now();
    let raw = format!(
        "POST /v1/tasks HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{task_body}",
        task_body.len()
    );
    let mut stream = TcpStream::connect(address).await.expect("connect");
    stream.write_all(raw.as_bytes()).await.expect("write");
    stream.flush().await.expect("flush");
    // Не ждём HTTP-ответ дольше 8с: транспорт обязан завершиться по своему
    // bounded deadline (10с), а задача — получить unknown, не working.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let mut task_state = String::new();
    for _ in 0..40 {
        let listed = request(address, &get("/v1/tasks", &token)).await;
        assert!(listed.starts_with("HTTP/1.1 200"), "{listed}");
        let json: serde_json::Value = serde_json::from_str(body(&listed)).expect("json");
        if let Some(task) = json["items"]
            .as_array()
            .expect("items")
            .iter()
            .find(|item| item["task"]["request_id"] == "req-stalled")
        {
            task_state = task["state"].as_str().unwrap_or("").to_string();
            if task_state != "working" && task_state != "accepted" {
                break;
            }
        }
        if started.elapsed() > Duration::from_secs(13) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    assert!(
        ["unknown", "disconnected"].contains(&task_state.as_str()),
        "зависший send после dispatch должен стать unknown/disconnected, не working/failed: {task_state:?} elapsed={:?}",
        started.elapsed()
    );
    let sends = std::fs::read_to_string(&counter).unwrap_or_default();
    assert_eq!(sends.lines().count(), 1, "ровно один send");
    // Повтор с тем же request_id не отправляет prompt повторно.
    let raw_repeat = format!(
        "POST /v1/tasks HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{task_body}",
        task_body.len()
    );
    let repeat = request(address, &raw_repeat).await;
    assert!(
        repeat.starts_with("HTTP/1.1 200"),
        "repeat response: {repeat}"
    );
    let sends = std::fs::read_to_string(&counter).unwrap_or_default();
    assert_eq!(
        sends.lines().count(),
        1,
        "повтор не должен делать второй send"
    );
}

#[tokio::test]
async fn r7_remote_mcp_provisioning_rejected_before_any_side_effect() {
    use harnessport_core::remote::{
        R8bConfig, ReconnectFile, RemoteAdapterBinding, RemoteHostConfig,
    };
    let dir = TempDir::new();
    let state = CoreState::new(&dir.0).expect("state");
    let remote_env = EnvironmentId::new("env-remote").expect("env");
    let remote_session = SessionRef {
        installation: EngineInstallationRef {
            environment_id: remote_env.clone(),
            engine_id: "remote-engine".to_string(),
            installation_id: "remote-install".to_string(),
        },
        native_session_id: "native-1".to_string(),
        project_id: None,
    };
    let watch_binding = WatchBinding {
        manifest: PathBuf::from("r8b://prod/adapter-1"),
        environment_id: remote_env.clone(),
        installation_id: "remote-install".to_string(),
        engine_id: "remote-engine".to_string(),
    };
    let host = RemoteHostConfig {
        id: "prod".to_string(),
        environment_id: remote_env.clone(),
        host_os: HostOs::Linux,
        ssh_program: PathBuf::from("/nonexistent/ssh"),
        ssh_config: None,
        known_hosts: PathBuf::from("/nonexistent/known_hosts"),
        host_key_fingerprint: "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".to_string(),
        hostname: "host.example".to_string(),
        port: 22,
        user: "deploy".to_string(),
        identity_file: PathBuf::from("/nonexistent/id"),
        remote_connector: "/opt/harnessport/connector".to_string(),
        remote_config: "/etc/harnessport/remote.json".to_string(),
        expected_connector_id: "connector-1".to_string(),
        auto_connect: false,
        reconnect: ReconnectFile {
            enabled: false,
            max_attempts: 0,
            base_ms: 1,
            max_ms: 1,
        },
        connect_timeout_ms: 1000,
    };
    let config = R8bConfig {
        generation: 1,
        hosts: vec![host],
        bindings: vec![RemoteAdapterBinding {
            host_id: "prod".to_string(),
            adapter_id: "adapter-1".to_string(),
            installation_id: "remote-install".to_string(),
            engine_id: "remote-engine".to_string(),
            environment_id: remote_env.clone(),
            watch_binding: watch_binding.clone(),
        }],
        grants: GrantStore::from(vec![Grant {
            id: "r8b-tool-provide".to_string(),
            permission: "tool.provide".to_string(),
            scope: GrantScope {
                environment_id: remote_env.clone(),
                installation_id: Some("remote-install".to_string()),
                engine_id: Some("remote-engine".to_string()),
                session_ref: Some(remote_session.clone()),
                task_id: None,
            },
            expires_at: SystemTime::now() + Duration::from_secs(120),
        }]),
        container_grants: Vec::new(),
    };
    state.set_r8b_config(config).expect("r8b config");
    // Даже с настроенным MCP executable remote scope обязан быть отклонён до
    // discovery/spawn/резервирования слота. Путь заведомо не существует: любая
    // попытка spawn дала бы ENGINE_ERROR 502, а не REMOTE_UNSUPPORTED 501.
    state.set_r7_mcp_server(PathBuf::from("/nonexistent/should-never-spawn-mcp"));
    state.set_r7_bindings(vec![watch_binding]);
    let token = std::fs::read_to_string(dir.0.join("api-token"))
        .expect("token")
        .trim()
        .to_string();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("addr");
    let router = build_router(state);
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let request_body = format!(
        r#"{{"session_ref":{},"tool_id":"echo","ttl_ms":60000}}"#,
        serde_json::to_string(&remote_session).expect("json")
    );
    let response = post(address, "/v1/mcp/provisions", &token, &request_body).await;
    assert!(
        response.starts_with("HTTP/1.1 501"),
        "remote MCP scope обязан вернуть REMOTE_UNSUPPORTED без spawn: {response}"
    );
    assert!(
        response.contains("REMOTE_UNSUPPORTED"),
        "ожидался typed RemoteUnsupported: {response}"
    );
    let listed = request(address, &get("/v1/mcp/provisions", &token)).await;
    assert!(listed.starts_with("HTTP/1.1 200"), "{listed}");
    let listed: serde_json::Value = serde_json::from_str(body(&listed)).expect("json");
    assert_eq!(
        listed["items"].as_array().expect("items").len(),
        0,
        "отклонённый remote provision не должен оставлять handle: {listed}"
    );
}

fn env_descriptor(id: &str) -> EnvironmentDescriptor {
    EnvironmentDescriptor {
        id: EnvironmentId::new(id).expect("env"),
        host_os: HostOs::Linux,
        kind: EnvironmentKind::WslDistro,
        locator: format!("fixture://{id}"),
        state: EnvironmentState::Online,
    }
}

fn dsh_binding(manifest: PathBuf) -> WatchBinding {
    WatchBinding {
        manifest,
        environment_id: EnvironmentId::new("env-r7").expect("env"),
        installation_id: "dsh-install".to_string(),
        engine_id: "dsh".to_string(),
    }
}

fn dsh_binding_env(
    binding: &WatchBinding,
    root: &std::path::Path,
    frames: &str,
    counter: &std::path::Path,
    mode: &str,
    launch_trace: &std::path::Path,
    transports: Option<&str>,
) -> BindingEnv {
    let frames_path = root.join("frames.json");
    std::fs::write(&frames_path, frames).expect("frames");
    let mut env = BTreeMap::new();
    env.insert(
        "HARNESSPORT_DSH_BIN".to_string(),
        root.join("missing-dsh-bin").display().to_string(),
    );
    env.insert(
        "HARNESSPORT_DSH_FOLLOW_FIXTURE".to_string(),
        frames_path.display().to_string(),
    );
    env.insert("HARNESSPORT_DSH_GW_KEY".to_string(), "adapter".to_string());
    env.insert(
        "HARNESSPORT_DSH_FIXTURE_PROMPT_COUNTER".to_string(),
        counter.display().to_string(),
    );
    if !mode.is_empty() {
        env.insert(
            "HARNESSPORT_DSH_FIXTURE_PROMPT_MODE".to_string(),
            mode.to_string(),
        );
    }
    env.insert(
        "HARNESSPORT_DSH_FIXTURE_LAUNCH_TRACE".to_string(),
        launch_trace.display().to_string(),
    );
    if let Some(value) = transports {
        env.insert(
            "HARNESSPORT_DSH_FIXTURE_TRANSPORTS".to_string(),
            value.to_string(),
        );
    }
    BindingEnv {
        binding: binding.clone(),
        env,
    }
}

fn dsh_grants() -> GrantStore {
    GrantStore::from(vec![
        Grant {
            id: "dsh-read-env".to_string(),
            permission: "session.read".to_string(),
            scope: GrantScope {
                environment_id: EnvironmentId::new("env-r7").expect("env"),
                installation_id: None,
                engine_id: None,
                session_ref: None,
                task_id: None,
            },
            expires_at: SystemTime::now() + Duration::from_secs(120),
        },
        Grant {
            id: "dsh-send".to_string(),
            permission: "session.send".to_string(),
            scope: GrantScope {
                environment_id: EnvironmentId::new("env-r7").expect("env"),
                installation_id: Some("dsh-install".to_string()),
                engine_id: Some("dsh".to_string()),
                session_ref: Some(dsh_session()),
                task_id: None,
            },
            expires_at: SystemTime::now() + Duration::from_secs(120),
        },
        Grant {
            id: "dsh-task-read".to_string(),
            permission: "task.read".to_string(),
            scope: GrantScope {
                environment_id: EnvironmentId::new("env-r7").expect("env"),
                installation_id: Some("dsh-install".to_string()),
                engine_id: Some("dsh".to_string()),
                session_ref: Some(dsh_session()),
                task_id: None,
            },
            expires_at: SystemTime::now() + Duration::from_secs(120),
        },
    ])
}

async fn start_dsh_state(
    dir: &std::path::Path,
    grants: GrantStore,
    env: BindingEnv,
) -> (CoreState, WatchBinding, String) {
    let manifest =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../adapters/dsh/manifest.json");
    assert!(manifest.is_file(), "shipped DSH manifest missing");
    let binding = dsh_binding(manifest);
    let state = CoreState::new(dir).expect("state");
    state.set_watch_binding(Some(binding.clone()));
    state.set_r7_bindings(vec![binding.clone()]);
    state.set_r7_binding_envs(vec![env]);
    state.set_r7_environments(vec![env_descriptor("env-r7")]);
    state.set_r7_grants(grants);
    state.set_r7_mcp_server(PathBuf::from(env!("CARGO_BIN_EXE_harnessport-mcp-echo")));
    state.recover_r7_tasks().expect("recover");
    let token = std::fs::read_to_string(dir.join("api-token"))
        .expect("token")
        .trim()
        .to_string();
    (state, binding, token)
}

#[tokio::test]
async fn r7_two_installations_do_not_broaden_each_others_grants() {
    let dir = TempDir::new();
    let state = CoreState::new(&dir.0).expect("state");
    let trace_a = dir.0.join("launch-a.log");
    let trace_b = dir.0.join("launch-b.log");
    let manifest_a = installation_binding(&dir.0, "inst-a", "ses-a", 0);
    let manifest_b = {
        let manifest_dir = dir.0.join("inst-b");
        std::fs::create_dir_all(&manifest_dir).expect("manifest dir");
        WatchBinding {
            manifest: manifest_with_env(
                &manifest_dir,
                true,
                false,
                None,
                None,
                &[
                    ("R7_FIXTURE_INSTALLATION", "inst-b"),
                    ("R7_FIXTURE_SESSION", "ses-b"),
                    ("R7_FIXTURE_LAUNCH_TRACE", &trace_b.display().to_string()),
                ],
            ),
            environment_id: EnvironmentId::new("env-r7").expect("env"),
            installation_id: "inst-b".to_string(),
            engine_id: "r7-fixture".to_string(),
        }
    };
    let manifest_a = WatchBinding {
        manifest: manifest_with_env(
            &dir.0.join("inst-a"),
            true,
            false,
            None,
            None,
            &[
                ("R7_FIXTURE_INSTALLATION", "inst-a"),
                ("R7_FIXTURE_SESSION", "ses-a"),
                ("R7_FIXTURE_LAUNCH_TRACE", &trace_a.display().to_string()),
            ],
        ),
        ..manifest_a
    };
    discovery_env(&state, vec![manifest_a, manifest_b]);
    state.set_r7_grants(GrantStore::from(vec![Grant {
        id: "r7-read-inst-a".to_string(),
        permission: "session.read".to_string(),
        scope: GrantScope {
            environment_id: EnvironmentId::new("env-r7").expect("env"),
            installation_id: Some("inst-a".to_string()),
            engine_id: Some("r7-fixture".to_string()),
            session_ref: None,
            task_id: None,
        },
        expires_at: SystemTime::now() + Duration::from_secs(120),
    }]));
    state
        .discover_r7()
        .await
        .expect("discovery with one denied installation");
    let trace = std::fs::read_to_string(&trace_a).unwrap_or_default();
    assert!(
        trace.lines().count() >= 1,
        "допущенная установка должна запускать адаптер: {trace:?}"
    );
    assert!(
        !trace_b.exists(),
        "отказанная установка не должна запускаться"
    );
    let stored = state
        .registry
        .lock()
        .expect("registry")
        .list_sessions()
        .expect("sessions");
    assert_eq!(stored.len(), 1, "{stored:?}");
    assert_eq!(stored[0].session.installation.installation_id, "inst-a");
    assert_eq!(stored[0].session.native_session_id, "ses-a");
    let token = std::fs::read_to_string(dir.0.join("api-token"))
        .expect("token")
        .trim()
        .to_string();
    let address = serve(state).await;
    let engines = request(address, &get("/v1/engines", &token)).await;
    assert!(engines.starts_with("HTTP/1.1 200"), "{engines}");
    let json: serde_json::Value = serde_json::from_str(body(&engines)).expect("json");
    let items = json["items"].as_array().expect("items");
    let a = items
        .iter()
        .find(|item| item["installation_id"] == "inst-a")
        .expect("inst-a present");
    assert_eq!(a["status"], "available");
    let b = items
        .iter()
        .find(|item| item["installation_id"] == "inst-b")
        .expect("denied install must still be reported unavailable");
    assert_eq!(b["status"], "unavailable", "{b}");
    assert_eq!(b["sessions"], serde_json::json!([]), "{b}");
    assert_eq!(b["error"]["code"], "PERMISSION_REQUIRED", "{b}");
    assert!(!engines.contains("ses-b"), "{engines}");
}

#[tokio::test]
async fn r7_missing_manifest_is_unavailable_without_aborting_other_installations() {
    let dir = TempDir::new();
    let state = CoreState::new(&dir.0).expect("state");
    let trace_a = dir.0.join("launch-a.log");
    std::fs::create_dir_all(dir.0.join("inst-a")).expect("manifest dir");
    let manifest_a = WatchBinding {
        manifest: manifest_with_env(
            &dir.0.join("inst-a"),
            true,
            false,
            None,
            None,
            &[
                ("R7_FIXTURE_INSTALLATION", "inst-a"),
                ("R7_FIXTURE_SESSION", "ses-a"),
                ("R7_FIXTURE_LAUNCH_TRACE", &trace_a.display().to_string()),
            ],
        ),
        environment_id: EnvironmentId::new("env-r7").expect("env"),
        installation_id: "inst-a".to_string(),
        engine_id: "r7-fixture".to_string(),
    };
    let missing = WatchBinding {
        manifest: dir.0.join("absent-manifest.json"),
        environment_id: EnvironmentId::new("env-r7").expect("env"),
        installation_id: "inst-b".to_string(),
        engine_id: "r7-fixture".to_string(),
    };
    discovery_env(&state, vec![manifest_a, missing]);
    state.set_r7_grants(GrantStore::from(vec![environment_scope("session.read")]));
    state.discover_r7().await.expect("discovery");
    let stored = state
        .registry
        .lock()
        .expect("registry")
        .list_sessions()
        .expect("sessions");
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].session.native_session_id, "ses-a");
    let token = std::fs::read_to_string(dir.0.join("api-token"))
        .expect("token")
        .trim()
        .to_string();
    let address = serve(state).await;
    let engines = request(address, &get("/v1/engines", &token)).await;
    let json: serde_json::Value = serde_json::from_str(body(&engines)).expect("json");
    let items = json["items"].as_array().expect("items");
    assert_eq!(items.len(), 2, "{engines}");
    let missing_item = items
        .iter()
        .find(|item| item["installation_id"] == "inst-b")
        .expect("inst-b unavailable item");
    assert_eq!(missing_item["status"], "unavailable", "{missing_item}");
    assert_eq!(
        missing_item["sessions"],
        serde_json::json!([]),
        "{missing_item}"
    );
    assert_eq!(
        missing_item["error"]["code"], "ENGINE_ERROR",
        "{missing_item}"
    );
}

async fn wait_task_terminal(address: SocketAddr, token: &str, task_id: &str) -> serde_json::Value {
    for _ in 0..100 {
        let response = request(address, &get(&format!("/v1/tasks/{task_id}"), token)).await;
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        let value: serde_json::Value = serde_json::from_str(body(&response)).expect("json");
        let state = value["state"].as_str().expect("state");
        if ["completed", "failed", "unknown", "disconnected", "canceled"].contains(&state) {
            return value;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("task {task_id} did not reach terminal state");
}

#[tokio::test]
async fn r7_slow_detect_client_drop_finishes_via_owned_worker_once() {
    let dir = TempDir::new();
    let counter = dir.0.join("counter");
    let grants = GrantStore::from(vec![
        environment_scope("session.read"),
        scope("session.send"),
        scope("task.read"),
    ]);
    let manifest = {
        let binding = WatchBinding {
            manifest: manifest_with_env(
                &dir.0,
                true,
                false,
                Some(&counter),
                None,
                &[
                    ("R7_FIXTURE_DETECT_DELAY_MS", "700"),
                    ("R7_FIXTURE_DETECT_FAIL_AFTER_FIRST", "1"),
                    ("R7_FIXTURE_DETECT_MODE", "malformed"),
                    (
                        "R7_FIXTURE_DETECT_MARKER",
                        &dir.0.join("discovery-detect.marker").display().to_string(),
                    ),
                ],
            ),
            environment_id: EnvironmentId::new("env-r7").expect("env"),
            installation_id: "r7-install".to_string(),
            engine_id: "r7-fixture".to_string(),
        };
        binding.manifest
    };
    let state = CoreState::new(&dir.0).expect("state");
    let binding = WatchBinding {
        manifest,
        environment_id: EnvironmentId::new("env-r7").expect("env"),
        installation_id: "r7-install".to_string(),
        engine_id: "r7-fixture".to_string(),
    };
    state.set_watch_binding(Some(binding.clone()));
    state.set_r7_bindings(vec![binding]);
    state.set_r7_environments(vec![env_descriptor("env-r7")]);
    state.set_r7_grants(grants);
    state.recover_r7_tasks().expect("recover");
    state.discover_r7().await.expect("discovery");
    let token = std::fs::read_to_string(dir.0.join("api-token"))
        .expect("token")
        .trim()
        .to_string();
    let registry = state.registry.clone();
    let address = serve(state).await;
    let task_body = format!(
        r#"{{"session_ref":{},"request_id":"req-slow-detect-drop","text":"owned worker"}}"#,
        serde_json::to_string(&session()).expect("json")
    );
    let raw = format!(
        "POST /v1/tasks HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{task_body}",
        task_body.len()
    );
    let mut stream = TcpStream::connect(address).await.expect("connect");
    stream.write_all(raw.as_bytes()).await.expect("write");
    stream.flush().await.expect("flush");
    tokio::time::sleep(Duration::from_millis(150)).await;
    drop(stream);
    // Handler не владеет задачей: обрыв клиента не должен оставить accepted.
    let terminal = wait_task_terminal(
        address,
        &token,
        &task_id_for_request(&registry, "req-slow-detect-drop"),
    )
    .await;
    assert_eq!(terminal["state"], "failed", "{terminal}");
    assert_eq!(terminal["error_code"], "ENGINE_ERROR", "{terminal}");
    let sends = std::fs::read_to_string(&counter).unwrap_or_default();
    assert_eq!(
        sends.lines().count(),
        0,
        "send не должен запускаться: {sends:?}"
    );
    let task_body_repeat = format!(
        r#"{{"session_ref":{},"request_id":"req-slow-detect-drop","text":"owned worker"}}"#,
        serde_json::to_string(&session()).expect("json")
    );
    let repeat = post(address, "/v1/tasks", &token, &task_body_repeat).await;
    assert!(repeat.starts_with("HTTP/1.1 200"), "{repeat}");
    let repeat_json: serde_json::Value = serde_json::from_str(body(&repeat)).expect("json");
    assert_eq!(repeat_json["state"], "failed", "{repeat}");
    let sends_after = std::fs::read_to_string(&counter).unwrap_or_default();
    assert_eq!(sends_after.lines().count(), 0);
}

fn task_id_for_request(registry: &Arc<Mutex<Registry>>, request_id: &str) -> String {
    for _ in 0..100 {
        let tasks = registry
            .lock()
            .expect("registry")
            .list_r7_tasks(100)
            .expect("tasks");
        if let Some(record) = tasks
            .iter()
            .find(|record| record.task.request_id == request_id)
        {
            return record.task.task_id.clone();
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("task for {request_id} not found");
}

#[tokio::test]
async fn r7_slow_initialize_client_drop_finishes_via_owned_worker() {
    let dir = TempDir::new();
    let counter = dir.0.join("counter");
    let grants = GrantStore::from(vec![
        environment_scope("session.read"),
        scope("session.send"),
        scope("task.read"),
    ]);
    let (address, token, registry, _server) = start_custom_env_handle(
        &dir.0,
        grants,
        true,
        false,
        Some(&counter),
        None,
        &[("R7_FIXTURE_INIT_DELAY_MS", "700")],
    )
    .await;
    let task_body = format!(
        r#"{{"session_ref":{},"request_id":"req-slow-init-drop","text":"owned init"}}"#,
        serde_json::to_string(&session()).expect("json")
    );
    let raw = format!(
        "POST /v1/tasks HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{task_body}",
        task_body.len()
    );
    let mut stream = TcpStream::connect(address).await.expect("connect");
    stream.write_all(raw.as_bytes()).await.expect("write");
    stream.flush().await.expect("flush");
    tokio::time::sleep(Duration::from_millis(150)).await;
    drop(stream);
    let task_id = task_id_for_request(&registry, "req-slow-init-drop");
    let terminal = wait_task_terminal(address, &token, &task_id).await;
    // initialize succeeded (delayed 700ms), затем detect/send выполняются
    // owned worker-ом; задача обязана завершиться completed, а не остаться
    // accepted после обрыва HTTP-клиента.
    assert_eq!(terminal["state"], "completed", "{terminal}");
    let listed = request(address, &get("/v1/tasks", &token)).await;
    assert!(listed.starts_with("HTTP/1.1 200"), "{listed}");
    let listed_json: serde_json::Value = serde_json::from_str(body(&listed)).expect("json");
    let items = listed_json["items"].as_array().expect("items");
    assert_eq!(items.len(), 1, "{listed}");
    assert_eq!(items[0]["task"]["task_id"], task_id, "{listed}");
    let repeat = post(address, "/v1/tasks", &token, &task_body).await;
    assert!(repeat.starts_with("HTTP/1.1 200"), "{repeat}");
    let repeat_json: serde_json::Value = serde_json::from_str(body(&repeat)).expect("json");
    assert_eq!(repeat_json["task"]["task_id"], task_id);
    assert_eq!(repeat_json["state"], terminal["state"]);
    let sends = std::fs::read_to_string(&counter).unwrap_or_default();
    assert_eq!(
        sends.lines().count(),
        1,
        "send должен быть ровно один: {sends:?}"
    );
}

fn dsh_manifest_path() -> PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../adapters/dsh/manifest.json")
}

fn launch_lines(path: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(ToString::to_string)
        .collect()
}

#[tokio::test]
async fn r7_dsh_core_web_send_is_accepted_only_unknown_and_not_redispatched() {
    let dir = TempDir::new();
    let counter = dir.0.join("dsh-prompts.log");
    let trace = dir.0.join("dsh-launch.log");
    let manifest = dsh_manifest_path();
    let binding = dsh_binding(manifest);
    let env = dsh_binding_env(
        &binding,
        &dir.0,
        r#"{"web-1":[]}"#,
        &counter,
        "",
        &trace,
        None,
    );
    let (state, _binding, token) = start_dsh_state(&dir.0, dsh_grants(), env).await;
    state.discover_r7().await.expect("discovery");
    let registry = state.registry.clone();
    let address = serve(state).await;

    let engines = request(address, &get("/v1/engines", &token)).await;
    assert!(engines.starts_with("HTTP/1.1 200"), "{engines}");
    let engines_json: serde_json::Value = serde_json::from_str(body(&engines)).expect("json");
    let engine = engines_json["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|item| item["engine_id"] == "dsh")
        .expect("dsh engine");
    assert_eq!(engine["status"], "available", "{engine}");
    assert_eq!(
        engine["sessions"][0]["native_session_id"], "web-1",
        "{engine}"
    );
    assert!(
        !engines.contains("\"transports\""),
        "transport metadata не должна утекать в /v1/engines: {engines}"
    );
    let send_cap = engine["capabilities"]
        .as_array()
        .expect("capabilities")
        .iter()
        .find(|item| item["name"] == "session.send")
        .expect("session.send capability");
    assert_eq!(send_cap["supported"], true, "{send_cap}");
    assert_eq!(send_cap["limits"]["transport"], "web", "{send_cap}");

    let task_body = format!(
        r#"{{"session_ref":{},"request_id":"req-dsh-core","text":"привет dsh"}}"#,
        serde_json::to_string(&dsh_session()).expect("json")
    );
    let response = post(address, "/v1/tasks", &token, &task_body).await;
    assert!(response.starts_with("HTTP/1.1 202"), "{response}");
    let value: serde_json::Value = serde_json::from_str(body(&response)).expect("json");
    assert_eq!(value["state"], "unknown", "{value}");
    let task_id = value["task"]["task_id"]
        .as_str()
        .expect("task id")
        .to_string();
    assert_eq!(
        std::fs::read_to_string(&counter)
            .unwrap_or_default()
            .lines()
            .count(),
        1,
        "prompt должен уйти ровно один раз"
    );
    let after_first = launch_lines(&trace);
    assert_eq!(
        after_first.len(),
        2,
        "discovery + task adapter: {after_first:?}"
    );
    let mut unique = after_first.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(
        unique.len(),
        2,
        "task использует свежий adapter-процесс: {after_first:?}"
    );

    let record = get(&format!("/v1/tasks/{task_id}"), &token);
    let record_response = request(address, &record).await;
    assert!(
        record_response.starts_with("HTTP/1.1 200"),
        "{record_response}"
    );
    let record_json: serde_json::Value =
        serde_json::from_str(body(&record_response)).expect("json");
    assert_eq!(record_json["state"], "unknown", "{record_json}");

    let duplicate = post(address, "/v1/tasks", &token, &task_body).await;
    assert!(duplicate.starts_with("HTTP/1.1 200"), "{duplicate}");
    let duplicate_json: serde_json::Value = serde_json::from_str(body(&duplicate)).expect("json");
    assert_eq!(
        duplicate_json["task"]["task_id"], task_id,
        "{duplicate_json}"
    );
    assert_eq!(duplicate_json["state"], "unknown", "{duplicate_json}");
    assert_eq!(
        std::fs::read_to_string(&counter)
            .unwrap_or_default()
            .lines()
            .count(),
        1,
        "duplicate не должен повторять prompt"
    );
    assert_eq!(
        launch_lines(&trace).len(),
        2,
        "duplicate не запускает новый adapter"
    );
    let tasks = registry
        .lock()
        .expect("registry")
        .list_r7_tasks(100)
        .expect("tasks");
    assert_eq!(tasks.len(), 1, "{tasks:?}");
}

#[tokio::test]
async fn r7_dsh_core_invalid_transport_metadata_fails_closed_without_send() {
    for (index, override_value) in [
        "[\"bogus\"]",
        "[\"web\",\"sdk\"]",
        "[]",
        "\"web\"",
        "[\"web\",\"web\"]",
    ]
    .iter()
    .enumerate()
    {
        let dir = TempDir::new();
        let counter = dir.0.join(format!("dsh-prompts-neg-{index}.log"));
        let trace = dir.0.join(format!("dsh-launch-neg-{index}.log"));
        let manifest = dsh_manifest_path();
        let binding = dsh_binding(manifest);
        let env = dsh_binding_env(
            &binding,
            &dir.0,
            r#"{"web-1":[]}"#,
            &counter,
            "",
            &trace,
            Some(override_value),
        );
        let (state, _binding, token) = start_dsh_state(&dir.0, dsh_grants(), env).await;
        state
            .discover_r7()
            .await
            .expect("discovery records unavailable");
        let address = serve(state).await;
        let engines = request(address, &get("/v1/engines", &token)).await;
        assert!(engines.starts_with("HTTP/1.1 200"), "{engines}");
        let engines_json: serde_json::Value = serde_json::from_str(body(&engines)).expect("json");
        let engine = engines_json["items"]
            .as_array()
            .expect("items")
            .iter()
            .find(|item| item["engine_id"] == "dsh")
            .expect("dsh engine");
        assert_eq!(
            engine["status"], "unavailable",
            "override={override_value}: {engine}"
        );
        assert_eq!(
            engine["sessions"],
            serde_json::json!([]),
            "override={override_value}: {engine}"
        );
        assert_eq!(
            engine["error"]["code"], "ENGINE_ERROR",
            "override={override_value}: {engine}"
        );
        assert!(
            !engines.contains("web-1"),
            "override={override_value}: некорректный transport не должен публиковать сессию: {engines}"
        );

        let task_body = format!(
            r#"{{"session_ref":{},"request_id":"req-dsh-neg-{index}","text":"x"}}"#,
            serde_json::to_string(&dsh_session()).expect("json")
        );
        let response = post(address, "/v1/tasks", &token, &task_body).await;
        assert!(
            response.starts_with("HTTP/1.1 404"),
            "override={override_value}: task не должен создаваться: {response}"
        );
        assert!(
            std::fs::read_to_string(&counter)
                .unwrap_or_default()
                .is_empty(),
            "override={override_value}: prompt не должен уходить"
        );
        assert_eq!(
            launch_lines(&trace).len(),
            1,
            "override={override_value}: только discovery-процесс"
        );
    }
}

#[tokio::test]
async fn r7_dsh_core_denied_send_grant_never_dispatches() {
    let dir = TempDir::new();
    let counter = dir.0.join("dsh-prompts-denied.log");
    let trace = dir.0.join("dsh-launch-denied.log");
    let manifest = dsh_manifest_path();
    let binding = dsh_binding(manifest);
    let env = dsh_binding_env(
        &binding,
        &dir.0,
        r#"{"web-1":[]}"#,
        &counter,
        "",
        &trace,
        None,
    );
    let grants = GrantStore::from(vec![
        environment_scope("session.read"),
        Grant {
            id: "dsh-task-read-only".to_string(),
            permission: "task.read".to_string(),
            scope: GrantScope {
                environment_id: EnvironmentId::new("env-r7").expect("env"),
                installation_id: Some("dsh-install".to_string()),
                engine_id: Some("dsh".to_string()),
                session_ref: Some(dsh_session()),
                task_id: None,
            },
            expires_at: SystemTime::now() + Duration::from_secs(120),
        },
    ]);
    let (state, _binding, token) = start_dsh_state(&dir.0, grants, env).await;
    state.discover_r7().await.expect("discovery");
    let registry = state.registry.clone();
    let address = serve(state).await;
    let task_body = format!(
        r#"{{"session_ref":{},"request_id":"req-dsh-denied","text":"x"}}"#,
        serde_json::to_string(&dsh_session()).expect("json")
    );
    let response = post(address, "/v1/tasks", &token, &task_body).await;
    assert!(response.starts_with("HTTP/1.1 403"), "{response}");
    assert!(
        body(&response).contains("PERMISSION_REQUIRED"),
        "{response}"
    );
    assert!(
        std::fs::read_to_string(&counter)
            .unwrap_or_default()
            .is_empty(),
        "send без grant не должен запускаться"
    );
    assert_eq!(
        launch_lines(&trace).len(),
        1,
        "task worker не должен стартовать"
    );
    assert!(
        registry
            .lock()
            .expect("registry")
            .list_r7_tasks(100)
            .expect("tasks")
            .is_empty()
    );
}

#[tokio::test]
async fn r7_dsh_core_missing_session_read_grant_fails_closed() {
    let dir = TempDir::new();
    let counter = dir.0.join("dsh-prompts-noread.log");
    let trace = dir.0.join("dsh-launch-noread.log");
    let manifest = dsh_manifest_path();
    let binding = dsh_binding(manifest);
    let env = dsh_binding_env(
        &binding,
        &dir.0,
        r#"{"web-1":[]}"#,
        &counter,
        "",
        &trace,
        None,
    );
    let grants = GrantStore::from(vec![Grant {
        id: "dsh-send-only".to_string(),
        permission: "session.send".to_string(),
        scope: GrantScope {
            environment_id: EnvironmentId::new("env-r7").expect("env"),
            installation_id: Some("dsh-install".to_string()),
            engine_id: Some("dsh".to_string()),
            session_ref: Some(dsh_session()),
            task_id: None,
        },
        expires_at: SystemTime::now() + Duration::from_secs(120),
    }]);
    let (state, _binding, _token) = start_dsh_state(&dir.0, grants, env).await;
    let error = state
        .discover_r7()
        .await
        .expect_err("discovery без session.read обязан отказать");
    assert_eq!(
        error.code,
        harnessport_protocol::errors::ErrorCode::PermissionRequired
    );
    assert!(
        state
            .registry
            .lock()
            .expect("registry")
            .list_sessions()
            .expect("sessions")
            .is_empty()
    );
    assert!(!counter.exists(), "send не должен запускаться");
    assert!(
        !trace.exists(),
        "discovery не должен запускать adapter без grant"
    );
}

#[tokio::test]
async fn r7_dsh_core_revoked_send_grant_between_accept_and_dispatch_is_failed_without_send() {
    let dir = TempDir::new();
    let counter = dir.0.join("r7-revoke-counter");
    let manifest = manifest_with_env(
        &dir.0,
        true,
        false,
        Some(&counter),
        None,
        &[("R7_FIXTURE_DETECT_DELAY_MS", "700")],
    );
    let full_grants = GrantStore::from(vec![
        environment_scope("session.read"),
        scope("session.send"),
        scope("task.read"),
    ]);
    let revoked_grants =
        GrantStore::from(vec![environment_scope("session.read"), scope("task.read")]);
    let state = CoreState::new(&dir.0).expect("state");
    let binding = WatchBinding {
        manifest,
        environment_id: EnvironmentId::new("env-r7").expect("env"),
        installation_id: "r7-install".to_string(),
        engine_id: "r7-fixture".to_string(),
    };
    state.set_r7_bindings(vec![binding]);
    state.set_r7_environments(vec![env_descriptor("env-r7")]);
    state.set_r7_grants(full_grants.clone());
    state.discover_r7().await.expect("discovery");
    let control = state.clone();
    let token = std::fs::read_to_string(dir.0.join("api-token"))
        .expect("token")
        .trim()
        .to_string();
    let address = serve(state).await;
    let task_body = format!(
        r#"{{"session_ref":{},"request_id":"req-revoke-dispatch","text":"revoked mid-detect"}}"#,
        serde_json::to_string(&session()).expect("json")
    );
    let revoker = {
        let control = control.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(250)).await;
            control.set_r7_grants(revoked_grants);
        })
    };
    let response = post(address, "/v1/tasks", &token, &task_body).await;
    revoker.await.expect("revoker");
    assert!(
        response.starts_with("HTTP/1.1 403"),
        "revoked send должен быть pre-dispatch 403: {response}"
    );
    let value: serde_json::Value = serde_json::from_str(body(&response)).expect("json");
    assert_eq!(
        value["state"], "failed",
        "исход до dispatch — failed: {value}"
    );
    assert_eq!(value["error_code"], "PERMISSION_REQUIRED", "{value}");
    assert!(
        std::fs::read_to_string(&counter)
            .unwrap_or_default()
            .is_empty(),
        "отозванный grant не должен запускать send"
    );

    control.set_r7_grants(full_grants);
    let duplicate = post(address, "/v1/tasks", &token, &task_body).await;
    assert!(duplicate.starts_with("HTTP/1.1 200"), "{duplicate}");
    let duplicate_json: serde_json::Value = serde_json::from_str(body(&duplicate)).expect("json");
    assert_eq!(duplicate_json["task"]["task_id"], value["task"]["task_id"]);
    assert_eq!(duplicate_json["state"], "failed", "{duplicate_json}");
    assert!(
        std::fs::read_to_string(&counter)
            .unwrap_or_default()
            .is_empty(),
        "duplicate не должен повторять send"
    );
}

#[tokio::test]
async fn r7_dsh_core_lost_reply_is_unknown_and_duplicate_does_not_resend() {
    let dir = TempDir::new();
    let counter = dir.0.join("dsh-prompts-lost.log");
    let trace = dir.0.join("dsh-launch-lost.log");
    let manifest = dsh_manifest_path();
    let binding = dsh_binding(manifest);
    let env = dsh_binding_env(
        &binding,
        &dir.0,
        r#"{"web-1":[]}"#,
        &counter,
        "lost_reply",
        &trace,
        None,
    );
    let (state, _binding, token) = start_dsh_state(&dir.0, dsh_grants(), env).await;
    state.discover_r7().await.expect("discovery");
    let address = serve(state).await;
    let task_body = format!(
        r#"{{"session_ref":{},"request_id":"req-dsh-lost","text":"lost reply"}}"#,
        serde_json::to_string(&dsh_session()).expect("json")
    );
    let response = post(address, "/v1/tasks", &token, &task_body).await;
    assert!(
        response.starts_with("HTTP/1.1 502") || response.starts_with("HTTP/1.1 202"),
        "{response}"
    );
    let value: serde_json::Value = serde_json::from_str(body(&response)).expect("json");
    assert_eq!(
        value["state"], "unknown",
        "потерянный ack — unknown: {value}"
    );
    let task_id = value["task"]["task_id"].as_str().expect("id").to_string();
    let prompts = std::fs::read_to_string(&counter).unwrap_or_default();
    assert_eq!(
        prompts.lines().count(),
        1,
        "prompt ушёл один раз: {prompts:?}"
    );
    assert_eq!(launch_lines(&trace).len(), 2, "discovery + task adapter");

    let duplicate = post(address, "/v1/tasks", &token, &task_body).await;
    assert!(duplicate.starts_with("HTTP/1.1 200"), "{duplicate}");
    let duplicate_json: serde_json::Value = serde_json::from_str(body(&duplicate)).expect("json");
    assert_eq!(
        duplicate_json["task"]["task_id"], task_id,
        "{duplicate_json}"
    );
    assert_eq!(duplicate_json["state"], "unknown", "{duplicate_json}");
    assert_eq!(
        std::fs::read_to_string(&counter)
            .unwrap_or_default()
            .lines()
            .count(),
        1,
        "duplicate не должен повторять prompt"
    );
    assert_eq!(
        launch_lines(&trace).len(),
        2,
        "duplicate не должен запускать adapter"
    );
}

#[tokio::test]
async fn r7_final_dispatch_gate_denies_revoked_grant_after_ledger_wait_without_send() {
    let dir = TempDir::new();
    let counter = dir.0.join("r7-final-fence-counter");
    let manifest = manifest_with_env(&dir.0, true, false, Some(&counter), None, &[]);
    let full_grants = GrantStore::from(vec![
        environment_scope("session.read"),
        scope("session.send"),
        scope("task.read"),
    ]);
    let revoked_grants =
        GrantStore::from(vec![environment_scope("session.read"), scope("task.read")]);
    let state = CoreState::new(&dir.0).expect("state");
    let binding = WatchBinding {
        manifest,
        environment_id: EnvironmentId::new("env-r7").expect("env"),
        installation_id: "r7-install".to_string(),
        engine_id: "r7-fixture".to_string(),
    };
    state.set_r7_bindings(vec![binding]);
    state.set_r7_environments(vec![env_descriptor("env-r7")]);
    state.set_r7_grants(full_grants.clone());
    state.discover_r7().await.expect("discovery");
    let control = state.clone();
    let token = std::fs::read_to_string(dir.0.join("api-token"))
        .expect("token")
        .trim()
        .to_string();
    let address = serve(state).await;
    let task_body = format!(
        r#"{{"session_ref":{},"request_id":"req-final-fence","text":"revoked during ledger wait"}}"#,
        serde_json::to_string(&session()).expect("json")
    );

    // Держим RAM-ledger: worker дойдёт до durable dispatched-строки и
    // остановится до финального gate/IPC. Затем отзываем grant, не меняя
    // ветку кода, и отпускаем ledger — gate обязан отклонить отправку.
    let ledger = control.idempotency_ledger();
    let ledger_guard = ledger.lock().await;
    let request_token = token.clone();
    let request_body = task_body.clone();
    let post_task =
        tokio::spawn(
            async move { post(address, "/v1/tasks", &request_token, &request_body).await },
        );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let connection = rusqlite::Connection::open(dir.0.join("registry.sqlite")).expect("sqlite");
        let status: Option<String> = connection
            .query_row(
                "SELECT status FROM request_ledger
                 WHERE environment_id = 'env-r7' AND installation_id = 'r7-install'
                   AND engine_id = 'r7-fixture' AND request_id = 'req-final-fence'",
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
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    control.set_r7_grants(revoked_grants);
    drop(ledger_guard);
    let response = post_task.await.expect("post task");
    assert!(
        response.starts_with("HTTP/1.1 403"),
        "финальный gate до IPC — pre-dispatch 403: {response}"
    );
    let value: serde_json::Value = serde_json::from_str(body(&response)).expect("json");
    assert_eq!(value["state"], "failed", "{value}");
    assert_eq!(value["error_code"], "PERMISSION_REQUIRED", "{value}");
    assert!(
        std::fs::read_to_string(&counter)
            .unwrap_or_default()
            .is_empty(),
        "отозванный grant не должен запускать send"
    );
    let ledger_dispatched: String = rusqlite::Connection::open(dir.0.join("registry.sqlite"))
        .expect("sqlite")
        .query_row(
            "SELECT status FROM request_ledger
             WHERE environment_id = 'env-r7' AND installation_id = 'r7-install'
               AND engine_id = 'r7-fixture' AND request_id = 'req-final-fence'",
            [],
            |row| row.get(0),
        )
        .expect("dispatched row");
    assert_eq!(
        ledger_dispatched, "dispatched",
        "durable dispatched остаётся и блокирует повтор"
    );

    control.set_r7_grants(full_grants);
    let duplicate = post(address, "/v1/tasks", &token, &task_body).await;
    assert!(duplicate.starts_with("HTTP/1.1 200"), "{duplicate}");
    let duplicate_json: serde_json::Value = serde_json::from_str(body(&duplicate)).expect("json");
    assert_eq!(duplicate_json["task"]["task_id"], value["task"]["task_id"]);
    assert_eq!(duplicate_json["state"], "failed", "{duplicate_json}");
    assert!(
        std::fs::read_to_string(&counter)
            .unwrap_or_default()
            .is_empty(),
        "duplicate не должен повторять send"
    );
}
