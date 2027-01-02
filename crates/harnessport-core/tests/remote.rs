//! Hermetic R8b integration tests: pinned fake peer, observe-only containers,
//! grants/bearer, scoped event replay and durable at-most-once dispatch.
#![cfg(unix)]

use harnessport_adapter_host::AdapterTransport;
use harnessport_core::api::{CoreState, build_router};
use harnessport_core::remote::{
    RemoteChannel, RemoteHostConfig, RemoteLauncher, RemoteSession, load_r8b_config,
};
use harnessport_protocol::errors::{ErrorCode, PortError};
use harnessport_protocol::identity::{EngineInstallationRef, EnvironmentId, HostOs, SessionRef};
use harnessport_protocol::ipc::RequestScope;
use harnessport_protocol::remote::{RemoteEvent, RemoteHandshake};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

static COUNTER: AtomicU64 = AtomicU64::new(0);

const ENV: &str = "env-remote";
const HOST_ID: &str = "prod";
const DAEMON: &str = "daemon-1";
const CONTAINER_ID: &str = "container-abcdef123456";
const EPOCH: u64 = 7;
const CONNECTOR_ID: &str = "connector-1";
const ENGINE_ID: &str = "remote-engine";
const INSTALLATION_ID: &str = "remote-install";
const NATIVE_SESSION: &str = "native-1";
const REQUEST_ID: &str = "req-1";
const PIN: &str = "SHA256:cJ6AyISHokEeHuTfufIqhhSS0gxHZRUMDHlKvXD4FHw";

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "harnessport-r8b-api-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock")
                .as_nanos(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).expect("temp dir");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_millis() as u64
}

fn env_grant_until(permission: &str, expires_at_unix_ms: u64) -> Value {
    json!({
        "id": format!("g-{permission}"),
        "permission": permission,
        "expires_at_unix_ms": expires_at_unix_ms,
        "scope": {
            "environment_id": ENV,
            "installation_id": null,
            "session_ref": null,
            "task_id": null
        }
    })
}

fn env_grant(permission: &str) -> Value {
    env_grant_until(permission, now_ms() + 300_000)
}

fn session_grant(permission: &str) -> Value {
    json!({
        "id": format!("gs-{permission}"),
        "permission": permission,
        "expires_at_unix_ms": now_ms() + 300_000,
        "scope": {
            "environment_id": ENV,
            "installation_id": INSTALLATION_ID,
            "engine_id": ENGINE_ID,
            "session_ref": session_json(),
            "task_id": null
        }
    })
}

fn container_grant_until(
    permission: &str,
    daemon: &str,
    container: &str,
    expires_at_unix_ms: u64,
) -> Value {
    json!({
        "id": format!("cg-{}", permission.replace('.', "-")),
        "permission": permission,
        "expires_at_unix_ms": expires_at_unix_ms,
        "host_id": HOST_ID,
        "environment_id": ENV,
        "runtime": "docker",
        "daemon_id": daemon,
        "container_id": container,
        "task_id": null
    })
}

fn container_grant(permission: &str, daemon: &str, container: &str) -> Value {
    container_grant_until(permission, daemon, container, now_ms() + 300_000)
}

fn base_grants() -> Vec<Value> {
    vec![
        env_grant("remote.host.read"),
        env_grant("remote.connect"),
        env_grant("remote.inventory.read"),
        env_grant("remote.events.read"),
        env_grant("container.attach"),
        env_grant("session.read"),
        session_grant("session.send"),
        session_grant("session.read"),
        session_grant("task.read"),
    ]
}

fn base_container_grants() -> Vec<Value> {
    vec![
        container_grant("container.inspect", DAEMON, CONTAINER_ID),
        container_grant("container.attach", DAEMON, CONTAINER_ID),
    ]
}

fn session() -> SessionRef {
    SessionRef {
        installation: EngineInstallationRef {
            environment_id: EnvironmentId::new(ENV).expect("env"),
            engine_id: ENGINE_ID.to_string(),
            installation_id: INSTALLATION_ID.to_string(),
        },
        native_session_id: NATIVE_SESSION.to_string(),
        project_id: Some("proj-remote".to_string()),
    }
}

fn session_json() -> Value {
    json!({
        "installation": {
            "environment_id": ENV,
            "engine_id": ENGINE_ID,
            "installation_id": INSTALLATION_ID
        },
        "native_session_id": NATIVE_SESSION,
        "project_id": "proj-remote"
    })
}

fn valid_container() -> Value {
    json!({
        "id": CONTAINER_ID,
        "name": "remote-container",
        "image": "example/agent:1",
        "state": "running",
        "runtime_kind": "docker",
        "endpoint": format!("local:docker:{DAEMON}"),
        "origin": "external",
        "control": "observe",
        "engine_candidates": ["dsh"],
        "labels": {"harnessport.engine": "dsh"}
    })
}

fn valid_inventory() -> Value {
    json!({
        "runtimes": [{
            "environment_id": ENV,
            "kind": "docker",
            "endpoint": format!("local:docker:{DAEMON}")
        }],
        "containers": [valid_container()]
    })
}

fn handshake(
    environment_id: &str,
    connector_id: &str,
    host_os: HostOs,
    epoch: u64,
) -> RemoteHandshake {
    RemoteHandshake {
        protocol_version: "r8b/1".to_string(),
        environment_id: EnvironmentId::new(environment_id).expect("env"),
        connector_id: connector_id.to_string(),
        host_os,
        capabilities: Vec::new(),
        journal_epoch: epoch,
    }
}

fn valid_handshake() -> RemoteHandshake {
    handshake(ENV, CONNECTOR_ID, HostOs::Linux, EPOCH)
}

fn remote_event(event_id: &str, stream: &str, cursor: u64, epoch: u64, env: &str) -> Value {
    serde_json::to_value(RemoteEvent {
        protocol_version: "r8b/1".to_string(),
        event_id: event_id.to_string(),
        stream: stream.to_string(),
        cursor,
        journal_epoch: epoch,
        environment_id: EnvironmentId::new(env).expect("env"),
        host_id: "poison-host".to_string(),
        kind: "runtime_changed".to_string(),
        data: json!({"cursor": cursor}),
    })
    .expect("event json")
}

struct PeerState {
    calls: Vec<(String, Value)>,
    launches: usize,
    handshake: RemoteHandshake,
    launch_error: Option<PortError>,
    inventory: Value,
    events: Vec<Value>,
    response_epoch: Option<u64>,
    container: Value,
    runtime_kind: String,
    daemon_id: String,
    dispatch_fail: Option<PortError>,
    dispatch_send_count: usize,
    dispatches: HashMap<String, Result<Value, PortError>>,
    adapter_engine: String,
    adapter_open_count: usize,
    adapter_rpc_fail: Option<PortError>,
    inventory_fail: Option<PortError>,
}

struct FakePeer {
    state: Mutex<PeerState>,
    closed_up_to: AtomicU64,
}

