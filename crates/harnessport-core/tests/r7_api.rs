//! R7 headless integration: one user request per Task, scoped replay, tools,
//! approvals and deny/revoke behavior through the real loopback API.
#![cfg(unix)]

use harnessport_core::api::{CoreState, WatchBinding, build_router};
use harnessport_core::grants::{Grant, GrantScope, GrantStore};
use harnessport_core::registry::Registry;
use harnessport_protocol::identity::{EngineInstallationRef, EnvironmentId, SessionRef};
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
        let path = std::env::temp_dir().join(format!(
            "harnessport-r7-api-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .expect("clock")
                .as_nanos(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).expect("tmp");
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).expect("chmod");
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

fn manifest(dir: &std::path::Path, send: bool) -> PathBuf {
    let fixture =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/r7-adapter.mjs");
    let entry = if send {
        serde_json::to_string(&fixture.display().to_string()).expect("json")
    } else {
        let wrapper = dir.join("no-send-wrapper.mjs");
        std::fs::write(
            &wrapper,
            format!(
                "process.env.R7_FIXTURE_SEND = '0';\nawait import({});\n",
                serde_json::to_string(&format!(
                    "file:///{}",
                    fixture.display().to_string().replace('\\', "/")
                ))
                .expect("json")
            ),
        )
        .expect("wrapper");
        serde_json::to_string(&wrapper.display().to_string()).expect("json")
    };
    let path = dir.join("manifest.json");
    std::fs::write(
        &path,
        format!(
            r#"{{"id":"r7-fixture","kind":"engine-adapter","version":"0.1.0","sdk_api":"1","engine":"r7-fixture","entry":["node",{entry}],"permissions":["session.read","session.send"]}}"#
        ),
    )
    .expect("manifest");
    path
}

async fn start_with(
    dir: &std::path::Path,
    grants: GrantStore,
    send: bool,
) -> (SocketAddr, String, Arc<Mutex<Registry>>) {
    let state = CoreState::new(dir).expect("state");
    state.set_watch_binding(Some(WatchBinding {
        manifest: manifest(dir, send),
        environment_id: EnvironmentId::new("env-r7").expect("env"),
        installation_id: "r7-install".to_string(),
        engine_id: "r7-fixture".to_string(),
    }));
    state.set_r7_grants(grants);
    let registry = state.registry.clone();
    let token = std::fs::read_to_string(dir.join("api-token"))
        .expect("token")
        .trim()
        .to_string();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("addr");
    let router = build_router(state);
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (address, token, registry)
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
        scope("session.send"),
        scope("session.read"),
        scope("tool.provide"),
        scope("tool.observe"),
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

    let events = request(
        address,
        &get(&format!("/v1/events?cursor=0&task_id={task_id}"), &token),
    )
    .await;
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
    assert!(body(&history).contains("NOT_FORWARDED"), "{history}");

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
        r#"{{"kind":"approval","session_ref":{},"action":"bash","options":["once","deny"]}}"#,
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
    let (address, token) = start(&dir.0, GrantStore::new()).await;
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
    let (address, token, _) =
        start_with(&dir.0, GrantStore::from(vec![scope("session.send")]), false).await;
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
    let (address, token, registry) =
        start_with(&dir.0, GrantStore::from(vec![scope("session.send")]), true).await;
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