impl FakePeer {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(PeerState {
                calls: Vec::new(),
                launches: 0,
                handshake: valid_handshake(),
                launch_error: None,
                inventory: valid_inventory(),
                events: Vec::new(),
                response_epoch: None,
                container: valid_container(),
                runtime_kind: "docker".to_string(),
                daemon_id: DAEMON.to_string(),
                dispatch_fail: None,
                dispatch_send_count: 0,
                dispatches: HashMap::new(),
                adapter_engine: ENGINE_ID.to_string(),
                adapter_open_count: 0,
                adapter_rpc_fail: None,
                inventory_fail: None,
            }),
            closed_up_to: AtomicU64::new(0),
        })
    }

    fn set_handshake(&self, handshake: RemoteHandshake) {
        self.state.lock().expect("peer").handshake = handshake;
    }

    fn set_launch_error(&self, error: Option<PortError>) {
        self.state.lock().expect("peer").launch_error = error;
    }

    fn set_events(&self, events: Vec<Value>) {
        self.state.lock().expect("peer").events = events;
    }

    fn set_response_epoch(&self, epoch: Option<u64>) {
        self.state.lock().expect("peer").response_epoch = epoch;
    }

    fn set_container(&self, container: Value) {
        self.state.lock().expect("peer").container = container;
    }

    fn set_runtime(&self, kind: &str, daemon: &str) {
        let mut state = self.state.lock().expect("peer");
        state.runtime_kind = kind.to_string();
        state.daemon_id = daemon.to_string();
    }

    fn set_dispatch_fail(&self, error: Option<PortError>) {
        self.state.lock().expect("peer").dispatch_fail = error;
    }

    fn set_adapter_rpc_fail(&self, error: Option<PortError>) {
        self.state.lock().expect("peer").adapter_rpc_fail = error;
    }

    fn set_inventory_fail(&self, error: Option<PortError>) {
        self.state.lock().expect("peer").inventory_fail = error;
    }

    fn close_current(&self) {
        let launches = self.launches() as u64;
        self.closed_up_to.store(launches, Ordering::SeqCst);
    }

    fn launches(&self) -> usize {
        self.state.lock().expect("peer").launches
    }

    fn calls(&self) -> Vec<(String, Value)> {
        self.state.lock().expect("peer").calls.clone()
    }

    fn method_count(&self, method: &str) -> usize {
        self.state
            .lock()
            .expect("peer")
            .calls
            .iter()
            .filter(|(name, _)| name == method)
            .count()
    }

    fn dispatch_send_count(&self) -> usize {
        self.state.lock().expect("peer").dispatch_send_count
    }

    fn adapter_open_count(&self) -> usize {
        self.state.lock().expect("peer").adapter_open_count
    }
}

struct FakeChannel {
    peer: Arc<FakePeer>,
    launch_id: u64,
    closed: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl RemoteChannel for FakeChannel {
    async fn call(
        &self,
        method: &str,
        params: Value,
        _scope: Option<RequestScope>,
    ) -> Result<Value, PortError> {
        let mut state = self.peer.state.lock().expect("peer");
        state.calls.push((method.to_string(), params.clone()));
        match method {
            "runtime.inventory" => match &state.inventory_fail {
                Some(error) => Err(error.clone()),
                None => Ok(json!({"inventory": state.inventory.clone()})),
            },
            "container.inspect" => Ok(json!({
                "item": state.container.clone(),
                "runtime": {"kind": state.runtime_kind.clone(), "daemon_id": state.daemon_id.clone()}
            })),
            "events.subscribe" => Ok(json!({
                "cursor": 0,
                "journal_epoch": state.response_epoch.unwrap_or(EPOCH)
            })),
            "events.poll" => {
                let stream = params.get("stream").and_then(Value::as_str).unwrap_or("");
                let cursor = params.get("cursor").and_then(Value::as_u64).unwrap_or(0);
                let mut events: Vec<Value> = state
                    .events
                    .iter()
                    .filter(|event| {
                        event.get("stream").and_then(Value::as_str) == Some(stream)
                            && event.get("cursor").and_then(Value::as_u64).unwrap_or(0) > cursor
                    })
                    .cloned()
                    .collect();
                events
                    .sort_by_key(|event| event.get("cursor").and_then(Value::as_u64).unwrap_or(0));
                let next_cursor = events
                    .iter()
                    .filter_map(|event| event.get("cursor").and_then(Value::as_u64))
                    .max()
                    .unwrap_or(cursor);
                let epoch = state
                    .response_epoch
                    .unwrap_or_else(|| params.get("epoch").and_then(Value::as_u64).unwrap_or(0));
                Ok(json!({"events": events, "next_cursor": next_cursor, "journal_epoch": epoch}))
            }
            "adapter.open" => {
                state.adapter_open_count += 1;
                Ok(json!({
                    "adapter_id": params.get("adapter_id").cloned().unwrap_or(Value::Null),
                    "engine_id": state.adapter_engine
                }))
            }
            "adapter.close" => Ok(json!({})),
            "adapter.rpc" => {
                if let Some(error) = &state.adapter_rpc_fail {
                    return Err(error.clone());
                }
                let inner_method = params
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                match inner_method {
                    "detect" => Ok(json!([
                        {"name": "session.read", "supported": true},
                        {"name": "session.send", "supported": true}
                    ])),
                    "listSessions" => Ok(json!({"sessions": [session_json()]})),
                    "getCapabilities" => {
                        Ok(json!({"capabilities": [{"name": "session.send", "supported": true}]}))
                    }
                    _ => Ok(json!({})),
                }
            }
            "adapter.dispatch_status" => Ok(json!({"found": false, "entry": null})),
            "adapter.dispatch" => {
                let dispatch_id = params
                    .get("dispatch_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if let Some(existing) = state.dispatches.get(&dispatch_id) {
                    return existing.clone();
                }
                let outcome = if let Some(error) = state.dispatch_fail.clone() {
                    Err(error)
                } else {
                    state.dispatch_send_count += 1;
                    let inner = params.get("params").cloned().unwrap_or(Value::Null);
                    Ok(json!({
                        "accepted": true,
                        "requestId": inner.get("requestId").cloned().unwrap_or(Value::Null),
                        "status": "completed",
                        "sendCount": 1,
                        "session_ref": inner.get("sessionRef").cloned().unwrap_or(Value::Null)
                    }))
                };
                state.dispatches.insert(dispatch_id, outcome.clone());
                outcome
            }
            other => Err(PortError::new(
                ErrorCode::Unsupported,
                format!("fake peer: unsupported method {other}"),
            )),
        }
    }

    async fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
            || self.launch_id <= self.peer.closed_up_to.load(Ordering::SeqCst)
    }
}

struct FakeLauncher {
    peer: Arc<FakePeer>,
}

#[async_trait::async_trait]
impl RemoteLauncher for FakeLauncher {
    async fn launch(
        &self,
        _host: &RemoteHostConfig,
        _expected_epoch: Option<u64>,
    ) -> Result<RemoteSession, PortError> {
        let mut state = self.peer.state.lock().expect("peer");
        state.launches += 1;
        let launch_id = state.launches as u64;
        if let Some(error) = &state.launch_error {
            return Err(error.clone());
        }
        let handshake = state.handshake.clone();
        drop(state);
        Ok(RemoteSession {
            channel: Arc::new(FakeChannel {
                peer: Arc::clone(&self.peer),
                launch_id,
                closed: std::sync::atomic::AtomicBool::new(false),
            }),
            handshake,
        })
    }
}

fn setup_files(dir: &Path) -> Value {
    let ssh = dir.join("ssh");
    std::fs::write(&ssh, "#!/bin/sh\nexit 17\n").expect("ssh script");
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o700)).expect("chmod ssh");
    let identity = dir.join("id_key");
    std::fs::write(&identity, "PRIVATE-KEY-CANARY\n").expect("identity");
    std::fs::set_permissions(&identity, std::fs::Permissions::from_mode(0o600))
        .expect("chmod identity");
    let known = dir.join("known_hosts");
    std::fs::write(&known, "[host.example]:2222 ssh-ed25519 AAAA\n").expect("known_hosts");
    json!({
        "id": HOST_ID,
        "environment_id": ENV,
        "host_os": "linux",
        "ssh_program": ssh,
        "known_hosts": known,
        "host_key_fingerprint": PIN,
        "hostname": "host.example",
        "port": 2222,
        "user": "deploy",
        "identity_file": identity,
        "remote_connector": "/opt/harnessport/bin/harnessport-remote-connector",
        "remote_config": "/etc/harnessport/r8b-remote.json",
        "expected_connector_id": CONNECTOR_ID,
        "auto_connect": false,
        "reconnect": {"enabled": true, "max_attempts": 2, "base_ms": 10, "max_ms": 20},
        "connect_timeout_ms": 1000
    })
}

fn config_json(
    dir: &Path,
    grants: &[Value],
    container_grants: &[Value],
    edit: impl FnOnce(&mut Value),
) -> Value {
    let mut config = json!({
        "version": "r8b/1",
        "hosts": [setup_files(dir)],
        "adapter_bindings": [{
            "host_id": HOST_ID,
            "adapter_id": "adapter-1",
            "installation_id": INSTALLATION_ID,
            "engine_id": ENGINE_ID
        }],
        "grants": grants,
        "container_grants": container_grants
    });
    edit(&mut config);
    config
}

async fn serve(state: CoreState, dir: &Path) -> (SocketAddr, String) {
    let router = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let token = std::fs::read_to_string(dir.join("api-token"))
        .expect("token")
        .trim()
        .to_string();
    (address, token)
}

async fn spawn_core(
    dir: &Path,
    config: &Value,
    peer: Arc<FakePeer>,
) -> (CoreState, SocketAddr, String) {
    let path = dir.join("r8b-config.json");
    std::fs::write(&path, serde_json::to_vec(config).expect("config json")).expect("write config");
    let config = load_r8b_config(&path).expect("valid R8b config");
    let state = CoreState::new(dir).expect("core state");
    state
        .r8b_handle()
        .set_launcher(Arc::new(FakeLauncher { peer }));
    state.set_r8b_config(config).expect("set r8b config");
    let (address, token) = serve(state.clone(), dir).await;
    (state, address, token)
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

fn post_raw(path: &str, token: &str, body: &str) -> String {
    format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

async fn post(address: SocketAddr, path: &str, token: &str, body: &str) -> String {
    request(address, &post_raw(path, token, body)).await
}

fn delete(path: &str, token: &str) -> String {
    format!(
        "DELETE {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    )
}

fn body(response: &str) -> &str {
    response
        .split_once("\r\n\r\n")
        .map(|(_, body)| body)
        .unwrap_or("")
}

fn json_body(response: &str) -> Value {
    serde_json::from_str(body(response)).unwrap_or_else(|error| {
        panic!("json body failed: {error}: {response}");
    })
}

fn assert_status(response: &str, code: u16) {
    assert!(
        response.starts_with(&format!("HTTP/1.1 {code}")),
        "expected {code}, got: {response}"
    );
}

async fn wait_for_host(
    address: SocketAddr,
    token: &str,
    predicate: impl Fn(&Value) -> bool,
) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    loop {
        let response = request(address, &get(&format!("/v1/remote-hosts/{HOST_ID}"), token)).await;
        assert_status(&response, 200);
        let host = json_body(&response)["host"].clone();
        if predicate(&host) {
            return host;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("timed out waiting for host state, last: {host}");
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn trusted_peer_inventory_container_attach_detach_is_observe_only() {
    let dir = TempDir::new();
    let peer = FakePeer::new();
    let config = config_json(&dir.0, &base_grants(), &base_container_grants(), |_| {});
    let (_state, address, token) = spawn_core(&dir.0, &config, peer.clone()).await;

    let unauthenticated = request(address, &get("/v1/r8b", "")).await;
    assert_status(&unauthenticated, 401);

    let meta = request(address, &get("/v1/r8b", &token)).await;
    assert_status(&meta, 200);
    let meta = json_body(&meta);
    assert_eq!(meta["protocol_version"], "r8b/1");
    assert_eq!(meta["api_version"], "r8b/1");
    assert_eq!(meta["capabilities"]["remote_hosts"], true);
    assert_eq!(meta["capabilities"]["remote_container_mutation"], false);
    assert_eq!(meta["capabilities"]["remote_probe_exec"], false);
    assert_eq!(meta["capabilities"]["remote_mcp"], false);
    assert_eq!(meta["capabilities"]["multi_user"], false);
    assert_eq!(meta["capabilities"]["public_listener"], false);
    let meta_text = meta.to_string();
    assert!(!meta_text.contains("PRIVATE-KEY-CANARY"));
    assert!(!meta_text.contains(&dir.0.display().to_string()));

    let hosts = request(address, &get("/v1/remote-hosts", &token)).await;
    assert_status(&hosts, 200);
    let hosts = json_body(&hosts);
    assert_eq!(hosts["hosts"].as_array().expect("hosts").len(), 1);
    assert_eq!(hosts["hosts"][0]["host_id"], HOST_ID);
    assert_eq!(hosts["hosts"][0]["state"], "configured");
    assert_eq!(peer.launches(), 0, "config load must not spawn SSH");

    let connect = post(
        address,
        &format!("/v1/remote-hosts/{HOST_ID}/connect"),
        &token,
        "{}",
    )
    .await;
    assert_status(&connect, 200);
    assert_eq!(json_body(&connect)["host"]["state"], "online");
    assert_eq!(peer.launches(), 1);
    assert_eq!(peer.method_count("runtime.inventory"), 1);

    let runtimes = request(
        address,
        &get(&format!("/v1/remote-hosts/{HOST_ID}/runtimes"), &token),
    )
    .await;
    assert_status(&runtimes, 200);
    let runtimes = json_body(&runtimes);
    assert_eq!(runtimes["origin"], "external");
    assert_eq!(runtimes["control"], "observe");
    assert_eq!(runtimes["containers"], 1);
    assert_eq!(runtimes["runtimes"][0]["endpoint"], "local:docker:daemon-1");

    let list = request(
        address,
        &get(
            &format!("/v1/remote-hosts/{HOST_ID}/runtimes/docker/containers"),
            &token,
        ),
    )
    .await;
    assert_status(&list, 200);
    let list = json_body(&list);
    assert_eq!(list["containers"][0]["id"], CONTAINER_ID);
    assert_eq!(list["containers"][0]["endpoint"], "local:docker:daemon-1");

    let detail = request(
        address,
        &get(
            &format!("/v1/remote-hosts/{HOST_ID}/runtimes/docker/containers/{CONTAINER_ID}"),
            &token,
        ),
    )
    .await;
    assert_status(&detail, 200);
    let detail = json_body(&detail);
    assert_eq!(detail["daemon_id"], "daemon-1");
    assert_eq!(detail["container"]["id"], CONTAINER_ID);
    assert_eq!(detail["origin"], "external");
    assert_eq!(detail["control"], "observe");
    assert_eq!(detail["lifecycle_untouched"], true);
    assert_eq!(detail["grant"], "cg-container-inspect");
    assert_eq!(peer.method_count("container.inspect"), 1);

    let attach = post(
        address,
        &format!("/v1/remote-hosts/{HOST_ID}/runtimes/docker/containers/{CONTAINER_ID}/attach"),
        &token,
        "{}",
    )
    .await;
    assert_status(&attach, 200);
    let attach = json_body(&attach);
    assert_eq!(attach["attached"], true);
    assert_eq!(attach["lifecycle_untouched"], true);
    assert_eq!(attach["control"], "observe");
    assert_eq!(attach["observation"]["container_id"], CONTAINER_ID);
    assert_eq!(attach["observation"]["daemon_id"], "daemon-1");
    assert_eq!(attach["observation"]["interrupted"], false);
    assert_eq!(peer.method_count("container.inspect"), 2);

    for (method, _) in peer.calls() {
        assert!(
            matches!(method.as_str(), "runtime.inventory" | "container.inspect"),
            "unexpected remote call: {method}"
        );
    }

    // An attached observation is interrupted across a Core restart.
    let state_path = dir.0.join("r8b-state.json");
    let saved: Value =
        serde_json::from_slice(&std::fs::read(&state_path).expect("state")).expect("state json");
    let attachments = saved["attachments"].as_object().expect("attachments");
    assert_eq!(attachments.len(), 1);
    assert_eq!(
        attachments.values().next().expect("attachment")["interrupted"],
        false
    );
    let restart_dir = TempDir::new();
    std::fs::copy(&state_path, restart_dir.0.join("r8b-state.json")).expect("copy state");
    CoreState::new(&restart_dir.0).expect("reload state");
    let reloaded: Value = serde_json::from_slice(
        &std::fs::read(restart_dir.0.join("r8b-state.json")).expect("reloaded state"),
    )
    .expect("reloaded json");
    assert_eq!(
        reloaded["attachments"]
            .as_object()
            .expect("reloaded attachments")
            .values()
            .next()
            .expect("reloaded")["interrupted"],
        true
    );

    let disconnect = post(
        address,
        &format!("/v1/remote-hosts/{HOST_ID}/disconnect"),
        &token,
        "{}",
    )
    .await;
    assert_status(&disconnect, 200);
    assert_eq!(json_body(&disconnect)["host"]["state"], "offline");

    let calls_before_detach = peer.calls().len();
    let detach = request(
        address,
        &delete(
            &format!("/v1/remote-hosts/{HOST_ID}/runtimes/docker/containers/{CONTAINER_ID}/attach"),
            &token,
        ),
    )
    .await;
    assert_status(&detach, 200);
    let detach = json_body(&detach);
    assert_eq!(detach["detached"], true);
    assert_eq!(detach["lifecycle_untouched"], true);
    assert_eq!(detach["remote_mutation"], false);
    assert!(detach["observation"]["detached_at"].is_string());
    assert_eq!(
        peer.calls().len(),
        calls_before_detach,
        "detach is local-only"
    );

    let offline_runtimes = request(
        address,
        &get(&format!("/v1/remote-hosts/{HOST_ID}/runtimes"), &token),
    )
    .await;
    assert_status(&offline_runtimes, 503);
    let offline_attach = post(
        address,
        &format!("/v1/remote-hosts/{HOST_ID}/runtimes/docker/containers/{CONTAINER_ID}/attach"),
        &token,
        "{}",
    )
    .await;
    assert_status(&offline_attach, 503);
}

async fn expect_connect_failure(peer: Arc<FakePeer>, expected_status: u16, expected_state: &str) {
    let dir = TempDir::new();
    let config = config_json(&dir.0, &base_grants(), &base_container_grants(), |_| {});
    let (_state, address, token) = spawn_core(&dir.0, &config, peer.clone()).await;
    let response = post(
        address,
        &format!("/v1/remote-hosts/{HOST_ID}/connect"),
        &token,
        "{}",
    )
    .await;
    assert_status(&response, expected_status);
    let host = request(
        address,
        &get(&format!("/v1/remote-hosts/{HOST_ID}"), &token),
    )
    .await;
    assert_status(&host, 200);
    let host = json_body(&host)["host"].clone();
    assert_eq!(host["state"], expected_state, "{host}");
    assert_eq!(peer.launches(), 1);
    assert!(
        peer.calls().is_empty(),
        "calls before handshake reject: {:?}",
        peer.calls()
    );
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(
        peer.launches(),
        1,
        "no automatic retry after rejected connect"
    );
}

#[tokio::test]
async fn handshake_mismatches_fail_closed_before_inventory() {
    let peer = FakePeer::new();
    peer.set_handshake(handshake("env-other", CONNECTOR_ID, HostOs::Linux, EPOCH));
    expect_connect_failure(peer, 403, "identity_mismatch").await;

    let peer = FakePeer::new();
    peer.set_handshake(handshake(ENV, "connector-wrong", HostOs::Linux, EPOCH));
    expect_connect_failure(peer, 403, "identity_mismatch").await;

    let peer = FakePeer::new();
    peer.set_handshake(handshake(ENV, CONNECTOR_ID, HostOs::Windows, EPOCH));
    expect_connect_failure(peer, 403, "identity_mismatch").await;

    let peer = FakePeer::new();
    let mut wrong_protocol = valid_handshake();
    wrong_protocol.protocol_version = "r8b/2".to_string();
    peer.set_handshake(wrong_protocol);
    expect_connect_failure(peer, 502, "incompatible").await;

    let peer = FakePeer::new();
    peer.set_handshake(handshake(ENV, CONNECTOR_ID, HostOs::Linux, 0));
    expect_connect_failure(peer, 502, "failed").await;
}

#[tokio::test]
async fn pinned_epoch_mismatch_fails_closed_after_reconnect() {
    let dir = TempDir::new();
    let peer = FakePeer::new();
    let config = config_json(&dir.0, &base_grants(), &base_container_grants(), |_| {});
    let (_state, address, token) = spawn_core(&dir.0, &config, peer.clone()).await;

    let connect = post(
        address,
        &format!("/v1/remote-hosts/{HOST_ID}/connect"),
        &token,
        "{}",
    )
    .await;
    assert_status(&connect, 200);
    let disconnect = post(
        address,
        &format!("/v1/remote-hosts/{HOST_ID}/disconnect"),
        &token,
        "{}",
    )
    .await;
    assert_status(&disconnect, 200);

    peer.set_handshake(handshake(ENV, CONNECTOR_ID, HostOs::Linux, EPOCH + 1));
    let calls_before = peer.calls().len();
    let reconnect = post(
        address,
        &format!("/v1/remote-hosts/{HOST_ID}/connect"),
        &token,
        "{}",
    )
    .await;
    assert_status(&reconnect, 502);
    assert_eq!(peer.launches(), 2);
    assert_eq!(
        peer.calls().len(),
        calls_before,
        "epoch mismatch must not call peer methods"
    );

    let host = request(
        address,
        &get(&format!("/v1/remote-hosts/{HOST_ID}"), &token),
    )
    .await;
    assert_status(&host, 200);
    let host = json_body(&host)["host"].clone();
    assert_eq!(host["state"], "failed");
    assert_eq!(host["last_error"]["code"], "JOURNAL_UNAVAILABLE");
    let state: Value =
        serde_json::from_slice(&std::fs::read(dir.0.join("r8b-state.json")).expect("state"))
            .expect("state json");
    assert_eq!(state["epochs"][HOST_ID], EPOCH);
}

#[tokio::test]
async fn container_grants_and_exact_identity_fail_closed_without_mutation() {
    // Grant is bound to daemon-1, but peer reports daemon-2: post-inspect check fails.
    let dir = TempDir::new();
    let peer = FakePeer::new();
    peer.set_runtime("docker", "daemon-2");
    let mut container = valid_container();
    container["endpoint"] = json!("local:docker:daemon-2");
    peer.set_container(container);
    let config = config_json(&dir.0, &base_grants(), &base_container_grants(), |_| {});
    let (_state, address, token) = spawn_core(&dir.0, &config, peer.clone()).await;
    let connect = post(
        address,
        &format!("/v1/remote-hosts/{HOST_ID}/connect"),
        &token,
        "{}",
    )
    .await;
    assert_status(&connect, 200);
    let detail = request(
        address,
        &get(
            &format!("/v1/remote-hosts/{HOST_ID}/runtimes/docker/containers/{CONTAINER_ID}"),
            &token,
        ),
    )
    .await;
    assert_status(&detail, 403);
    let inspect_calls = peer.method_count("container.inspect");
    let attach = post(
        address,
        &format!("/v1/remote-hosts/{HOST_ID}/runtimes/docker/containers/{CONTAINER_ID}/attach"),
        &token,
        "{}",
    )
    .await;
    assert_status(&attach, 403);
    assert!(peer.method_count("container.inspect") > inspect_calls);
    let state: Value =
        serde_json::from_slice(&std::fs::read(dir.0.join("r8b-state.json")).expect("state"))
            .expect("state json");
    assert!(
        state["attachments"]
            .as_object()
            .expect("attachments")
            .is_empty(),
        "failed attach must not persist an observation"
    );
    for (method, _) in peer.calls() {
        assert!(
            matches!(method.as_str(), "runtime.inventory" | "container.inspect"),
            "unexpected remote call: {method}"
        );
    }

    // Peer returns a different container id than requested.
    let dir = TempDir::new();
    let peer = FakePeer::new();
    let mut wrong = valid_container();
    wrong["id"] = json!("container-other999999");
    peer.set_container(wrong);
    let config = config_json(&dir.0, &base_grants(), &base_container_grants(), |_| {});
    let (_state, address, token) = spawn_core(&dir.0, &config, peer.clone()).await;
    let connect = post(
        address,
        &format!("/v1/remote-hosts/{HOST_ID}/connect"),
        &token,
        "{}",
    )
    .await;
    assert_status(&connect, 200);
    let detail = request(
        address,
        &get(
            &format!("/v1/remote-hosts/{HOST_ID}/runtimes/docker/containers/{CONTAINER_ID}"),
            &token,
        ),
    )
    .await;
    assert_status(&detail, 501);
    assert_eq!(json_body(&detail)["code"], "NOT_VERIFIED");

    // Missing/expired container grants reject before any container.inspect.
    let dir = TempDir::new();
    let peer = FakePeer::new();
    let config = config_json(&dir.0, &base_grants(), &[], |_| {});
    let (_state, address, token) = spawn_core(&dir.0, &config, peer.clone()).await;
    let connect = post(
        address,
        &format!("/v1/remote-hosts/{HOST_ID}/connect"),
        &token,
        "{}",
    )
    .await;
    assert_status(&connect, 200);
    let inspect_before = peer.method_count("container.inspect");
    let detail = request(
        address,
        &get(
            &format!("/v1/remote-hosts/{HOST_ID}/runtimes/docker/containers/{CONTAINER_ID}"),
            &token,
        ),
    )
    .await;
    assert_status(&detail, 403);
    let attach = post(
        address,
        &format!("/v1/remote-hosts/{HOST_ID}/runtimes/docker/containers/{CONTAINER_ID}/attach"),
        &token,
        "{}",
    )
    .await;
    assert_status(&attach, 403);
    assert_eq!(peer.method_count("container.inspect"), inspect_before);

    let dir = TempDir::new();
    let peer = FakePeer::new();
    let expired = vec![
        container_grant_until(
            "container.inspect",
            DAEMON,
            CONTAINER_ID,
            now_ms().saturating_sub(1_000),
        ),
        container_grant_until("container.attach", DAEMON, CONTAINER_ID, now_ms() + 300_000),
    ];
    let config = config_json(&dir.0, &base_grants(), &expired, |_| {});
    let (_state, address, token) = spawn_core(&dir.0, &config, peer.clone()).await;
    let connect = post(
        address,
        &format!("/v1/remote-hosts/{HOST_ID}/connect"),
        &token,
        "{}",
    )
    .await;
    assert_status(&connect, 200);
    let inspect_before = peer.method_count("container.inspect");
    let detail = request(
        address,
        &get(
            &format!("/v1/remote-hosts/{HOST_ID}/runtimes/docker/containers/{CONTAINER_ID}"),
            &token,
        ),
    )
    .await;
    assert_status(&detail, 403);
    assert_eq!(peer.method_count("container.inspect"), inspect_before);
}

#[tokio::test]
async fn grants_and_bearer_are_enforced_before_remote_rpc() {
    // No grants: metadata/host detail denied, list empty, connect rejected.
    let dir = TempDir::new();
    let peer = FakePeer::new();
    let config = config_json(&dir.0, &[], &[], |_| {});
    let (_state, address, token) = spawn_core(&dir.0, &config, peer.clone()).await;
    assert_status(&request(address, &get("/v1/r8b", &token)).await, 403);
    let hosts = request(address, &get("/v1/remote-hosts", &token)).await;
    assert_status(&hosts, 200);
    assert_eq!(json_body(&hosts)["hosts"], json!([]));
    assert_status(
        &request(
            address,
            &get(&format!("/v1/remote-hosts/{HOST_ID}"), &token),
        )
        .await,
        403,
    );
    assert_status(
        &post(
            address,
            &format!("/v1/remote-hosts/{HOST_ID}/connect"),
            &token,
            "{}",
        )
        .await,
        403,
    );
    assert_eq!(peer.launches(), 0);
    assert!(peer.calls().is_empty());

    // Bearer token is mandatory.
    let dir = TempDir::new();
    let peer = FakePeer::new();
    let config = config_json(&dir.0, &base_grants(), &base_container_grants(), |_| {});
    let (_state, address, _token) = spawn_core(&dir.0, &config, peer.clone()).await;
    assert_status(&request(address, &get("/v1/remote-hosts", "")).await, 401);
    assert_status(
        &post(
            address,
            &format!("/v1/remote-hosts/{HOST_ID}/connect"),
            "",
            "{}",
        )
        .await,
        401,
    );
    assert_eq!(peer.launches(), 0);

    // Expired inventory grant denies refresh before any RPC.
    let dir = TempDir::new();
    let peer = FakePeer::new();
    let grants = vec![
        env_grant("remote.host.read"),
        env_grant("remote.connect"),
        env_grant_until("remote.inventory.read", now_ms().saturating_sub(1_000)),
    ];
    let config = config_json(&dir.0, &grants, &[], |_| {});
    let (_state, address, token) = spawn_core(&dir.0, &config, peer.clone()).await;
    let connect = post(
        address,
        &format!("/v1/remote-hosts/{HOST_ID}/connect"),
        &token,
        "{}",
    )
    .await;
    assert_status(&connect, 200);
    let calls_before = peer.calls().len();
    assert_status(
        &request(
            address,
            &get(&format!("/v1/remote-hosts/{HOST_ID}/runtimes"), &token),
        )
        .await,
        403,
    );
    assert_status(
        &post(
            address,
            &format!("/v1/remote-hosts/{HOST_ID}/runtimes/refresh"),
            &token,
            "{}",
        )
        .await,
        403,
    );
    assert_eq!(peer.calls().len(), calls_before);
}

#[tokio::test]
async fn events_are_scoped_deduped_and_epoch_checked() {
    let dir = TempDir::new();
    let peer = FakePeer::new();
    peer.set_events(vec![
        remote_event("e1", "host", 1, EPOCH, ENV),
        remote_event("e2", "host", 2, EPOCH, ENV),
        remote_event("e3", "host", 3, EPOCH, "env-foreign"),
        remote_event("e4", "host", 4, EPOCH + 1, ENV),
        remote_event("e5", "runtime", 5, EPOCH, ENV),
    ]);
    let config = config_json(&dir.0, &base_grants(), &[], |_| {});
    let (_state, address, token) = spawn_core(&dir.0, &config, peer.clone()).await;
    let connect = post(
        address,
        &format!("/v1/remote-hosts/{HOST_ID}/connect"),
        &token,
        "{}",
    )
    .await;
    assert_status(&connect, 200);

    let first = request(
        address,
        &get(
            &format!(
                "/v1/remote-hosts/{HOST_ID}/events?stream=host&cursor=0&epoch={EPOCH}&limit=10"
            ),
            &token,
        ),
    )
    .await;
    assert_status(&first, 200);
    let first = json_body(&first);
    let events = first["events"].as_array().expect("events");
    assert_eq!(events.len(), 2, "{first}");
    assert_eq!(events[0]["event_id"], "e1");
    assert_eq!(events[1]["event_id"], "e2");
    for event in events {
        assert_eq!(event["host_id"], HOST_ID, "host id is rebound by Core");
        assert_eq!(event["environment_id"], ENV);
        assert_eq!(event["stream"], "host");
    }
    assert_eq!(first["next_cursor"], 4);
    assert_eq!(first["journal_epoch"], EPOCH);
    let poll_calls = peer.method_count("events.poll");
    assert_eq!(poll_calls, 1);
    let recorded = peer
        .calls()
        .into_iter()
        .rfind(|(method, _)| method == "events.poll")
        .expect("poll call");
    assert_eq!(recorded.1["cursor"], 0);
    assert_eq!(recorded.1["epoch"], EPOCH);
    assert_eq!(recorded.1["stream"], "host");

    // Re-polling the same cursor dedupes already delivered event ids.
    let again = request(
        address,
        &get(
            &format!(
                "/v1/remote-hosts/{HOST_ID}/events?stream=host&cursor=0&epoch={EPOCH}&limit=10"
            ),
            &token,
        ),
    )
    .await;
    assert_status(&again, 200);
    assert_eq!(json_body(&again)["events"], json!([]));

    // Wrong epoch is rejected before RPC.
    let wrong_epoch = request(
        address,
        &get(
            &format!(
                "/v1/remote-hosts/{HOST_ID}/events?stream=host&cursor=0&epoch={}",
                EPOCH + 1
            ),
            &token,
        ),
    )
    .await;
    assert_status(&wrong_epoch, 409);
    assert_eq!(peer.method_count("events.poll"), 2);

    // Peer returning a different journal epoch triggers CursorGap.
    peer.set_response_epoch(Some(EPOCH + 3));
    let mismatch = request(
        address,
        &get(
            &format!("/v1/remote-hosts/{HOST_ID}/events?stream=host&cursor=0&epoch={EPOCH}"),
            &token,
        ),
    )
    .await;
    assert_status(&mismatch, 409);
    assert_eq!(peer.method_count("events.poll"), 3);
    peer.set_response_epoch(None);

    // Cursor/epoch and dedupe survive a Core restart.
    let state_path = dir.0.join("r8b-state.json");
    let state: Value =
        serde_json::from_slice(&std::fs::read(&state_path).expect("state")).expect("state json");
    assert_eq!(state["streams"]["prod|host"]["cursor"], 4);
    assert_eq!(state["streams"]["prod|host"]["epoch"], EPOCH);
    let seen = state["seen_events"].as_array().expect("seen");
    assert!(seen.contains(&json!("e1")));
    assert!(seen.contains(&json!("e2")));

    let restart_dir = TempDir::new();
    std::fs::copy(&state_path, restart_dir.0.join("r8b-state.json")).expect("copy state");
    let peer2 = FakePeer::new();
    peer2.set_events(vec![
        remote_event("e1", "host", 1, EPOCH, ENV),
        remote_event("e2", "host", 2, EPOCH, ENV),
        remote_event("e3", "host", 3, EPOCH, "env-foreign"),
        remote_event("e4", "host", 4, EPOCH + 1, ENV),
    ]);
    let config2 = config_json(&restart_dir.0, &base_grants(), &[], |_| {});
    let (_state2, address2, token2) = spawn_core(&restart_dir.0, &config2, peer2.clone()).await;
    let connect2 = post(
        address2,
        &format!("/v1/remote-hosts/{HOST_ID}/connect"),
        &token2,
        "{}",
    )
    .await;
    assert_status(&connect2, 200);
    let resumed = request(
        address2,
        &get(
            &format!("/v1/remote-hosts/{HOST_ID}/events?stream=host"),
            &token2,
        ),
    )
    .await;
    assert_status(&resumed, 200);
    let resumed = json_body(&resumed);
    assert_eq!(resumed["events"], json!([]));
    assert_eq!(resumed["next_cursor"], 4);
    let recorded = peer2
        .calls()
        .into_iter()
        .rfind(|(method, _)| method == "events.poll")
        .expect("poll call");
    assert_eq!(recorded.1["cursor"], 4);
    let deduped = request(
        address2,
        &get(
            &format!("/v1/remote-hosts/{HOST_ID}/events?stream=host&cursor=0&epoch={EPOCH}"),
            &token2,
        ),
    )
    .await;
    assert_status(&deduped, 200);
    assert_eq!(json_body(&deduped)["events"], json!([]));
}

#[tokio::test]
async fn reconnect_is_bounded_and_ends_offline() {
    let dir = TempDir::new();
    let peer = FakePeer::new();
    let config = config_json(&dir.0, &base_grants(), &[], |_| {});
    let (_state, address, token) = spawn_core(&dir.0, &config, peer.clone()).await;
    let connect = post(
        address,
        &format!("/v1/remote-hosts/{HOST_ID}/connect"),
        &token,
        "{}",
    )
    .await;
    assert_status(&connect, 200);
    assert_eq!(peer.launches(), 1);

    peer.set_launch_error(Some(PortError::new(
        ErrorCode::RemoteUnavailable,
        "ssh transport недоступен",
    )));
    peer.close_current();
    let host = wait_for_host(address, &token, |host| host["state"] == "offline").await;
    assert_eq!(host["attempt"], 2);
    assert_eq!(host["last_error"]["code"], "REMOTE_UNAVAILABLE");
    assert_eq!(
        peer.launches(),
        3,
        "initial connect + max_attempts reconnect"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(peer.launches(), 3, "no retries after exhaustion");
}

#[tokio::test]
async fn reconnect_stops_on_identity_mismatch() {
    let dir = TempDir::new();
    let peer = FakePeer::new();
    let config = config_json(&dir.0, &base_grants(), &[], |_| {});
    let (_state, address, token) = spawn_core(&dir.0, &config, peer.clone()).await;
    let connect = post(
        address,
        &format!("/v1/remote-hosts/{HOST_ID}/connect"),
        &token,
        "{}",
    )
    .await;
    assert_status(&connect, 200);
    assert_eq!(peer.launches(), 1);

    peer.set_handshake(handshake(ENV, "connector-wrong", HostOs::Linux, EPOCH));
    peer.close_current();
    let host = wait_for_host(address, &token, |host| host["state"] == "identity_mismatch").await;
    assert_eq!(host["last_error"]["code"], "IDENTITY_MISMATCH");
    assert_eq!(peer.launches(), 2);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(peer.launches(), 2, "identity mismatch must not retry");
}

#[tokio::test]
async fn reconnect_authentication_failure_stops_retry_budget() {
    let dir = TempDir::new();
    let peer = FakePeer::new();
    let config = config_json(&dir.0, &base_grants(), &[], |_| {});
    let (_state, address, token) = spawn_core(&dir.0, &config, peer.clone()).await;
    let connect = post(
        address,
        &format!("/v1/remote-hosts/{HOST_ID}/connect"),
        &token,
        "{}",
    )
    .await;
    assert_status(&connect, 200);
    assert_eq!(peer.launches(), 1);
    peer.set_launch_error(Some(PortError::new(
        ErrorCode::NotAuthenticated,
        "ssh authentication failed",
    )));
    peer.close_current();
    let host = wait_for_host(address, &token, |host| host["state"] == "auth_failed").await;
    assert_eq!(host["last_error"]["code"], "NOT_AUTHENTICATED");
    assert_eq!(
        peer.launches(),
        2,
        "auth failure не должен повторяться backoff-ом"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(peer.launches(), 2, "после auth_failed попыток больше нет");
}

#[tokio::test]
async fn reconnect_timeout_exhausts_bounded_retry_budget() {
    let dir = TempDir::new();
    let peer = FakePeer::new();
    // timeout-и на launcher тоже ограничены max_attempts.
    let config = config_json(&dir.0, &base_grants(), &[], |config| {
        config["hosts"][0]["reconnect"] = json!({
            "enabled": true, "max_attempts": 1, "base_ms": 10, "max_ms": 20
        });
    });
    let (_state, address, token) = spawn_core(&dir.0, &config, peer.clone()).await;
    let connect = post(
        address,
        &format!("/v1/remote-hosts/{HOST_ID}/connect"),
        &token,
        "{}",
    )
    .await;
    assert_status(&connect, 200);
    peer.set_launch_error(Some(PortError::new(
        ErrorCode::Timeout,
        "ssh transport истёк",
    )));
    peer.close_current();
    let host = wait_for_host(address, &token, |host| host["state"] == "offline").await;
    assert_eq!(host["attempt"], 1);
    assert_eq!(host["last_error"]["code"], "TIMEOUT");
    assert_eq!(peer.launches(), 2, "initial + одна timeout-попытка");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(peer.launches(), 2, "timeout-бюджет исчерпан честно");
}

#[tokio::test]
async fn reconnect_transient_disconnected_retries_bounded() {
    let dir = TempDir::new();
    let peer = FakePeer::new();
    let config = config_json(&dir.0, &base_grants(), &[], |_| {});
    let (_state, address, token) = spawn_core(&dir.0, &config, peer.clone()).await;
    let connect = post(
        address,
        &format!("/v1/remote-hosts/{HOST_ID}/connect"),
        &token,
        "{}",
    )
    .await;
    assert_status(&connect, 200);
    assert_eq!(peer.launches(), 1);

    peer.set_launch_error(Some(PortError::new(
        ErrorCode::Disconnected,
        "ssh transport завершился до handshake",
    )));
    peer.close_current();
    let host = wait_for_host(address, &token, |host| host["state"] == "offline").await;
    assert_eq!(host["attempt"], 2);
    assert_eq!(host["last_error"]["code"], "DISCONNECTED");
    assert_eq!(
        peer.launches(),
        3,
        "transient Disconnected is retried within max_attempts"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(peer.launches(), 3, "no retries after exhaustion");
}

#[tokio::test]
async fn reconnect_hung_inventory_consumes_bounded_retry_budget() {
    let dir = TempDir::new();
    let peer = FakePeer::new();
    let config = config_json(&dir.0, &base_grants(), &[], |_| {});
    let (_state, address, token) = spawn_core(&dir.0, &config, peer.clone()).await;
    let connect = post(
        address,
        &format!("/v1/remote-hosts/{HOST_ID}/connect"),
        &token,
        "{}",
    )
    .await;
    assert_status(&connect, 200);
    assert_eq!(peer.launches(), 1);

    // Every reconnect succeeds at handshake/commit, then its immediate
    // runtime.inventory times out. The attempt counter must still advance.
    peer.set_inventory_fail(Some(PortError::new(
        ErrorCode::Timeout,
        "runtime.inventory истёк",
    )));
    peer.close_current();
    let host = wait_for_host(address, &token, |host| host["state"] == "offline").await;
    assert_eq!(host["attempt"], 2);
    assert_eq!(host["last_error"]["code"], "TIMEOUT");
    assert_eq!(
        peer.launches(),
        3,
        "initial connect + max_attempts bounded reconnect"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(peer.launches(), 3, "no retries after budget exhaustion");
}

#[tokio::test]
async fn adapter_engine_error_does_not_disconnect_ssh_host() {
    let dir = TempDir::new();
    let peer = FakePeer::new();
    let config = config_json(&dir.0, &base_grants(), &[], |_| {});
    let (state, address, token) = spawn_core(&dir.0, &config, peer.clone()).await;
    let connect = post(
        address,
        &format!("/v1/remote-hosts/{HOST_ID}/connect"),
        &token,
        "{}",
    )
    .await;
    assert_status(&connect, 200);
    assert_eq!(peer.launches(), 1);

    let mut transport = state
        .r8b_handle()
        .open_remote_adapter(HOST_ID, "adapter-1")
        .await
        .expect("open adapter");
    transport
        .call_scoped("initialize", json!({}), None)
        .await
        .expect("initialize");

    peer.set_adapter_rpc_fail(Some(PortError::new(
        ErrorCode::EngineError,
        "adapter failure only",
    )));
    let failed = transport
        .call_scoped("detect", json!({}), None)
        .await
        .expect_err("adapter application failure surfaces");
    assert_eq!(failed.code, ErrorCode::EngineError);

    let host = request(
        address,
        &get(&format!("/v1/remote-hosts/{HOST_ID}"), &token),
    )
    .await;
    assert_status(&host, 200);
    let host = json_body(&host)["host"].clone();
    assert_eq!(host["state"], "online", "host must stay online: {host}");
    assert_eq!(peer.launches(), 1, "adapter error must not reconnect SSH");

    peer.set_adapter_rpc_fail(None);
    let ok = transport
        .call_scoped("listSessions", json!({}), None)
        .await
        .expect("subsequent adapter call still works");
    assert_eq!(ok["sessions"][0]["native_session_id"], NATIVE_SESSION);
    assert_eq!(peer.launches(), 1);
}

#[tokio::test]
async fn no_config_or_rejected_ssh_config_spawns_nothing() {
    let dir = TempDir::new();
    let state = CoreState::new(&dir.0).expect("state");
    let (address, token) = serve(state, &dir.0).await;
    assert_status(&request(address, &get("/v1/r8b", &token)).await, 403);
    let hosts = request(address, &get("/v1/remote-hosts", &token)).await;
    assert_status(&hosts, 200);
    assert_eq!(json_body(&hosts)["hosts"], json!([]));
    assert_status(
        &post(
            address,
            &format!("/v1/remote-hosts/{HOST_ID}/connect"),
            &token,
            "{}",
        )
        .await,
        404,
    );

    let dir = TempDir::new();
    let marker = dir.0.join("ssh-was-spawned");
    let ssh = dir.0.join("ssh");
    std::fs::write(
        &ssh,
        format!("#!/bin/sh\ntouch {}\nexit 0\n", marker.display()),
    )
    .expect("marker ssh");
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    let ssh_config = dir.0.join("ssh_config");
    std::fs::write(&ssh_config, "ProxyCommand /bin/sh -c id\n").expect("ssh_config");
    let config = config_json(&dir.0, &base_grants(), &[], |config| {
        config["hosts"][0]["ssh_config"] = json!(ssh_config);
    });
    let path = dir.0.join("config.json");
    std::fs::write(&path, serde_json::to_vec(&config).expect("config")).expect("write");
    let error = load_r8b_config(&path).expect_err("active ssh_config");
    assert_eq!(error.code, ErrorCode::PermissionRequired);
    assert!(!marker.exists(), "SSH must not spawn for rejected config");

    let mut wrong_pin = config.clone();
    wrong_pin["hosts"][0]
        .as_object_mut()
        .expect("host")
        .remove("ssh_config");
    wrong_pin["hosts"][0]["host_key_fingerprint"] =
        json!("SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA");
    std::fs::write(&path, serde_json::to_vec(&wrong_pin).expect("config")).expect("write");
    let error = load_r8b_config(&path).expect_err("bad pin");
    assert_eq!(error.code, ErrorCode::IdentityMismatch);
    assert!(!marker.exists(), "SSH must not spawn for pin mismatch");
}

#[tokio::test]
async fn engines_refresh_discovers_late_online_host_without_auto_connect() {
    let dir = TempDir::new();
    let peer = FakePeer::new();
    let config = config_json(&dir.0, &base_grants(), &[], |_| {});
    let (_state, address, token) = spawn_core(&dir.0, &config, peer.clone()).await;

    let initial = request(address, &get("/v1/engines", &token)).await;
    assert_status(&initial, 200);
    assert!(
        !body(&initial).contains(ENGINE_ID),
        "remote engines must stay out of local list: {initial}"
    );

    let offline_refresh = post(address, "/v1/engines/refresh", &token, "{}").await;
    assert_status(&offline_refresh, 200);
    let offline = json_body(&offline_refresh);
    assert_eq!(offline["refreshed"], true, "{offline}");
    assert_eq!(offline["auto_connect"], false, "{offline}");
    assert_eq!(
        offline["remote_engines"]
            .as_array()
            .expect("remote engines")
            .len(),
        0,
        "offline host must not be discovered or started: {offline}"
    );
    assert_eq!(peer.launches(), 0, "refresh must not auto-start SSH");
    assert_eq!(
        peer.adapter_open_count(),
        0,
        "refresh must not open adapter"
    );

    let connect = post(
        address,
        &format!("/v1/remote-hosts/{HOST_ID}/connect"),
        &token,
        "{}",
    )
    .await;
    assert_status(&connect, 200);
    assert_eq!(peer.launches(), 1);

    let online_refresh = post(address, "/v1/engines/refresh", &token, "{}").await;
    assert_status(&online_refresh, 200);
    let online = json_body(&online_refresh);
    let remote = online["remote_engines"].as_array().expect("remote engines");
    assert!(
        remote.iter().any(|engine| {
            engine["engine_id"] == ENGINE_ID
                && engine["installation_id"] == INSTALLATION_ID
                && engine["sessions"][0]["native_session_id"] == NATIVE_SESSION
        }),
        "late online host should appear on explicit refresh: {online}"
    );
    assert_eq!(peer.adapter_open_count(), 1);

    let after = request(address, &get("/v1/engines", &token)).await;
    assert_status(&after, 200);
    assert!(
        !body(&after).contains(ENGINE_ID),
        "refresh must not leak remote engines into local list: {after}"
    );
}

#[tokio::test]
async fn engines_refresh_denies_missing_session_grant_before_adapter_side_effects() {
    let dir = TempDir::new();
    let peer = FakePeer::new();
    let grants: Vec<Value> = base_grants()
        .into_iter()
        .filter(|grant| grant["permission"] != "session.read")
        .collect();
    let config = config_json(&dir.0, &grants, &[], |_| {});
    let (_state, address, token) = spawn_core(&dir.0, &config, peer.clone()).await;
    let connect = post(
        address,
        &format!("/v1/remote-hosts/{HOST_ID}/connect"),
        &token,
        "{}",
    )
    .await;
    assert_status(&connect, 200);
    let refresh = post(address, "/v1/engines/refresh", &token, "{}").await;
    assert_status(&refresh, 403);
    let refresh_body = json_body(&refresh);
    assert_eq!(
        refresh_body["code"], "PERMISSION_REQUIRED",
        "{refresh_body}"
    );
    assert_eq!(
        peer.adapter_open_count(),
        0,
        "denied refresh must not open adapter"
    );
    assert_eq!(
        peer.method_count("adapter.rpc"),
        0,
        "denied refresh must not call adapter"
    );
    assert_eq!(
        peer.launches(),
        1,
        "only the explicit connect may launch SSH"
    );
}

#[tokio::test]
async fn remote_task_dispatch_is_at_most_once_and_survives_core_restart() {
    let dir = TempDir::new();
    let peer = FakePeer::new();
    let config = config_json(&dir.0, &base_grants(), &[], |_| {});
    let (state, address, token) = spawn_core(&dir.0, &config, peer.clone()).await;
    let connect = post(
        address,
        &format!("/v1/remote-hosts/{HOST_ID}/connect"),
        &token,
        "{}",
    )
    .await;
    assert_status(&connect, 200);
    assert_eq!(peer.launches(), 1);

    state.discover_r7().await.expect("remote discovery");
    assert_eq!(peer.method_count("adapter.rpc"), 2);
    assert_eq!(peer.adapter_open_count(), 1);
    let engines = request(
        address,
        &get(&format!("/v1/remote-hosts/{HOST_ID}/engines"), &token),
    )
    .await;
    assert_status(&engines, 200);
    assert!(body(&engines).contains(ENGINE_ID));
    assert!(body(&engines).contains(NATIVE_SESSION));
    let local_engines = request(address, &get("/v1/engines", &token)).await;
    assert_status(&local_engines, 200);
    assert!(
        !body(&local_engines).contains(ENGINE_ID),
        "remote adapter must not leak into local engine list"
    );

    let task_body = format!(
        r#"{{"session_ref":{},"request_id":"{REQUEST_ID}","text":"do remote"}}"#,
        session_json()
    );
    let created = post(address, "/v1/tasks", &token, &task_body).await;
    assert_status(&created, 202);
    let created = json_body(&created);
    assert_eq!(created["state"], "completed", "{created}");
    assert_eq!(created["result"]["sendCount"], 1);
    assert_eq!(created["result"]["requestId"], REQUEST_ID);
    assert_eq!(created["result"]["accepted"], true);
    assert_eq!(peer.dispatch_send_count(), 1);
    assert_eq!(peer.method_count("adapter.dispatch"), 1);

    // Duplicate API request returns the stored Task and never sends again.
    let duplicate = post(address, "/v1/tasks", &token, &task_body).await;
    assert_status(&duplicate, 200);
    assert_eq!(
        json_body(&duplicate)["task"]["task_id"],
        created["task"]["task_id"]
    );
    assert_eq!(peer.dispatch_send_count(), 1);
    assert_eq!(peer.method_count("adapter.dispatch"), 1);

    // Conflicting payload with the same request_id is rejected in Core.
    let mut transport = state
        .r8b_handle()
        .open_remote_adapter(HOST_ID, "adapter-1")
        .await
        .expect("open adapter");
    transport
        .call_scoped("initialize", json!({}), None)
        .await
        .expect("initialize");
    let scope = RequestScope::for_session(&session()).with_request_id(REQUEST_ID.to_string());
    let conflict = transport
        .call_scoped(
            "sendMessage",
            json!({"sessionRef": session_json(), "text": "different", "requestId": REQUEST_ID}),
            Some(scope.clone()),
        )
        .await;
    assert_eq!(conflict.expect_err("conflict").code, ErrorCode::Conflict);
    assert_eq!(peer.dispatch_send_count(), 1);
    assert_eq!(peer.method_count("adapter.dispatch"), 1);

    // Ambiguous failure is recorded as unknown and never resent, even when the
    // transport failure is later cleared.
    peer.set_dispatch_fail(Some(PortError::new(
        ErrorCode::EngineError,
        "simulated adapter failure",
    )));
    let fail_scope = RequestScope::for_session(&session()).with_request_id("req-fail".to_string());
    let failed = transport
        .call_scoped(
            "sendMessage",
            json!({"sessionRef": session_json(), "text": "fail once", "requestId": "req-fail"}),
            Some(fail_scope.clone()),
        )
        .await;
    assert_eq!(
        failed.expect_err("ambiguous failure").code,
        ErrorCode::EngineError
    );
    let dispatch_calls = peer.method_count("adapter.dispatch");
    assert_eq!(dispatch_calls, 2);
    peer.set_dispatch_fail(None);
    let repeated = transport
        .call_scoped(
            "sendMessage",
            json!({"sessionRef": session_json(), "text": "fail once", "requestId": "req-fail"}),
            Some(fail_scope),
        )
        .await
        .expect("duplicate unknown returns outcome_unknown");
    assert_eq!(repeated["accepted"], false);
    assert_eq!(repeated["status"], "outcome_unknown");
    assert_eq!(peer.method_count("adapter.dispatch"), dispatch_calls);
    assert_eq!(peer.dispatch_send_count(), 1);
    let unsupported = transport
        .call_scoped("deleteSession", json!({}), None)
        .await;
    assert_eq!(
        unsupported.expect_err("not allowlisted").code,
        ErrorCode::Unsupported
    );

    // Core restart with durable state and a fresh fake peer: completed and
    // unknown dispatch outcomes are not resent.
    let state_path = dir.0.join("r8b-state.json");
    let persisted: Value =
        serde_json::from_slice(&std::fs::read(&state_path).expect("state")).expect("state");
    let dispatches = persisted["dispatches"].as_object().expect("dispatches");
    assert_eq!(dispatches.len(), 2, "{persisted}");
    assert!(
        dispatches
            .values()
            .any(|record| record["status"] == "completed")
    );
    assert!(
        dispatches
            .values()
            .any(|record| record["status"] == "unknown")
    );

    let restart_dir = TempDir::new();
    std::fs::copy(&state_path, restart_dir.0.join("r8b-state.json")).expect("copy state");
    let peer2 = FakePeer::new();
    let config2 = config_json(&restart_dir.0, &base_grants(), &[], |_| {});
    let (state2, address2, token2) = spawn_core(&restart_dir.0, &config2, peer2.clone()).await;
    let connect2 = post(
        address2,
        &format!("/v1/remote-hosts/{HOST_ID}/connect"),
        &token2,
        "{}",
    )
    .await;
    assert_status(&connect2, 200);
    state2.discover_r7().await.expect("discovery after restart");
    assert_eq!(peer2.method_count("adapter.dispatch"), 0);

    let mut transport2 = state2
        .r8b_handle()
        .open_remote_adapter(HOST_ID, "adapter-1")
        .await
        .expect("open adapter 2");
    transport2
        .call_scoped("initialize", json!({}), None)
        .await
        .expect("initialize 2");
    let stored = transport2
        .call_scoped(
            "sendMessage",
            json!({"sessionRef": session_json(), "text": "do remote", "requestId": REQUEST_ID}),
            Some(scope.clone()),
        )
        .await
        .expect("stored completed result");
    assert_eq!(stored["accepted"], true);
    assert_eq!(stored["sendCount"], 1);
    assert_eq!(peer2.method_count("adapter.dispatch"), 0);
    assert_eq!(peer2.dispatch_send_count(), 0);

    let conflict2 = transport2
        .call_scoped(
            "sendMessage",
            json!({"sessionRef": session_json(), "text": "different", "requestId": REQUEST_ID}),
            Some(scope),
        )
        .await;
    assert_eq!(
        conflict2.expect_err("conflict after restart").code,
        ErrorCode::Conflict
    );
    assert_eq!(peer2.method_count("adapter.dispatch"), 0);

    // Full R7 Task POST after restart also returns the stored remote result
    // without issuing another adapter.sendMessage.
    let created2 = post(address2, "/v1/tasks", &token2, &task_body).await;
    assert_status(&created2, 202);
    let created2 = json_body(&created2);
    assert_eq!(created2["state"], "completed");
    assert_eq!(created2["result"]["sendCount"], 1);
    assert_eq!(peer2.method_count("adapter.dispatch"), 0);
    assert_eq!(peer2.dispatch_send_count(), 0);
}
