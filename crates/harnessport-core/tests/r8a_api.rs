//! R8a headless integration: local runtime providers, external observe/attach,
//! ExecutionProfile validation, owned sandbox lifecycle and approval gating.
//!
//! Реальные docker/podman не вызываются: executor фиксирует точные планы.

use async_trait::async_trait;
use harnessport_core::api::{CoreState, InventorySnapshot, build_router};
use harnessport_core::r8a::{
    ExecutionProfile, MountPolicy, R8aConfig, RuntimeGrant, RuntimeTestMode, SandboxState,
};
use harnessport_environments::command::{CommandOutput, CommandRunner};
use harnessport_protocol::errors::{ErrorCode, PortError};
use harnessport_protocol::identity::{
    EngineInstallationRef, EnvironmentDescriptor, EnvironmentId, EnvironmentKind, EnvironmentState,
    HostOs, SessionRef,
};
use harnessport_protocol::task::{
    TASK_ACCEPTED, TASK_CANCELED, TASK_COMPLETED, TASK_DISCONNECTED, TASK_FAILED, TASK_UNKNOWN,
    TaskRecord, TaskRef,
};
use harnessport_runtimes::{
    ActionOutcome, ActionPlan, CertifiedRuntimeExecutor, ContainerCandidate, ContainerExecutor,
    ContainerState, Control, InspectedContainer, OperatorExecutor, Origin, PlanAction,
    RuntimeInventory, RuntimeKind,
};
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
            .join(".harnessport-r8a-tests");
        #[cfg(not(windows))]
        let base = std::env::temp_dir();
        let path = base.join(format!(
            "harnessport-r8a-api-{}-{}-{}",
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

fn env() -> EnvironmentId {
    EnvironmentId::new("env-host").expect("env")
}

fn profile(id: &str) -> ExecutionProfile {
    let mut profile =
        ExecutionProfile::basic(format!("ghcr.io/acme/sandbox@sha256:{}", "a".repeat(64)));
    profile.id = id.to_string();
    profile
}

#[derive(Default)]
struct FixtureExecutor {
    plans: Mutex<Vec<ActionPlan>>,
    counter: Mutex<u32>,
}

#[async_trait]
impl ContainerExecutor for FixtureExecutor {
    async fn execute(&self, plan: &ActionPlan) -> Result<ActionOutcome, PortError> {
        self.plans.lock().expect("plans").push(plan.clone());
        if plan.action == PlanAction::Create {
            let mut counter = self.counter.lock().expect("counter");
            *counter += 1;
            return Ok(ActionOutcome {
                action: plan.action,
                container_id: Some(format!("ctr-{counter}")),
                detail: "fixture create".to_string(),
            });
        }
        Ok(ActionOutcome {
            action: plan.action,
            container_id: plan.container_id.clone(),
            detail: "fixture ok".to_string(),
        })
    }
}

struct SlowExecutor {
    inner: Arc<FixtureExecutor>,
    delay: tokio::time::Duration,
}

#[async_trait]
impl ContainerExecutor for SlowExecutor {
    async fn execute(&self, plan: &ActionPlan) -> Result<ActionOutcome, PortError> {
        tokio::time::sleep(self.delay).await;
        self.inner.execute(plan).await
    }
}

fn inventory() -> InventorySnapshot {
    InventorySnapshot {
        environments: Vec::new(),
        runtimes: RuntimeInventory {
            runtimes: Vec::new(),
            containers: vec![ContainerCandidate {
                id: "abc123".to_string(),
                name: "dsh-agent".to_string(),
                image: "ghcr.io/acme/dsh:1".to_string(),
                state: ContainerState::Running,
                runtime_kind: RuntimeKind::Docker,
                endpoint: "unix:///var/run/docker.sock".to_string(),
                origin: Origin::External,
                control: Control::Observe,
                engine_candidates: vec!["dsh".to_string()],
                labels: Default::default(),
            }],
        },
    }
}

fn grants() -> Vec<RuntimeGrant> {
    [
        "container.probe",
        "container.attach",
        "container.inspect",
        "sandbox.create",
        "sandbox.approve",
        "sandbox.stop",
        "sandbox.remove",
        "sandbox.reconcile",
    ]
    .into_iter()
    .map(|permission| RuntimeGrant {
        permission: permission.to_string(),
        environment_id: env(),
        container_id: None,
        task_id: None,
    })
    .collect()
}

/// Каждый тест получает собственный временный root: mount policy не должна
/// зависеть от пути разработчика и обязана быть переносимой между
/// Windows/macOS/Linux.
fn mount_root(dir: &std::path::Path) -> PathBuf {
    dir.to_path_buf()
}

async fn start(
    dir: &std::path::Path,
    profile_list: Vec<ExecutionProfile>,
    executor: Arc<dyn ContainerExecutor>,
    grants: Vec<RuntimeGrant>,
) -> (CoreState, SocketAddr, String) {
    let root = mount_root(dir);
    start_full(
        dir,
        profile_list,
        executor,
        grants,
        MountPolicy {
            allowed_roots: vec![root],
        },
    )
    .await
}

async fn start_full(
    dir: &std::path::Path,
    profile_list: Vec<ExecutionProfile>,
    executor: Arc<dyn ContainerExecutor>,
    grants: Vec<RuntimeGrant>,
    mount_policy: MountPolicy,
) -> (CoreState, SocketAddr, String) {
    let (state, address, token, server) =
        start_full_with_server(dir, profile_list, executor, grants, mount_policy).await;
    std::mem::forget(server);
    (state, address, token)
}

async fn start_full_with_server(
    dir: &std::path::Path,
    profile_list: Vec<ExecutionProfile>,
    executor: Arc<dyn ContainerExecutor>,
    grants: Vec<RuntimeGrant>,
    mount_policy: MountPolicy,
) -> (CoreState, SocketAddr, String, tokio::task::JoinHandle<()>) {
    let state = CoreState::new(dir).expect("state");
    state.set_inventory(inventory());
    state.set_r8a_config(R8aConfig {
        executor,
        mount_policy,
        profiles: profile_list,
        grants,
        runtime_test_mode: None,
        runtime_sockets: harnessport_runtimes::default_runtime_socket_paths(),
        execution_timeout: std::time::Duration::from_secs(120),
        inspect_timeout: std::time::Duration::from_secs(15),
    });
    let token = std::fs::read_to_string(dir.join("api-token"))
        .expect("token")
        .trim()
        .to_string();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("addr");
    let router = build_router(state.clone());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (state, address, token, server)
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

fn send(method: &str, path: &str, token: &str, body: &str) -> String {
    format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn body(response: &str) -> &str {
    response
        .split_once("\r\n\r\n")
        .map(|(_, body)| body)
        .unwrap_or("")
}

#[tokio::test]
async fn r8a_requires_auth_and_reports_provider_availability() {
    let dir = TempDir::new();
    let (_state, address, token) = start(
        &dir.0,
        vec![profile("sandbox-basic")],
        Arc::new(FixtureExecutor::default()),
        grants(),
    )
    .await;
    let anonymous = request(address, &get("/v1/runtime-providers", "wrong")).await;
    assert!(anonymous.starts_with("HTTP/1.1 401"), "{anonymous}");
    let response = request(address, &get("/v1/runtime-providers", &token)).await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let value: serde_json::Value = serde_json::from_str(body(&response)).expect("json");
    let kinds: Vec<&str> = value["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| item["kind"].as_str().expect("kind"))
        .collect();
    assert!(
        kinds.contains(&"docker") && kinds.contains(&"podman"),
        "{response}"
    );
    assert!(response.contains("NOT_VERIFIED"), "{response}");
}

#[tokio::test]
async fn r8a_external_attach_is_granted_and_observe_only() {
    let dir = TempDir::new();
    let (state, address, token) = start(
        &dir.0,
        vec![profile("sandbox-basic")],
        Arc::new(FixtureExecutor::default()),
        Vec::new(),
    )
    .await;
    let attach_body = r#"{"runtime":"docker","environment_id":"env-host"}"#;
    let denied = request(
        address,
        &send("POST", "/v1/containers/abc123/attach", &token, attach_body),
    )
    .await;
    assert!(denied.starts_with("HTTP/1.1 403"), "{denied}");

    state.set_r8a_config(R8aConfig {
        executor: Arc::new(FixtureExecutor::default()),
        mount_policy: MountPolicy::default(),
        profiles: vec![profile("sandbox-basic")],
        grants: grants(),
        runtime_test_mode: None,
        runtime_sockets: harnessport_runtimes::default_runtime_socket_paths(),
        execution_timeout: std::time::Duration::from_secs(120),
        inspect_timeout: std::time::Duration::from_secs(15),
    });
    let attached = request(
        address,
        &send("POST", "/v1/containers/abc123/attach", &token, attach_body),
    )
    .await;
    assert!(attached.starts_with("HTTP/1.1 200"), "{attached}");
    assert!(attached.contains("lifecycle_untouched"), "{attached}");
    assert_eq!(state.r8a_snapshot().attachments.len(), 1);

    // Detach also requires the scoped container.attach grant.
    let mut no_attach = grants();
    no_attach.retain(|grant| grant.permission != "container.attach");
    let mut restricted = test_config(&dir.0, Arc::new(FixtureExecutor::default()), None);
    restricted.grants = no_attach;
    state.set_r8a_config(restricted);
    let denied_detach = detach(address, &token).await;
    assert!(denied_detach.starts_with("HTTP/1.1 403"), "{denied_detach}");
    assert_eq!(
        state.r8a_snapshot().attachments.len(),
        1,
        "attachment must remain without container.attach grant"
    );
    state.set_r8a_config(test_config(
        &dir.0,
        Arc::new(FixtureExecutor::default()),
        None,
    ));

    let detached = request(
        address,
        &send(
            "POST",
            "/v1/containers/abc123/attach",
            &token,
            r#"{"runtime":"docker","environment_id":"env-host"}"#,
        ),
    )
    .await;
    assert!(detached.starts_with("HTTP/1.1 200"), "{detached}");
    let _ = detach(address, &token).await;
    assert!(state.r8a_snapshot().attachments.is_empty());
}

async fn detach(address: SocketAddr, token: &str) -> String {
    let body = r#"{"runtime":"docker","environment_id":"env-host"}"#;
    request(
        address,
        &send("DELETE", "/v1/containers/abc123/attach", token, body),
    )
    .await
}

#[tokio::test]
async fn r8a_probe_plan_is_granted_but_never_executed() {
    let dir = TempDir::new();
    let executor = Arc::new(FixtureExecutor::default());
    let (state, address, token) = start(
        &dir.0,
        vec![profile("sandbox-basic")],
        executor.clone(),
        grants(),
    )
    .await;
    let body = r#"{"environment_id":"env-host","engine":"dsh"}"#;
    let response = request(
        address,
        &send("POST", "/v1/containers/abc123/probe-plan", &token, body),
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.contains("\"action\":\"probe\""), "{response}");
    assert!(
        response.contains("\"docker\",\"-H\",\"unix:///var/run/docker.sock\",\"exec\",\"abc123\",\"dsh\",\"--version\""),
        "{response}"
    );
    assert!(
        response.contains("\"approval_required\":true"),
        "{response}"
    );
    assert!(
        executor.plans.lock().expect("plans").is_empty(),
        "plan не исполняется"
    );
    let _ = state;
}

#[tokio::test]
async fn r8a_sandbox_create_is_idempotent_and_validates_profile() {
    let dir = TempDir::new();
    let executor = Arc::new(FixtureExecutor::default());
    let (_state, address, token) = start(
        &dir.0,
        vec![profile("sandbox-basic"), profile("sandbox-other")],
        executor,
        grants(),
    )
    .await;
    let create = r#"{"runtime":"docker","environment_id":"env-host","profile_id":"sandbox-basic","request_key":"req-1"}"#;
    let first = request(address, &send("POST", "/v1/sandboxes", &token, create)).await;
    assert!(first.starts_with("HTTP/1.1 200"), "{first}");
    assert!(first.contains("\"state\":\"planned\""), "{first}");
    assert!(first.contains("\"approval_required\":true"), "{first}");
    let replay = request(address, &send("POST", "/v1/sandboxes", &token, create)).await;
    assert!(replay.contains("\"replayed\":true"), "{replay}");
    let conflict = r#"{"runtime":"docker","environment_id":"env-host","profile_id":"sandbox-other","request_key":"req-1"}"#;
    let conflict = request(address, &send("POST", "/v1/sandboxes", &token, conflict)).await;
    assert!(conflict.starts_with("HTTP/1.1 409"), "{conflict}");

    let bad = r#"{"runtime":"docker","environment_id":"env-host","profile_id":"nope","request_key":"req-2"}"#;
    let bad = request(address, &send("POST", "/v1/sandboxes", &token, bad)).await;
    assert!(bad.starts_with("HTTP/1.1 501"), "{bad}");
}

#[tokio::test]
async fn r8a_gated_executor_returns_approval_with_exact_plan() {
    let dir = TempDir::new();
    // Default executor: ApprovalGatedExecutor.
    let (state, address, token) = start(
        &dir.0,
        vec![profile("sandbox-basic")],
        Arc::new(harnessport_runtimes::ApprovalGatedExecutor),
        grants(),
    )
    .await;
    let create = r#"{"runtime":"docker","environment_id":"env-host","profile_id":"sandbox-basic","request_key":"req-approval"}"#;
    let response = request(address, &send("POST", "/v1/sandboxes", &token, create)).await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let created: serde_json::Value = serde_json::from_str(body(&response)).expect("json");
    let digest = created["plan_digest"].as_str().expect("digest").to_string();
    let id = created["sandbox"]["id"].as_str().expect("id").to_string();
    assert!(response.contains("\"--network\",\"none\""), "{response}");
    let snapshot = state.r8a_snapshot();
    assert_eq!(snapshot.sandboxes[&id].state, SandboxState::Planned);
    let approve = format!(r#"{{"environment_id":"env-host","plan_digest":"{digest}"}}"#);
    let gated = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            &approve,
        ),
    )
    .await;
    assert!(gated.starts_with("HTTP/1.1 403"), "{gated}");
    assert!(gated.contains("APPROVAL_REQUIRED"), "{gated}");
    assert_eq!(
        state.r8a_snapshot().sandboxes[&id].state,
        SandboxState::Planned
    );
}

#[tokio::test]
async fn r8a_restart_marks_owned_sandbox_interrupted() {
    let dir = TempDir::new();
    let executor = Arc::new(FixtureExecutor::default());
    let (state, address, token, server) = start_full_with_server(
        &dir.0,
        vec![profile("sandbox-basic")],
        executor,
        grants(),
        MountPolicy {
            allowed_roots: vec![mount_root(&dir.0)],
        },
    )
    .await;
    let create = r#"{"runtime":"docker","environment_id":"env-host","profile_id":"sandbox-basic","request_key":"req-restart"}"#;
    let created = request(address, &send("POST", "/v1/sandboxes", &token, create)).await;
    let created_body: serde_json::Value = serde_json::from_str(body(&created)).expect("json");
    let digest = created_body["plan_digest"]
        .as_str()
        .expect("digest")
        .to_string();
    let id = created_body["sandbox"]["id"]
        .as_str()
        .expect("id")
        .to_string();
    let approve = format!(r#"{{"environment_id":"env-host","plan_digest":"{digest}"}}"#);
    let approved = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            &approve,
        ),
    )
    .await;
    assert!(approved.starts_with("HTTP/1.1 200"), "{approved}");
    assert_eq!(
        state.r8a_snapshot().sandboxes[&id].state,
        SandboxState::Running
    );
    server.abort();
    let _ = server.await;
    drop(state);
    let restarted = CoreState::new(&dir.0).expect("reopen");
    let snapshot = restarted.r8a_snapshot();
    assert_eq!(snapshot.recovered, 1);
    assert_eq!(snapshot.sandboxes[&id].state, SandboxState::Interrupted);
}

#[tokio::test]
async fn r8a_denies_when_grant_absent_and_rejects_root_profile() {
    let dir = TempDir::new();
    let mut root = profile("sandbox-root");
    root.user = "0:0".to_string();
    let (_state, address, token) = start(
        &dir.0,
        vec![root],
        Arc::new(FixtureExecutor::default()),
        Vec::new(),
    )
    .await;
    let create = r#"{"runtime":"docker","environment_id":"env-host","profile_id":"sandbox-root","request_key":"req-denied"}"#;
    let denied = request(address, &send("POST", "/v1/sandboxes", &token, create)).await;
    assert!(denied.starts_with("HTTP/1.1 403"), "{denied}");

    let dir2 = TempDir::new();
    let mut root = profile("sandbox-root");
    root.user = "0:0".to_string();
    let (_state2, address2, token2) = start(
        &dir2.0,
        vec![root],
        Arc::new(FixtureExecutor::default()),
        grants(),
    )
    .await;
    let rejected = request(address2, &send("POST", "/v1/sandboxes", &token2, create)).await;
    assert!(rejected.starts_with("HTTP/1.1 403"), "{rejected}");
    assert_eq!(
        ErrorCode::PermissionRequired,
        serde_json::from_str::<PortError>(body(&rejected))
            .expect("error")
            .code,
        "{rejected}"
    );
}

#[tokio::test]
async fn r8a_approve_executes_exact_saved_plan_and_updates_ownership() {
    let dir = TempDir::new();
    let executor = Arc::new(FixtureExecutor::default());
    let (state, address, token) = start(
        &dir.0,
        vec![profile("sandbox-basic")],
        executor.clone(),
        grants(),
    )
    .await;
    let create = r#"{"runtime":"docker","environment_id":"env-host","profile_id":"sandbox-basic","request_key":"req-approve"}"#;
    let created = request(address, &send("POST", "/v1/sandboxes", &token, create)).await;
    assert!(created.starts_with("HTTP/1.1 200"), "{created}");
    let created_body: serde_json::Value = serde_json::from_str(body(&created)).expect("json");
    let digest = created_body["plan_digest"]
        .as_str()
        .expect("digest")
        .to_string();
    let id = created_body["sandbox"]["id"]
        .as_str()
        .expect("id")
        .to_string();
    assert_eq!(
        state.r8a_snapshot().sandboxes[&id].state,
        SandboxState::Planned
    );
    assert!(
        executor.plans.lock().expect("plans").is_empty(),
        "create не исполняется"
    );

    let approve = format!(r#"{{"environment_id":"env-host","plan_digest":"{digest}"}}"#);
    let bad = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            r#"{"environment_id":"env-host","plan_digest":"deadbeef"}"#,
        ),
    )
    .await;
    assert!(bad.starts_with("HTTP/1.1 403"), "{bad}");
    assert!(
        executor.plans.lock().expect("plans").is_empty(),
        "чужой digest не исполняется"
    );

    let approved = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            &approve,
        ),
    )
    .await;
    assert!(approved.starts_with("HTTP/1.1 200"), "{approved}");
    let snapshot = state.r8a_snapshot();
    let sandbox = &snapshot.sandboxes[&id];
    assert_eq!(sandbox.state, SandboxState::Running, "{approved}");
    assert!(sandbox.container_id.is_some());
    {
        let plans = executor.plans.lock().expect("plans");
        assert_eq!(plans.len(), 2, "create + start ровно один раз");
        assert_eq!(plans[0].action, PlanAction::Create);
        assert_eq!(plans[1].action, PlanAction::Start);
    }

    let replay = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            &approve,
        ),
    )
    .await;
    assert!(replay.starts_with("HTTP/1.1 409"), "{replay}");
    assert_eq!(executor.plans.lock().expect("plans").len(), 2);
}

#[tokio::test]
async fn r8a_approve_requires_grant() {
    let dir = TempDir::new();
    let executor = Arc::new(FixtureExecutor::default());
    let (state, address, token) =
        start(&dir.0, vec![profile("sandbox-basic")], executor, grants()).await;
    let create = r#"{"runtime":"docker","environment_id":"env-host","profile_id":"sandbox-basic","request_key":"req-nogrant"}"#;
    let created = request(address, &send("POST", "/v1/sandboxes", &token, create)).await;
    let created_body: serde_json::Value = serde_json::from_str(body(&created)).expect("json");
    let digest = created_body["plan_digest"]
        .as_str()
        .expect("digest")
        .to_string();
    let id = created_body["sandbox"]["id"]
        .as_str()
        .expect("id")
        .to_string();
    state.set_r8a_config(harnessport_core::r8a::R8aConfig {
        executor: Arc::new(FixtureExecutor::default()),
        mount_policy: harnessport_core::r8a::MountPolicy::default(),
        profiles: vec![profile("sandbox-basic")],
        runtime_test_mode: None,
        runtime_sockets: harnessport_runtimes::default_runtime_socket_paths(),
        grants: grants()
            .into_iter()
            .filter(|grant| grant.permission != "sandbox.approve")
            .collect(),
        execution_timeout: std::time::Duration::from_secs(120),
        inspect_timeout: std::time::Duration::from_secs(15),
    });
    let approve = format!(r#"{{"environment_id":"env-host","plan_digest":"{digest}"}}"#);
    let denied = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            &approve,
        ),
    )
    .await;
    assert!(denied.starts_with("HTTP/1.1 403"), "{denied}");
    assert_eq!(
        state.r8a_snapshot().sandboxes[&id].state,
        SandboxState::Planned
    );
}

#[tokio::test]
async fn r8a_stop_and_remove_require_approve_with_digest() {
    let dir = TempDir::new();
    let executor = Arc::new(FixtureExecutor::default());
    let (state, address, token) = start(
        &dir.0,
        vec![profile("sandbox-basic")],
        executor.clone(),
        grants(),
    )
    .await;
    let create = r#"{"runtime":"docker","environment_id":"env-host","profile_id":"sandbox-basic","request_key":"req-stop"}"#;
    let created = request(address, &send("POST", "/v1/sandboxes", &token, create)).await;
    let created_body: serde_json::Value = serde_json::from_str(body(&created)).expect("json");
    let digest = created_body["plan_digest"]
        .as_str()
        .expect("digest")
        .to_string();
    let id = created_body["sandbox"]["id"]
        .as_str()
        .expect("id")
        .to_string();
    let approve_create = format!(r#"{{"environment_id":"env-host","plan_digest":"{digest}"}}"#);
    let approved = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            &approve_create,
        ),
    )
    .await;
    assert!(approved.starts_with("HTTP/1.1 200"), "{approved}");
    assert_eq!(
        state.r8a_snapshot().sandboxes[&id].state,
        SandboxState::Running
    );

    // stop: plan only, no mutation until approve.
    let stop = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/stop"),
            &token,
            r#"{"environment_id":"env-host"}"#,
        ),
    )
    .await;
    assert!(stop.starts_with("HTTP/1.1 200"), "{stop}");
    let stop_body: serde_json::Value = serde_json::from_str(body(&stop)).expect("json");
    let stop_digest = stop_body["plan_digest"]
        .as_str()
        .expect("digest")
        .to_string();
    assert_eq!(
        state.r8a_snapshot().sandboxes[&id].state,
        SandboxState::Running
    );
    let stop_approve =
        format!(r#"{{"environment_id":"env-host","plan_digest":"{stop_digest}","action":"stop"}}"#);
    let stopped = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            &stop_approve,
        ),
    )
    .await;
    assert!(stopped.starts_with("HTTP/1.1 200"), "{stopped}");
    assert_eq!(
        state.r8a_snapshot().sandboxes[&id].state,
        SandboxState::Stopped
    );

    // remove: plan only, then approve removes the owned container record.
    let remove = request(
        address,
        &send(
            "DELETE",
            &format!("/v1/sandboxes/{id}"),
            &token,
            r#"{"environment_id":"env-host"}"#,
        ),
    )
    .await;
    assert!(remove.starts_with("HTTP/1.1 200"), "{remove}");
    let remove_body: serde_json::Value = serde_json::from_str(body(&remove)).expect("json");
    let remove_digest = remove_body["plan_digest"]
        .as_str()
        .expect("digest")
        .to_string();
    assert!(state.r8a_snapshot().sandboxes.contains_key(&id));
    let remove_approve = format!(
        r#"{{"environment_id":"env-host","plan_digest":"{remove_digest}","action":"remove"}}"#
    );
    let removed = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            &remove_approve,
        ),
    )
    .await;
    assert!(removed.starts_with("HTTP/1.1 200"), "{removed}");
    assert!(state.r8a_snapshot().sandboxes.is_empty());
    let plans = executor.plans.lock().expect("plans");
    assert_eq!(
        plans.len(),
        6,
        "create + start + inspect + stop + inspect + remove"
    );
    assert_eq!(
        plans.iter().map(|plan| plan.action).collect::<Vec<_>>(),
        vec![
            PlanAction::Create,
            PlanAction::Start,
            PlanAction::Inspect,
            PlanAction::Stop,
            PlanAction::Inspect,
            PlanAction::Remove,
        ],
        "inspect обязан идти до stop/remove"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r8a_concurrent_approve_executes_once() {
    let dir = TempDir::new();
    let recorder = Arc::new(FixtureExecutor::default());
    let executor = Arc::new(SlowExecutor {
        inner: recorder.clone(),
        delay: tokio::time::Duration::from_millis(150),
    });
    let (state, address, token) =
        start(&dir.0, vec![profile("sandbox-basic")], executor, grants()).await;
    let create = r#"{"runtime":"docker","environment_id":"env-host","profile_id":"sandbox-basic","request_key":"req-race"}"#;
    let created = request(address, &send("POST", "/v1/sandboxes", &token, create)).await;
    let created_body: serde_json::Value = serde_json::from_str(body(&created)).expect("json");
    let digest = created_body["plan_digest"]
        .as_str()
        .expect("digest")
        .to_string();
    let id = created_body["sandbox"]["id"]
        .as_str()
        .expect("id")
        .to_string();
    let approve = format!(r#"{{"environment_id":"env-host","plan_digest":"{digest}"}}"#);
    let path = format!("/v1/sandboxes/{id}/approve");
    let raw_first = send("POST", &path, &token, &approve);
    let raw_second = send("POST", &path, &token, &approve);
    let (first, second) = tokio::join!(request(address, &raw_first), request(address, &raw_second));
    let ok = [&first, &second]
        .iter()
        .filter(|r| r.starts_with("HTTP/1.1 200"))
        .count();
    let conflict = [&first, &second]
        .iter()
        .filter(|r| r.starts_with("HTTP/1.1 409"))
        .count();
    assert_eq!(ok, 1, "ровно один approve исполняется: {first} {second}");
    assert_eq!(conflict, 1, "второй получает 409: {first} {second}");
    assert_eq!(
        state.r8a_snapshot().sandboxes[&id].state,
        SandboxState::Running
    );
    let plans = recorder.plans.lock().expect("plans");
    assert_eq!(plans.len(), 2, "ровно create+start: {plans:?}");
    assert_eq!(plans[0].action, PlanAction::Create);
    assert_eq!(plans[1].action, PlanAction::Start);
    assert_eq!(
        plans[1].container_id.as_deref(),
        state.r8a_snapshot().sandboxes[&id].container_id.as_deref(),
        "start относится к тому же container id"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r8a_concurrent_create_same_key_smoke() {
    let dir = TempDir::new();
    let executor = Arc::new(FixtureExecutor::default());
    let (state, address, token) =
        start(&dir.0, vec![profile("sandbox-basic")], executor, grants()).await;
    let create = r#"{"runtime":"docker","environment_id":"env-host","profile_id":"sandbox-basic","request_key":"req-create-race"}"#;
    let raw_first = send("POST", "/v1/sandboxes", &token, create);
    let raw_second = send("POST", "/v1/sandboxes", &token, create);
    let (first, second) = tokio::join!(request(address, &raw_first), request(address, &raw_second));
    assert!(first.starts_with("HTTP/1.1 200"), "{first}");
    assert!(second.starts_with("HTTP/1.1 200"), "{second}");
    let first_body: serde_json::Value = serde_json::from_str(body(&first)).expect("json");
    let second_body: serde_json::Value = serde_json::from_str(body(&second)).expect("json");
    assert_eq!(
        first_body["sandbox"]["id"], second_body["sandbox"]["id"],
        "оба ответа про одну запись"
    );
    assert_eq!(state.r8a_snapshot().sandboxes.len(), 1);
    let replayed = [&first_body, &second_body]
        .iter()
        .filter(|value| value["replayed"] == true)
        .count();
    assert_eq!(
        replayed, 1,
        "ровно один вставляет запись, второй получает replay"
    );
}

struct AmbiguousExecutor {
    inner: Arc<FixtureExecutor>,
}

#[async_trait]
impl ContainerExecutor for AmbiguousExecutor {
    async fn execute(&self, plan: &ActionPlan) -> Result<ActionOutcome, PortError> {
        if plan.action == PlanAction::Create {
            // Эффект мог произойти: сначала записываем факт, затем ошибка.
            let _ = self.inner.execute(plan).await;
            return Err(PortError::new(ErrorCode::Timeout, "ответ runtime потерян"));
        }
        self.inner.execute(plan).await
    }
}

#[tokio::test]
async fn r8a_ambiguous_create_is_interrupted_and_not_replayed() {
    let dir = TempDir::new();
    let executor = Arc::new(AmbiguousExecutor {
        inner: Arc::new(FixtureExecutor::default()),
    });
    let (state, address, token) =
        start(&dir.0, vec![profile("sandbox-basic")], executor, grants()).await;
    let create = r#"{"runtime":"docker","environment_id":"env-host","profile_id":"sandbox-basic","request_key":"req-ambiguous"}"#;
    let created = request(address, &send("POST", "/v1/sandboxes", &token, create)).await;
    let created_body: serde_json::Value = serde_json::from_str(body(&created)).expect("json");
    let digest = created_body["plan_digest"]
        .as_str()
        .expect("digest")
        .to_string();
    let id = created_body["sandbox"]["id"]
        .as_str()
        .expect("id")
        .to_string();
    let approve = format!(r#"{{"environment_id":"env-host","plan_digest":"{digest}"}}"#);
    let failed = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            &approve,
        ),
    )
    .await;
    assert!(failed.starts_with("HTTP/1.1 504"), "{failed}");
    assert_eq!(
        state.r8a_snapshot().sandboxes[&id].state,
        SandboxState::Interrupted,
        "неоднозначный исход не откатывается и не повторяется"
    );
    let replay = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            &approve,
        ),
    )
    .await;
    assert!(replay.starts_with("HTTP/1.1 409"), "{replay}");
}

#[tokio::test]
async fn r8a_approve_rejects_environment_substitution() {
    let dir = TempDir::new();
    let executor = Arc::new(FixtureExecutor::default());
    let (state, address, token) =
        start(&dir.0, vec![profile("sandbox-basic")], executor, grants()).await;
    let create = r#"{"runtime":"docker","environment_id":"env-host","profile_id":"sandbox-basic","request_key":"req-env"}"#;
    let created = request(address, &send("POST", "/v1/sandboxes", &token, create)).await;
    let created_body: serde_json::Value = serde_json::from_str(body(&created)).expect("json");
    let digest = created_body["plan_digest"]
        .as_str()
        .expect("digest")
        .to_string();
    let id = created_body["sandbox"]["id"]
        .as_str()
        .expect("id")
        .to_string();
    let approve = format!(r#"{{"environment_id":"env-other","plan_digest":"{digest}"}}"#);
    let denied = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            &approve,
        ),
    )
    .await;
    assert!(denied.starts_with("HTTP/1.1 403"), "{denied}");
    assert_eq!(
        state.r8a_snapshot().sandboxes[&id].state,
        SandboxState::Planned
    );
}

#[tokio::test]
async fn r8a_writable_mount_requires_separate_grant() {
    let dir = TempDir::new();
    let source = TempDir::new();
    let root = source.0.clone();
    let mut prof = profile("sandbox-write");
    prof.mounts.push(harnessport_runtimes::ProfileMount {
        source: root.clone(),
        target: PathBuf::from("/workspace"),
        read_only: false,
    });
    let (state, address, token) = start_full(
        &dir.0,
        vec![prof.clone()],
        Arc::new(FixtureExecutor::default()),
        grants(),
        MountPolicy {
            allowed_roots: vec![root.clone()],
        },
    )
    .await;
    let create = r#"{"runtime":"docker","environment_id":"env-host","profile_id":"sandbox-write","request_key":"req-mount"}"#;
    let denied = request(address, &send("POST", "/v1/sandboxes", &token, create)).await;
    assert!(denied.starts_with("HTTP/1.1 403"), "{denied}");
    assert!(denied.contains("sandbox.mount_write"), "{denied}");
    let mut with_write = grants();
    with_write.push(RuntimeGrant {
        permission: "sandbox.mount_write".to_string(),
        environment_id: env(),
        container_id: None,
        task_id: None,
    });
    state.set_r8a_config(R8aConfig {
        executor: Arc::new(FixtureExecutor::default()),
        mount_policy: MountPolicy {
            allowed_roots: vec![root],
        },
        profiles: vec![prof],
        grants: with_write,
        runtime_test_mode: None,
        runtime_sockets: harnessport_runtimes::default_runtime_socket_paths(),
        execution_timeout: std::time::Duration::from_secs(120),
        inspect_timeout: std::time::Duration::from_secs(15),
    });
    let allowed = request(address, &send("POST", "/v1/sandboxes", &token, create)).await;
    assert!(allowed.starts_with("HTTP/1.1 200"), "{allowed}");
}

#[tokio::test]
async fn r8a_rejects_remote_runtime_endpoint() {
    let dir = TempDir::new();
    let mut snapshot = inventory();
    snapshot.runtimes.containers[0].endpoint = "tcp://10.0.0.5:2375".to_string();
    let state = CoreState::new(&dir.0).expect("state");
    state.set_inventory(snapshot);
    state.set_r8a_config(R8aConfig {
        executor: Arc::new(FixtureExecutor::default()),
        mount_policy: MountPolicy::default(),
        profiles: vec![profile("sandbox-basic")],
        grants: grants(),
        runtime_test_mode: None,
        runtime_sockets: harnessport_runtimes::default_runtime_socket_paths(),
        execution_timeout: std::time::Duration::from_secs(120),
        inspect_timeout: std::time::Duration::from_secs(15),
    });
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
    let attach = r#"{"runtime":"docker","environment_id":"env-host"}"#;
    let denied = request(
        address,
        &send("POST", "/v1/containers/abc123/attach", &token, attach),
    )
    .await;
    assert!(denied.starts_with("HTTP/1.1 501"), "{denied}");
    let body = r#"{"environment_id":"env-host","engine":"dsh"}"#;
    let probe = request(
        address,
        &send("POST", "/v1/containers/abc123/probe-plan", &token, body),
    )
    .await;
    assert!(probe.starts_with("HTTP/1.1 501"), "{probe}");
}

struct GatedExecutor {
    plans: Mutex<Vec<ActionPlan>>,
    started: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
    ambiguous_start: bool,
}

#[async_trait]
impl ContainerExecutor for GatedExecutor {
    async fn execute(&self, plan: &ActionPlan) -> Result<ActionOutcome, PortError> {
        self.plans.lock().expect("plans").push(plan.clone());
        match plan.action {
            PlanAction::Create => Ok(ActionOutcome {
                action: PlanAction::Create,
                container_id: Some("ctr-gated".to_string()),
                detail: "create".to_string(),
            }),
            PlanAction::Start => {
                self.started.notify_waiters();
                if self.ambiguous_start {
                    return Err(PortError::new(ErrorCode::Timeout, "start ответ потерян"));
                }
                self.release.notified().await;
                Ok(ActionOutcome {
                    action: PlanAction::Start,
                    container_id: Some("ctr-gated".to_string()),
                    detail: "start".to_string(),
                })
            }
            other => Ok(ActionOutcome {
                action: other,
                container_id: Some("ctr-gated".to_string()),
                detail: "other".to_string(),
            }),
        }
    }
}

async fn create_planned(address: SocketAddr, token: &str, key: &str) -> (String, String) {
    let create = format!(
        r#"{{"runtime":"docker","environment_id":"env-host","profile_id":"sandbox-basic","request_key":"{key}"}}"#
    );
    let response = request(address, &send("POST", "/v1/sandboxes", token, &create)).await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let body: serde_json::Value = serde_json::from_str(body(&response)).expect("json");
    (
        body["sandbox"]["id"].as_str().expect("id").to_string(),
        body["plan_digest"].as_str().expect("digest").to_string(),
    )
}

async fn create_stopped(address: SocketAddr, token: &str, key: &str) -> String {
    let (id, digest) = create_planned(address, token, key).await;
    let approve_create = format!(r#"{{"environment_id":"env-host","plan_digest":"{digest}"}}"#);
    let created = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            token,
            &approve_create,
        ),
    )
    .await;
    assert!(created.starts_with("HTTP/1.1 200"), "{created}");
    let stop = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/stop"),
            token,
            r#"{"environment_id":"env-host"}"#,
        ),
    )
    .await;
    assert!(stop.starts_with("HTTP/1.1 200"), "{stop}");
    let stop_digest =
        serde_json::from_str::<serde_json::Value>(body(&stop)).expect("stop json")["plan_digest"]
            .as_str()
            .expect("stop digest")
            .to_string();
    let stop_approve =
        format!(r#"{{"environment_id":"env-host","plan_digest":"{stop_digest}","action":"stop"}}"#);
    let stopped = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            token,
            &stop_approve,
        ),
    )
    .await;
    assert!(stopped.starts_with("HTTP/1.1 200"), "{stopped}");
    id
}

fn rewrite_ownership_owner(dir: &std::path::Path, pid: u32, start: u64) {
    let path = harnessport_core::r8a::ownership_path(dir);
    let mut value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("ownership")).expect("json");
    let sandboxes = value["sandboxes"]
        .as_object_mut()
        .expect("sandboxes object");
    assert!(!sandboxes.is_empty(), "ownership must contain sandboxes");
    for sandbox in sandboxes.values_mut() {
        sandbox["owner_pid"] = serde_json::json!(pid);
        sandbox["owner_start"] = serde_json::json!(start);
    }
    std::fs::write(
        &path,
        serde_json::to_vec_pretty(&value).expect("ownership json"),
    )
    .expect("write ownership");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r8a_start_in_flight_blocks_stop_and_remove() {
    let dir = TempDir::new();
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let executor = Arc::new(GatedExecutor {
        plans: Mutex::new(Vec::new()),
        started: started.clone(),
        release: release.clone(),
        ambiguous_start: false,
    });
    let (state, address, token) = start(
        &dir.0,
        vec![profile("sandbox-basic")],
        executor.clone(),
        grants(),
    )
    .await;
    let (id, digest) = create_planned(address, &token, "req-gate").await;
    let approve = format!(r#"{{"environment_id":"env-host","plan_digest":"{digest}"}}"#);
    let token_for_task = token.clone();
    let id_for_task = id.clone();
    let approve_task = tokio::spawn(async move {
        request(
            address,
            &send(
                "POST",
                &format!("/v1/sandboxes/{id_for_task}/approve"),
                &token_for_task,
                &approve,
            ),
        )
        .await
    });
    started.notified().await;
    let stop = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/stop"),
            &token,
            r#"{"environment_id":"env-host"}"#,
        ),
    )
    .await;
    let remove = request(
        address,
        &send(
            "DELETE",
            &format!("/v1/sandboxes/{id}"),
            &token,
            r#"{"environment_id":"env-host"}"#,
        ),
    )
    .await;
    assert!(stop.starts_with("HTTP/1.1 409"), "{stop}");
    assert!(remove.starts_with("HTTP/1.1 409"), "{remove}");
    release.notify_waiters();
    let approved = approve_task.await.expect("approve task");
    assert!(approved.starts_with("HTTP/1.1 200"), "{approved}");

    // дождаться завершения approve после stop/remove-проверок
    let snapshot = state.r8a_snapshot();
    assert_eq!(snapshot.sandboxes[&id].state, SandboxState::Running);
    let plans = executor.plans.lock().expect("plans");
    assert_eq!(plans.len(), 2, "stop/remove не вызвали executor: {plans:?}");
}

#[tokio::test]
async fn r8a_ambiguous_start_keeps_interrupted_and_container_id() {
    let dir = TempDir::new();
    let executor = Arc::new(GatedExecutor {
        plans: Mutex::new(Vec::new()),
        started: Arc::new(tokio::sync::Notify::new()),
        release: Arc::new(tokio::sync::Notify::new()),
        ambiguous_start: true,
    });
    let (state, address, token) = start(
        &dir.0,
        vec![profile("sandbox-basic")],
        executor.clone(),
        grants(),
    )
    .await;
    let (id, digest) = create_planned(address, &token, "req-amb").await;
    let approve = format!(r#"{{"environment_id":"env-host","plan_digest":"{digest}"}}"#);
    let raw = send(
        "POST",
        &format!("/v1/sandboxes/{id}/approve"),
        &token,
        &approve,
    );
    let response = request(address, &raw).await;
    assert!(response.starts_with("HTTP/1.1 504"), "{response}");
    let snapshot = state.r8a_snapshot();
    let sandbox = &snapshot.sandboxes[&id];
    assert_eq!(sandbox.state, SandboxState::Interrupted);
    assert_eq!(sandbox.container_id.as_deref(), Some("ctr-gated"));
}

struct RealRuntimeExecutor {
    calls: AtomicU64,
}

#[async_trait]
impl ContainerExecutor for RealRuntimeExecutor {
    fn requires_runtime(&self) -> bool {
        true
    }

    async fn execute(&self, plan: &ActionPlan) -> Result<ActionOutcome, PortError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(ActionOutcome {
            action: plan.action,
            container_id: Some("must-not-happen".to_string()),
            detail: "forbidden".to_string(),
        })
    }
}

#[tokio::test]
async fn r8a_real_executor_is_blocked_before_any_call() {
    let dir = TempDir::new();
    let executor = Arc::new(RealRuntimeExecutor {
        calls: AtomicU64::new(0),
    });
    let (state, address, token) = start(
        &dir.0,
        vec![profile("sandbox-basic")],
        executor.clone(),
        grants(),
    )
    .await;
    let (id, digest) = create_planned(address, &token, "req-real").await;
    let approve = format!(r#"{{"environment_id":"env-host","plan_digest":"{digest}"}}"#);
    let response = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            &approve,
        ),
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 501"), "{response}");
    assert_eq!(executor.calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        state.r8a_snapshot().sandboxes[&id].state,
        SandboxState::Planned
    );
}

struct ForeignStartExecutor {
    plans: Mutex<Vec<ActionPlan>>,
    returned_id: Option<String>,
}

#[async_trait]
impl ContainerExecutor for ForeignStartExecutor {
    async fn execute(&self, plan: &ActionPlan) -> Result<ActionOutcome, PortError> {
        self.plans.lock().expect("plans").push(plan.clone());
        match plan.action {
            PlanAction::Create => Ok(ActionOutcome {
                action: PlanAction::Create,
                container_id: Some("ctr-owned".to_string()),
                detail: "create".to_string(),
            }),
            PlanAction::Start => Ok(ActionOutcome {
                action: PlanAction::Start,
                container_id: self.returned_id.clone(),
                detail: "start".to_string(),
            }),
            other => Ok(ActionOutcome {
                action: other,
                container_id: Some("ctr-owned".to_string()),
                detail: "other".to_string(),
            }),
        }
    }
}

#[tokio::test]
async fn r8a_start_with_foreign_or_missing_id_is_interrupted_preserving_owned_id() {
    for returned in [Some("ctr-foreign".to_string()), None] {
        let dir = TempDir::new();
        let executor = Arc::new(ForeignStartExecutor {
            plans: Mutex::new(Vec::new()),
            returned_id: returned.clone(),
        });
        let (state, address, token) = start(
            &dir.0,
            vec![profile("sandbox-basic")],
            executor.clone(),
            grants(),
        )
        .await;
        let (id, digest) = create_planned(address, &token, "req-foreign-start").await;
        let approve = format!(r#"{{"environment_id":"env-host","plan_digest":"{digest}"}}"#);
        let response = request(
            address,
            &send(
                "POST",
                &format!("/v1/sandboxes/{id}/approve"),
                &token,
                &approve,
            ),
        )
        .await;
        assert!(
            response.starts_with("HTTP/1.1 502"),
            "{returned:?}: {response}"
        );
        let snapshot = state.r8a_snapshot();
        let sandbox = &snapshot.sandboxes[&id];
        assert_eq!(sandbox.state, SandboxState::Interrupted, "{returned:?}");
        assert_eq!(
            sandbox.container_id.as_deref(),
            Some("ctr-owned"),
            "исходный owned container id сохранён"
        );
        let plans = executor.plans.lock().expect("plans");
        assert_eq!(plans.len(), 2, "create+start без повтора");
    }
}

fn task_record(task_id: &str, environment: EnvironmentId) -> TaskRecord {
    TaskRecord {
        task: TaskRef::new(
            task_id,
            "req-task",
            SessionRef {
                installation: EngineInstallationRef {
                    environment_id: environment,
                    engine_id: "dsh".to_string(),
                    installation_id: "inst-1".to_string(),
                },
                native_session_id: "ses-1".to_string(),
                project_id: None,
            },
        ),
        state: TASK_ACCEPTED.to_string(),
        result: None,
        error_code: None,
        error_message: None,
        cancel_requested: false,
        created_at: "2026-12-23T00:00:00Z".to_string(),
        updated_at: "2026-12-23T00:00:00Z".to_string(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r8a_create_rejects_missing_or_foreign_task_registry_scope() {
    let dir = TempDir::new();
    let (state, address, token) = start(
        &dir.0,
        vec![profile("sandbox-basic")],
        Arc::new(FixtureExecutor::default()),
        grants(),
    )
    .await;
    {
        let registry = state.registry.lock().expect("registry");
        for id in ["env-host", "env-other"] {
            registry
                .upsert_environment(&EnvironmentDescriptor {
                    id: EnvironmentId::new(id).expect("env"),
                    host_os: HostOs::Linux,
                    kind: EnvironmentKind::WslDistro,
                    locator: "fixture://r8a".to_string(),
                    state: EnvironmentState::Online,
                })
                .expect("environment");
        }
        let ok = task_record("t7-ok", EnvironmentId::new("env-host").expect("env"));
        let foreign = task_record("t7-foreign", EnvironmentId::new("env-other").expect("env"));
        registry
            .upsert_session(&ok.task.session_ref, "observed")
            .expect("session ok");
        registry
            .upsert_session(&foreign.task.session_ref, "observed")
            .expect("session foreign");
        assert!(
            registry
                .create_r7_task_atomic(&ok, "key-ok", "fp-ok", 1, 1)
                .expect("insert ok")
        );
        assert!(
            registry
                .create_r7_task_atomic(&foreign, "key-foreign", "fp-foreign", 1, 1)
                .expect("insert foreign")
        );
    }
    let create = |key: &str, task: &str| {
        format!(
            r#"{{"runtime":"docker","environment_id":"env-host","profile_id":"sandbox-basic","request_key":"{key}","task_id":"{task}"}}"#
        )
    };
    let missing = request(
        address,
        &send(
            "POST",
            "/v1/sandboxes",
            &token,
            &create("rq-task-missing", "t7-missing"),
        ),
    )
    .await;
    assert!(missing.starts_with("HTTP/1.1 404"), "{missing}");
    let foreign = request(
        address,
        &send(
            "POST",
            "/v1/sandboxes",
            &token,
            &create("rq-task-foreign", "t7-foreign"),
        ),
    )
    .await;
    assert!(foreign.starts_with("HTTP/1.1 400"), "{foreign}");
    let ok = request(
        address,
        &send(
            "POST",
            "/v1/sandboxes",
            &token,
            &create("rq-task-ok", "t7-ok"),
        ),
    )
    .await;
    assert!(ok.starts_with("HTTP/1.1 200"), "{ok}");
    assert_eq!(
        state
            .r8a_snapshot()
            .sandboxes
            .values()
            .next()
            .expect("sandbox")
            .task_id
            .as_deref(),
        Some("t7-ok")
    );
}

type CreateHook = Arc<dyn Fn() + Send + Sync>;

const SCRIPTED_CONTAINER_ID: &str =
    "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[derive(Clone)]
struct ScriptedRunner {
    calls: Arc<Mutex<Vec<Vec<String>>>>,
    info: Arc<Mutex<(i32, String)>>,
    switch_to_b_after_create: Arc<Mutex<bool>>,
    after_create_hook: Arc<Mutex<Option<CreateHook>>>,
    request_key: Arc<Mutex<String>>,
}

impl ScriptedRunner {
    fn new(daemon_id: &str) -> Self {
        Self {
            calls: Arc::new(Mutex::new(Vec::new())),
            info: Arc::new(Mutex::new((0, daemon_id.to_string()))),
            switch_to_b_after_create: Arc::new(Mutex::new(false)),
            after_create_hook: Arc::new(Mutex::new(None)),
            request_key: Arc::new(Mutex::new(String::new())),
        }
    }

    fn set_info(&self, status: i32, daemon_id: &str) {
        *self.info.lock().expect("info") = (status, daemon_id.to_string());
    }

    fn set_after_create_hook<F>(&self, hook: F)
    where
        F: Fn() + Send + Sync + 'static,
    {
        *self.after_create_hook.lock().expect("hook") = Some(Arc::new(hook));
    }

    fn commands(&self) -> Vec<String> {
        self.calls
            .lock()
            .expect("calls")
            .iter()
            .map(|argv| {
                // CommandRunner argv без executable: [-H, endpoint, subcommand, ...].
                argv.get(2).cloned().unwrap_or_default()
            })
            .collect()
    }

    fn mutation_commands(&self) -> Vec<String> {
        self.commands()
            .into_iter()
            .filter(|command| matches!(command.as_str(), "create" | "start" | "stop" | "rm"))
            .collect()
    }
}

#[async_trait]
impl CommandRunner for ScriptedRunner {
    async fn run(
        &self,
        _executable: &std::path::Path,
        argv: &[std::ffi::OsString],
        _timeout: Duration,
        _max_bytes: usize,
    ) -> Result<CommandOutput, PortError> {
        let values: Vec<String> = argv
            .iter()
            .map(|value| value.to_string_lossy().into_owned())
            .collect();
        let is_info = values.iter().any(|value| value == "info");
        let is_create = values.iter().any(|value| value == "create");
        let is_inspect = values.iter().any(|value| value == "inspect");
        self.calls.lock().expect("calls").push(values.clone());
        if is_info {
            let (status, id) = self.info.lock().expect("info").clone();
            return Ok(CommandOutput {
                status,
                stdout: id.into_bytes(),
                truncated: false,
            });
        }
        if is_create {
            let key = values
                .iter()
                .find_map(|value| value.strip_prefix("harnessport.sandbox="))
                .unwrap_or("")
                .to_string();
            *self.request_key.lock().expect("request key") = key;
            if *self.switch_to_b_after_create.lock().expect("switch") {
                self.set_info(0, "daemon-B");
            }
            let hook = self.after_create_hook.lock().expect("hook").take();
            if let Some(hook) = hook {
                hook();
            }
        }
        if is_inspect {
            let key = self.request_key.lock().expect("request key").clone();
            return Ok(CommandOutput {
                status: 0,
                stdout: format!(
                    "{SCRIPTED_CONTAINER_ID}|running|{{\"harnessport.owner\":\"core\",\"harnessport.sandbox\":\"{key}\"}}\n"
                )
                .into_bytes(),
                truncated: false,
            });
        }
        Ok(CommandOutput {
            status: 0,
            stdout: format!("{SCRIPTED_CONTAINER_ID}\n").into_bytes(),
            truncated: false,
        })
    }
}

fn test_config(
    root: &std::path::Path,
    executor: Arc<dyn ContainerExecutor>,
    runtime_test_mode: Option<RuntimeTestMode>,
) -> R8aConfig {
    R8aConfig {
        executor,
        mount_policy: MountPolicy {
            allowed_roots: vec![root.to_path_buf()],
        },
        profiles: vec![profile("sandbox-basic")],
        grants: grants(),
        runtime_test_mode,
        runtime_sockets: harnessport_runtimes::default_runtime_socket_paths(),
        execution_timeout: std::time::Duration::from_secs(120),
        inspect_timeout: std::time::Duration::from_secs(15),
    }
}

fn test_mode(endpoint: &str, daemon_id: &str) -> RuntimeTestMode {
    RuntimeTestMode {
        environment_id: EnvironmentId::new("env-host").expect("env"),
        runtime: RuntimeKind::Docker,
        endpoint: endpoint.to_string(),
        daemon_id: daemon_id.to_string(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r8a_test_mode_runs_create_start_and_refuses_switched_daemon_for_stop_remove() {
    let dir = TempDir::new();
    let endpoint = harnessport_runtimes::local_endpoint(RuntimeKind::Docker).expect("endpoint");
    let runner = ScriptedRunner::new("daemon-A");
    let executor: Arc<dyn ContainerExecutor> = Arc::new(
        CertifiedRuntimeExecutor::new(runner.clone(), RuntimeKind::Docker, &endpoint, "daemon-A")
            .expect("test executor"),
    );
    let (state, address, token) = start(
        &dir.0,
        vec![profile("sandbox-basic")],
        executor.clone(),
        grants(),
    )
    .await;
    state.set_r8a_config(test_config(
        &dir.0,
        executor.clone(),
        Some(test_mode(&endpoint, "daemon-A")),
    ));

    // Create bind'ит immutable test identity в ownership и digest.
    let create = r#"{"runtime":"docker","environment_id":"env-host","profile_id":"sandbox-basic","request_key":"req-test-create"}"#;
    let created = request(address, &send("POST", "/v1/sandboxes", &token, create)).await;
    assert!(created.starts_with("HTTP/1.1 200"), "{created}");
    let created_json: serde_json::Value =
        serde_json::from_str(body(&created)).expect("create json");
    let id = created_json["sandbox"]["id"]
        .as_str()
        .expect("id")
        .to_string();
    let digest = created_json["plan_digest"]
        .as_str()
        .expect("digest")
        .to_string();
    assert_eq!(created_json["sandbox"]["execution_mode"], "runtime_test");
    assert_eq!(created_json["sandbox"]["daemon_id"], "daemon-A");
    assert_eq!(created_json["sandbox"]["endpoint"], endpoint);

    let approve = format!(r#"{{"environment_id":"env-host","plan_digest":"{digest}"}}"#);
    let approved = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            &approve,
        ),
    )
    .await;
    assert!(approved.starts_with("HTTP/1.1 200"), "{approved}");
    assert_eq!(
        state.r8a_snapshot().sandboxes[&id].state,
        SandboxState::Running
    );
    assert_eq!(
        runner.commands(),
        ["info", "create", "info", "start"],
        "тот же endpoint и daemon A для create и start"
    );

    // Daemon A → B на том же endpoint: stop/remove отклоняются до мутации.
    runner.set_info(0, "daemon-B");
    let stop_plan = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/stop"),
            &token,
            r#"{"environment_id":"env-host"}"#,
        ),
    )
    .await;
    assert!(stop_plan.starts_with("HTTP/1.1 200"), "{stop_plan}");
    let stop_digest = serde_json::from_str::<serde_json::Value>(body(&stop_plan))
        .expect("stop json")["plan_digest"]
        .as_str()
        .expect("digest")
        .to_string();
    let before = runner.commands().len();
    let stop_approve =
        format!(r#"{{"environment_id":"env-host","plan_digest":"{stop_digest}","action":"stop"}}"#);
    let stop_denied = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            &stop_approve,
        ),
    )
    .await;
    assert!(stop_denied.starts_with("HTTP/1.1 501"), "{stop_denied}");
    assert_eq!(
        state.r8a_snapshot().sandboxes[&id].state,
        SandboxState::Running,
        "pre-dispatch NotVerified откатывает claim"
    );
    let after_stop = runner.commands();
    assert_eq!(after_stop.len(), before + 1, "только info, без stop");
    assert_eq!(after_stop.last().map(String::as_str), Some("info"));

    let remove_plan = request(
        address,
        &send(
            "DELETE",
            &format!("/v1/sandboxes/{id}"),
            &token,
            r#"{"environment_id":"env-host"}"#,
        ),
    )
    .await;
    assert!(remove_plan.starts_with("HTTP/1.1 200"), "{remove_plan}");
    let remove_digest = serde_json::from_str::<serde_json::Value>(body(&remove_plan))
        .expect("remove json")["plan_digest"]
        .as_str()
        .expect("digest")
        .to_string();
    let before = runner.commands().len();
    let remove_approve = format!(
        r#"{{"environment_id":"env-host","plan_digest":"{remove_digest}","action":"remove"}}"#
    );
    let remove_denied = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            &remove_approve,
        ),
    )
    .await;
    assert!(remove_denied.starts_with("HTTP/1.1 501"), "{remove_denied}");
    assert_eq!(
        state.r8a_snapshot().sandboxes[&id].state,
        SandboxState::Running
    );
    let after_remove = runner.commands();
    assert_eq!(after_remove.len(), before + 1, "только info, без rm");
    assert!(!after_remove.iter().any(|command| command == "rm"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r8a_test_mode_daemon_switch_between_create_and_start_refuses_start() {
    let dir = TempDir::new();
    let endpoint = harnessport_runtimes::local_endpoint(RuntimeKind::Docker).expect("endpoint");
    let runner = ScriptedRunner::new("daemon-A");
    let executor: Arc<dyn ContainerExecutor> = Arc::new(
        CertifiedRuntimeExecutor::new(runner.clone(), RuntimeKind::Docker, &endpoint, "daemon-A")
            .expect("test executor"),
    );
    let (state, address, token) = start(
        &dir.0,
        vec![profile("sandbox-basic")],
        executor.clone(),
        grants(),
    )
    .await;
    state.set_r8a_config(test_config(
        &dir.0,
        executor.clone(),
        Some(test_mode(&endpoint, "daemon-A")),
    ));
    *runner.switch_to_b_after_create.lock().expect("switch") = true;
    let create = r#"{"runtime":"docker","environment_id":"env-host","profile_id":"sandbox-basic","request_key":"req-switch-start"}"#;
    let created = request(address, &send("POST", "/v1/sandboxes", &token, create)).await;
    let created_json: serde_json::Value = serde_json::from_str(body(&created)).expect("json");
    let id = created_json["sandbox"]["id"]
        .as_str()
        .expect("id")
        .to_string();
    let digest = created_json["plan_digest"]
        .as_str()
        .expect("digest")
        .to_string();
    let approve = format!(r#"{{"environment_id":"env-host","plan_digest":"{digest}"}}"#);
    let response = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            &approve,
        ),
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 501"), "{response}");
    assert_eq!(
        state.r8a_snapshot().sandboxes[&id].state,
        SandboxState::Created,
        "create выполнен, start до dispatch отклонён"
    );
    let commands = runner.commands();
    assert_eq!(commands, ["info", "create", "info"], "start не вызывался");
    assert!(!commands.iter().any(|command| command == "start"));

    // Смена operator test-mode identity A → B на том же endpoint также
    // запрещает stop/approve без нового плана (ownership закреплён на A).
    *runner.switch_to_b_after_create.lock().expect("switch") = false;
    runner.set_info(0, "daemon-A");
    state.set_r8a_config(test_config(
        &dir.0,
        executor.clone(),
        Some(test_mode(&endpoint, "daemon-B")),
    ));
    let stop_plan = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/stop"),
            &token,
            r#"{"environment_id":"env-host"}"#,
        ),
    )
    .await;
    assert!(stop_plan.starts_with("HTTP/1.1 200"), "{stop_plan}");
    let stop_digest =
        serde_json::from_str::<serde_json::Value>(body(&stop_plan)).expect("json")["plan_digest"]
            .as_str()
            .expect("digest")
            .to_string();
    let before = runner.commands().len();
    let approve_stop =
        format!(r#"{{"environment_id":"env-host","plan_digest":"{stop_digest}","action":"stop"}}"#);
    let denied = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            &approve_stop,
        ),
    )
    .await;
    assert!(denied.starts_with("HTTP/1.1 501"), "{denied}");
    assert_eq!(
        runner.commands().len(),
        before,
        "gate отказал до runtime-вызова"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r8a_test_mode_rejects_legacy_plan_only_record_until_new_plan_approved() {
    let dir = TempDir::new();
    let endpoint = harnessport_runtimes::local_endpoint(RuntimeKind::Docker).expect("endpoint");
    let runner = ScriptedRunner::new("daemon-A");
    let executor: Arc<dyn ContainerExecutor> = Arc::new(
        CertifiedRuntimeExecutor::new(runner.clone(), RuntimeKind::Docker, &endpoint, "daemon-A")
            .expect("test executor"),
    );
    // Старый/plan-only этап: production default-deny (runtime_test_mode = None).
    let (state, address, token) = start(
        &dir.0,
        vec![profile("sandbox-basic")],
        executor.clone(),
        grants(),
    )
    .await;
    let create = r#"{"runtime":"docker","environment_id":"env-host","profile_id":"sandbox-basic","request_key":"req-legacy"}"#;
    let legacy_created = request(address, &send("POST", "/v1/sandboxes", &token, create)).await;
    assert!(
        legacy_created.starts_with("HTTP/1.1 200"),
        "{legacy_created}"
    );
    let legacy_json: serde_json::Value = serde_json::from_str(body(&legacy_created)).expect("json");
    assert_eq!(legacy_json["sandbox"]["execution_mode"], "plan_only");
    assert!(legacy_json["sandbox"]["daemon_id"].is_null());
    let legacy_id = legacy_json["sandbox"]["id"]
        .as_str()
        .expect("id")
        .to_string();
    let legacy_digest = legacy_json["plan_digest"]
        .as_str()
        .expect("digest")
        .to_string();

    // Включаем disposable test mode: старый record без identity не переходит к
    // реальному исполнению, даже с точным digest; нужен новый план/approval.
    state.set_r8a_config(test_config(
        &dir.0,
        executor.clone(),
        Some(test_mode(&endpoint, "daemon-A")),
    ));
    let approve = format!(r#"{{"environment_id":"env-host","plan_digest":"{legacy_digest}"}}"#);
    let denied = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{legacy_id}/approve"),
            &token,
            &approve,
        ),
    )
    .await;
    assert!(denied.starts_with("HTTP/1.1 501"), "{denied}");
    assert_eq!(
        state.r8a_snapshot().sandboxes[&legacy_id].state,
        SandboxState::Planned
    );
    assert!(runner.calls.lock().expect("calls").is_empty());

    // Новый план с новым request_key получает runtime_test identity и исполняется.
    let create_new = r#"{"runtime":"docker","environment_id":"env-host","profile_id":"sandbox-basic","request_key":"req-new-plan"}"#;
    let new_created = request(address, &send("POST", "/v1/sandboxes", &token, create_new)).await;
    assert!(new_created.starts_with("HTTP/1.1 200"), "{new_created}");
    let new_json: serde_json::Value = serde_json::from_str(body(&new_created)).expect("json");
    assert_eq!(new_json["sandbox"]["execution_mode"], "runtime_test");
    assert_eq!(new_json["sandbox"]["daemon_id"], "daemon-A");
    let new_id = new_json["sandbox"]["id"].as_str().expect("id").to_string();
    let new_digest = new_json["plan_digest"]
        .as_str()
        .expect("digest")
        .to_string();
    let approve_new = format!(r#"{{"environment_id":"env-host","plan_digest":"{new_digest}"}}"#);
    let allowed = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{new_id}/approve"),
            &token,
            &approve_new,
        ),
    )
    .await;
    assert!(allowed.starts_with("HTTP/1.1 200"), "{allowed}");
    assert_eq!(
        state.r8a_snapshot().sandboxes[&new_id].state,
        SandboxState::Running
    );
    assert_eq!(runner.commands(), ["info", "create", "info", "start"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r8a_production_allow_real_execution_is_never_enabled_by_test_identity() {
    let dir = TempDir::new();
    let executor = Arc::new(RealRuntimeExecutor {
        calls: AtomicU64::new(0),
    });
    let (state, address, token) = start(
        &dir.0,
        vec![profile("sandbox-basic")],
        executor.clone(),
        grants(),
    )
    .await;
    // Без runtime_test_mode production default-deny: даже полный digest и
    // запись с test identity не пропускают requires_runtime executor.
    let create = r#"{"runtime":"docker","environment_id":"env-host","profile_id":"sandbox-basic","request_key":"req-prod-deny"}"#;
    let created = request(address, &send("POST", "/v1/sandboxes", &token, create)).await;
    let created_json: serde_json::Value = serde_json::from_str(body(&created)).expect("json");
    let id = created_json["sandbox"]["id"]
        .as_str()
        .expect("id")
        .to_string();
    let digest = created_json["plan_digest"]
        .as_str()
        .expect("digest")
        .to_string();
    let approve = format!(r#"{{"environment_id":"env-host","plan_digest":"{digest}"}}"#);
    let denied = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            &approve,
        ),
    )
    .await;
    assert!(denied.starts_with("HTTP/1.1 501"), "{denied}");
    assert_eq!(executor.calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        state.r8a_snapshot().sandboxes[&id].state,
        SandboxState::Planned
    );
}

struct TwoDaemonFixture {
    state: CoreState,
    address: SocketAddr,
    token: String,
    runner_a: ScriptedRunner,
    runner_b: ScriptedRunner,
    config_b: R8aConfig,
    config_executor_b_only: R8aConfig,
}

async fn setup_two_daemon_fixture(dir: &std::path::Path) -> TwoDaemonFixture {
    let endpoint = harnessport_runtimes::local_endpoint(RuntimeKind::Docker).expect("endpoint");
    let runner_a = ScriptedRunner::new("daemon-A");
    let runner_b = ScriptedRunner::new("daemon-B");
    let executor_a: Arc<dyn ContainerExecutor> = Arc::new(
        CertifiedRuntimeExecutor::new(runner_a.clone(), RuntimeKind::Docker, &endpoint, "daemon-A")
            .expect("executor A"),
    );
    let executor_b: Arc<dyn ContainerExecutor> = Arc::new(
        CertifiedRuntimeExecutor::new(runner_b.clone(), RuntimeKind::Docker, &endpoint, "daemon-B")
            .expect("executor B"),
    );
    let (state, address, token) = start(
        dir,
        vec![profile("sandbox-basic")],
        executor_a.clone(),
        grants(),
    )
    .await;
    let config_a = test_config(
        dir,
        executor_a.clone(),
        Some(test_mode(&endpoint, "daemon-A")),
    );
    let config_b = test_config(
        dir,
        executor_b.clone(),
        Some(test_mode(&endpoint, "daemon-B")),
    );
    let config_executor_b_only = test_config(
        dir,
        executor_b.clone(),
        Some(test_mode(&endpoint, "daemon-A")),
    );
    state.set_r8a_config(config_a.clone());
    TwoDaemonFixture {
        state,
        address,
        token,
        runner_a,
        runner_b,
        config_b,
        config_executor_b_only,
    }
}

async fn approve_sandbox(address: SocketAddr, token: &str, id: &str, digest: &str) -> String {
    let approve = format!(r#"{{"environment_id":"env-host","plan_digest":"{digest}"}}"#);
    request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            token,
            &approve,
        ),
    )
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r8a_operator_config_switch_a_to_b_before_approve_has_no_b_mutation() {
    let dir = TempDir::new();
    let fixture = setup_two_daemon_fixture(&dir.0).await;
    let (id, digest) = create_planned(fixture.address, &fixture.token, "req-config-before").await;
    fixture.state.set_r8a_config(fixture.config_b.clone());
    let response = approve_sandbox(fixture.address, &fixture.token, &id, &digest).await;
    assert!(response.starts_with("HTTP/1.1 501"), "{response}");
    assert_eq!(
        fixture.state.r8a_snapshot().sandboxes[&id].state,
        SandboxState::Planned
    );
    assert!(
        fixture.runner_b.calls.lock().expect("calls").is_empty(),
        "B не получил даже info"
    );
    assert!(fixture.runner_b.mutation_commands().is_empty());
    assert!(fixture.runner_a.mutation_commands().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r8a_executor_switch_a_to_b_before_approve_has_no_b_mutation() {
    let dir = TempDir::new();
    let fixture = setup_two_daemon_fixture(&dir.0).await;
    let (id, digest) = create_planned(fixture.address, &fixture.token, "req-executor-before").await;
    fixture
        .state
        .set_r8a_config(fixture.config_executor_b_only.clone());
    let response = approve_sandbox(fixture.address, &fixture.token, &id, &digest).await;
    assert!(response.starts_with("HTTP/1.1 501"), "{response}");
    assert_eq!(
        fixture.state.r8a_snapshot().sandboxes[&id].state,
        SandboxState::Planned
    );
    assert!(
        fixture.runner_b.calls.lock().expect("calls").is_empty(),
        "executor B отклонён до вызова runtime B"
    );
    assert!(fixture.runner_b.mutation_commands().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r8a_operator_config_switch_a_to_b_between_create_and_start_has_no_b_mutation() {
    let dir = TempDir::new();
    let fixture = setup_two_daemon_fixture(&dir.0).await;
    let (id, digest) = create_planned(fixture.address, &fixture.token, "req-config-mid").await;
    let state_hook = fixture.state.clone();
    let config_b = fixture.config_b.clone();
    fixture
        .runner_a
        .set_after_create_hook(move || state_hook.set_r8a_config(config_b.clone()));
    let response = approve_sandbox(fixture.address, &fixture.token, &id, &digest).await;
    assert!(response.starts_with("HTTP/1.1 501"), "{response}");
    assert_eq!(
        fixture.state.r8a_snapshot().sandboxes[&id].state,
        SandboxState::Created,
        "create выполнен, start отклонён gate после reload config B"
    );
    assert_eq!(
        fixture.runner_a.mutation_commands(),
        vec!["create"],
        "на A выполнен только create"
    );
    assert!(fixture.runner_b.calls.lock().expect("calls").is_empty());
    assert!(fixture.runner_b.mutation_commands().is_empty());
    assert!(
        !fixture
            .runner_a
            .commands()
            .iter()
            .any(|command| command == "start")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r8a_executor_switch_a_to_b_between_create_and_start_has_no_b_mutation() {
    let dir = TempDir::new();
    let fixture = setup_two_daemon_fixture(&dir.0).await;
    let (id, digest) = create_planned(fixture.address, &fixture.token, "req-executor-mid").await;
    let state_hook = fixture.state.clone();
    let config_executor_b_only = fixture.config_executor_b_only.clone();
    fixture.runner_a.set_after_create_hook(move || {
        state_hook.set_r8a_config(config_executor_b_only.clone());
    });
    let response = approve_sandbox(fixture.address, &fixture.token, &id, &digest).await;
    assert!(response.starts_with("HTTP/1.1 501"), "{response}");
    assert_eq!(
        fixture.state.r8a_snapshot().sandboxes[&id].state,
        SandboxState::Created
    );
    assert_eq!(fixture.runner_a.mutation_commands(), vec!["create"]);
    assert!(
        fixture.runner_b.calls.lock().expect("calls").is_empty(),
        "executor B с чужой identity отклонён до вызова runtime B"
    );
    assert!(fixture.runner_b.mutation_commands().is_empty());
    assert!(
        !fixture
            .runner_a
            .commands()
            .iter()
            .any(|command| command == "start")
    );
}

fn identityless_operator_config(
    root: &std::path::Path,
    endpoint: &str,
    daemon_id: &str,
    runner: ScriptedRunner,
) -> R8aConfig {
    let executor: Arc<dyn ContainerExecutor> = Arc::new(OperatorExecutor::new(runner));
    test_config(root, executor, Some(test_mode(endpoint, daemon_id)))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r8a_identityless_real_executor_before_approve_rejected_zero_calls_ownership_planned() {
    let dir = TempDir::new();
    let fixture = setup_two_daemon_fixture(&dir.0).await;
    let endpoint = harnessport_runtimes::local_endpoint(RuntimeKind::Docker).expect("endpoint");
    let (id, digest) =
        create_planned(fixture.address, &fixture.token, "req-identityless-before").await;

    // Подмена на публичный OperatorExecutor: requires_runtime=true, но
    // runtime_execution_identity = None при точном совпадении test mode.
    let identityless_runner = ScriptedRunner::new("daemon-A");
    fixture.state.set_r8a_config(identityless_operator_config(
        &dir.0,
        &endpoint,
        "daemon-A",
        identityless_runner.clone(),
    ));
    let response = approve_sandbox(fixture.address, &fixture.token, &id, &digest).await;
    assert!(response.starts_with("HTTP/1.1 501"), "{response}");
    assert!(
        identityless_runner.calls.lock().expect("calls").is_empty(),
        "zero runtime calls для executor без identity"
    );
    assert!(identityless_runner.mutation_commands().is_empty());
    assert_eq!(
        fixture.state.r8a_snapshot().sandboxes[&id].state,
        SandboxState::Planned,
        "ownership сохранён как Planned"
    );
    assert!(fixture.runner_a.mutation_commands().is_empty());
    assert!(fixture.runner_b.mutation_commands().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r8a_identityless_real_executor_between_create_and_start_rejected_zero_calls_ownership_created()
 {
    let dir = TempDir::new();
    let fixture = setup_two_daemon_fixture(&dir.0).await;
    let endpoint = harnessport_runtimes::local_endpoint(RuntimeKind::Docker).expect("endpoint");
    let (id, digest) =
        create_planned(fixture.address, &fixture.token, "req-identityless-mid").await;

    let identityless_runner = ScriptedRunner::new("daemon-A");
    let config_identityless =
        identityless_operator_config(&dir.0, &endpoint, "daemon-A", identityless_runner.clone());
    let state_hook = fixture.state.clone();
    fixture.runner_a.set_after_create_hook(move || {
        state_hook.set_r8a_config(config_identityless.clone());
    });
    let response = approve_sandbox(fixture.address, &fixture.token, &id, &digest).await;
    assert!(response.starts_with("HTTP/1.1 501"), "{response}");
    assert!(
        identityless_runner.calls.lock().expect("calls").is_empty(),
        "start не дошёл до identity-less executor: zero runtime calls"
    );
    assert!(identityless_runner.mutation_commands().is_empty());
    assert_eq!(
        fixture.state.r8a_snapshot().sandboxes[&id].state,
        SandboxState::Created,
        "create выполнен A, ownership сохранён как Created"
    );
    assert_eq!(fixture.runner_a.mutation_commands(), vec!["create"]);
    assert!(
        !fixture
            .runner_a
            .commands()
            .iter()
            .any(|command| command == "start")
    );
    assert!(fixture.runner_b.mutation_commands().is_empty());
}

const OWNED_FULL_ID: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const FOREIGN_FULL_ID: &str = "2222222222222222222222222222222222222222222222222222222222222222";

struct WrongInspectExecutor {
    inspect_id: String,
    plans: Mutex<Vec<ActionPlan>>,
}

#[async_trait]
impl ContainerExecutor for WrongInspectExecutor {
    async fn execute(&self, plan: &ActionPlan) -> Result<ActionOutcome, PortError> {
        self.plans.lock().expect("plans").push(plan.clone());
        let container_id = match plan.action {
            PlanAction::Create => Some(OWNED_FULL_ID.to_string()),
            PlanAction::Start | PlanAction::Stop | PlanAction::Remove => {
                Some(OWNED_FULL_ID.to_string())
            }
            _ => plan.container_id.clone(),
        };
        Ok(ActionOutcome {
            action: plan.action,
            container_id,
            detail: "wrong-inspect fixture".to_string(),
        })
    }

    async fn inspect_owned(
        &self,
        plan: &ActionPlan,
        _owner: &str,
        _request_key: &str,
    ) -> Result<InspectedContainer, PortError> {
        self.plans.lock().expect("plans").push(plan.clone());
        Ok(InspectedContainer {
            container_id: self.inspect_id.clone(),
            state: "running".to_string(),
        })
    }
}

#[tokio::test]
async fn r8a_inspect_identity_mismatch_blocks_stop_and_remove_without_mutation() {
    let dir = TempDir::new();
    let executor = Arc::new(WrongInspectExecutor {
        inspect_id: FOREIGN_FULL_ID.to_string(),
        plans: Mutex::new(Vec::new()),
    });
    let (state, address, token) = start(
        &dir.0,
        vec![profile("sandbox-basic")],
        executor.clone(),
        grants(),
    )
    .await;
    let (id, digest) = create_planned(address, &token, "req-wrong-inspect").await;
    let approve_create = format!(r#"{{"environment_id":"env-host","plan_digest":"{digest}"}}"#);
    let created = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            &approve_create,
        ),
    )
    .await;
    assert!(created.starts_with("HTTP/1.1 200"), "{created}");
    assert_eq!(
        state.r8a_snapshot().sandboxes[&id].state,
        SandboxState::Running
    );

    let stop = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/stop"),
            &token,
            r#"{"environment_id":"env-host"}"#,
        ),
    )
    .await;
    assert!(stop.starts_with("HTTP/1.1 200"), "{stop}");
    let stop_digest =
        serde_json::from_str::<serde_json::Value>(body(&stop)).expect("stop json")["plan_digest"]
            .as_str()
            .expect("digest")
            .to_string();
    let stop_approve =
        format!(r#"{{"environment_id":"env-host","plan_digest":"{stop_digest}","action":"stop"}}"#);
    let denied_stop = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            &stop_approve,
        ),
    )
    .await;
    assert!(
        denied_stop.starts_with("HTTP/1.1 409"),
        "mismatched inspect ID must reject before stop: {denied_stop}"
    );
    assert!(denied_stop.contains("durable receipt"), "{denied_stop}");
    assert_eq!(
        state.r8a_snapshot().sandboxes[&id].state,
        SandboxState::Running,
        "failed pre-stop inspect must restore previous state"
    );

    let remove = request(
        address,
        &send(
            "DELETE",
            &format!("/v1/sandboxes/{id}"),
            &token,
            r#"{"environment_id":"env-host"}"#,
        ),
    )
    .await;
    assert!(remove.starts_with("HTTP/1.1 200"), "{remove}");
    let remove_digest = serde_json::from_str::<serde_json::Value>(body(&remove))
        .expect("remove json")["plan_digest"]
        .as_str()
        .expect("digest")
        .to_string();
    let remove_approve = format!(
        r#"{{"environment_id":"env-host","plan_digest":"{remove_digest}","action":"remove"}}"#
    );
    let denied_remove = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            &remove_approve,
        ),
    )
    .await;
    assert!(
        denied_remove.starts_with("HTTP/1.1 409"),
        "mismatched inspect ID must reject before remove: {denied_remove}"
    );
    let plans = executor.plans.lock().expect("plans");
    assert!(
        !plans
            .iter()
            .any(|plan| matches!(plan.action, PlanAction::Stop | PlanAction::Remove)),
        "no stop/remove plan may be dispatched: {plans:?}"
    );
    assert_eq!(
        plans
            .iter()
            .filter(|plan| plan.action == PlanAction::Inspect)
            .count(),
        2,
        "bounded inspect before both stop and remove: {plans:?}"
    );
}

struct ReconcileExecutor {
    inspect_id: Mutex<String>,
    inspect_state: Mutex<String>,
    fail_start: bool,
    plans: Mutex<Vec<ActionPlan>>,
}

#[async_trait]
impl ContainerExecutor for ReconcileExecutor {
    async fn execute(&self, plan: &ActionPlan) -> Result<ActionOutcome, PortError> {
        self.plans.lock().expect("plans").push(plan.clone());
        match plan.action {
            PlanAction::Create => Ok(ActionOutcome {
                action: PlanAction::Create,
                container_id: Some(OWNED_FULL_ID.to_string()),
                detail: "reconcile create".to_string(),
            }),
            PlanAction::Start if self.fail_start => Err(PortError::new(
                ErrorCode::Timeout,
                "start unknown outcome fixture",
            )),
            PlanAction::Start => Ok(ActionOutcome {
                action: PlanAction::Start,
                container_id: Some(OWNED_FULL_ID.to_string()),
                detail: "reconcile start".to_string(),
            }),
            other => Ok(ActionOutcome {
                action: other,
                container_id: Some(OWNED_FULL_ID.to_string()),
                detail: "reconcile other".to_string(),
            }),
        }
    }

    async fn inspect_owned(
        &self,
        plan: &ActionPlan,
        _owner: &str,
        _request_key: &str,
    ) -> Result<InspectedContainer, PortError> {
        self.plans.lock().expect("plans").push(plan.clone());
        Ok(InspectedContainer {
            container_id: self.inspect_id.lock().expect("inspect id").clone(),
            state: self.inspect_state.lock().expect("inspect state").clone(),
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r8a_interrupted_sandbox_reconciles_only_with_matching_owned_inspect() {
    let dir = TempDir::new();
    let executor = Arc::new(ReconcileExecutor {
        inspect_id: Mutex::new(OWNED_FULL_ID.to_string()),
        inspect_state: Mutex::new("running".to_string()),
        fail_start: true,
        plans: Mutex::new(Vec::new()),
    });
    let (state, address, token) = start(
        &dir.0,
        vec![profile("sandbox-basic")],
        executor.clone(),
        grants(),
    )
    .await;
    let (id, digest) = create_planned(address, &token, "req-reconcile").await;
    let approve_create = format!(r#"{{"environment_id":"env-host","plan_digest":"{digest}"}}"#);
    let failed = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            &approve_create,
        ),
    )
    .await;
    assert!(failed.starts_with("HTTP/1.1 504"), "{failed}");
    let snapshot = state.r8a_snapshot();
    assert_eq!(snapshot.sandboxes[&id].state, SandboxState::Interrupted);
    assert_eq!(
        snapshot.sandboxes[&id].container_id.as_deref(),
        Some(OWNED_FULL_ID)
    );
    let before_owner_pid = snapshot.sandboxes[&id].owner_pid;

    // Missing scoped grant is denied without any inspect state transition.
    let mut no_reconcile = grants();
    no_reconcile.retain(|grant| grant.permission != "sandbox.reconcile");
    let mut cfg = test_config(&dir.0, executor.clone(), None);
    cfg.grants = no_reconcile;
    state.set_r8a_config(cfg);
    let denied = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/reconcile"),
            &token,
            r#"{"environment_id":"env-host"}"#,
        ),
    )
    .await;
    assert!(denied.starts_with("HTTP/1.1 403"), "{denied}");
    assert_eq!(
        state.r8a_snapshot().sandboxes[&id].state,
        SandboxState::Interrupted
    );
    state.set_r8a_config(test_config(&dir.0, executor.clone(), None));

    // Foreign inspect ID fails closed and leaves the record interrupted.
    *executor.inspect_id.lock().expect("inspect id") = FOREIGN_FULL_ID.to_string();
    let foreign = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/reconcile"),
            &token,
            r#"{"environment_id":"env-host"}"#,
        ),
    )
    .await;
    assert!(foreign.starts_with("HTTP/1.1 409"), "{foreign}");
    assert_eq!(
        state.r8a_snapshot().sandboxes[&id].state,
        SandboxState::Interrupted
    );

    *executor.inspect_id.lock().expect("inspect id") = OWNED_FULL_ID.to_string();
    *executor.inspect_state.lock().expect("inspect state") = "running".to_string();
    let reconciled = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/reconcile"),
            &token,
            r#"{"environment_id":"env-host"}"#,
        ),
    )
    .await;
    assert!(reconciled.starts_with("HTTP/1.1 200"), "{reconciled}");
    let reconciled_json: serde_json::Value =
        serde_json::from_str(body(&reconciled)).expect("reconcile json");
    assert_eq!(reconciled_json["sandbox"]["state"], "running");
    assert_eq!(reconciled_json["inspected_state"], "running");
    let snapshot = state.r8a_snapshot();
    let sandbox = &snapshot.sandboxes[&id];
    assert_eq!(sandbox.state, SandboxState::Running);
    assert_eq!(
        sandbox.owner_pid,
        std::process::id(),
        "reconcile binds ownership to current Core after verified inspect"
    );
    let _ = before_owner_pid;
    let env = sandbox
        .container_environment
        .as_ref()
        .expect("container environment reference");
    assert_eq!(env.kind, EnvironmentKind::Container);
    assert_eq!(env.host_os, HostOs::Linux);
    assert_eq!(env.state, EnvironmentState::Online);
    assert!(env.locator.starts_with("container://docker/"));
    {
        let registry = state.registry.lock().expect("registry");
        let stored = registry
            .list_environments()
            .expect("environments")
            .into_iter()
            .find(|item| item.id == env.id)
            .expect("container environment stored in registry");
        assert_eq!(stored.kind, EnvironmentKind::Container);
        assert_eq!(stored.state, EnvironmentState::Online);
    }

    let inspect_plan = executor
        .plans
        .lock()
        .expect("plans")
        .iter()
        .find(|plan| plan.action == PlanAction::Inspect)
        .cloned()
        .expect("inspect plan");
    assert_eq!(
        inspect_plan.argv,
        vec![
            "docker".to_string(),
            "-H".to_string(),
            harnessport_runtimes::local_endpoint(RuntimeKind::Docker).expect("endpoint"),
            "inspect".to_string(),
            "--type".to_string(),
            "container".to_string(),
            "--format".to_string(),
            harnessport_runtimes::CONTAINER_INSPECT_FORMAT.to_string(),
            OWNED_FULL_ID.to_string(),
        ],
        "inspect обязан быть container-only с точным форматом и pinned endpoint"
    );
    assert_eq!(
        executor
            .plans
            .lock()
            .expect("plans")
            .iter()
            .filter(|plan| plan.action == PlanAction::Start)
            .count(),
        1,
        "reconcile не повторяет start"
    );

    // Scoped read requires environment_id and returns the container env ref.
    let no_query = request(
        address,
        &send("GET", &format!("/v1/sandboxes/{id}"), &token, ""),
    )
    .await;
    assert!(no_query.starts_with("HTTP/1.1 400"), "{no_query}");
    let wrong_env = request(
        address,
        &send(
            "GET",
            &format!("/v1/sandboxes/{id}?environment_id=env-other"),
            &token,
            "",
        ),
    )
    .await;
    assert!(wrong_env.starts_with("HTTP/1.1 403"), "{wrong_env}");
    let scoped = request(
        address,
        &send(
            "GET",
            &format!("/v1/sandboxes/{id}?environment_id=env-host"),
            &token,
            "",
        ),
    )
    .await;
    assert!(scoped.starts_with("HTTP/1.1 200"), "{scoped}");
    assert!(scoped.contains("\"kind\":\"container\""), "{scoped}");
}

#[tokio::test]
async fn r8a_terminal_task_blocks_new_sandbox_but_allows_cleanup() {
    let dir = TempDir::new();
    let executor = Arc::new(FixtureExecutor::default());
    let (state, address, token) = start(
        &dir.0,
        vec![profile("sandbox-basic")],
        executor.clone(),
        grants(),
    )
    .await;
    let terminal_states = [
        TASK_COMPLETED,
        TASK_FAILED,
        TASK_CANCELED,
        TASK_UNKNOWN,
        TASK_DISCONNECTED,
    ];
    {
        let registry = state.registry.lock().expect("registry");
        registry
            .upsert_environment(&EnvironmentDescriptor {
                id: EnvironmentId::new("env-host").expect("env"),
                host_os: HostOs::Linux,
                kind: EnvironmentKind::Host,
                locator: "fixture://r8a-task".to_string(),
                state: EnvironmentState::Online,
            })
            .expect("environment");
        for (index, task_state) in terminal_states.iter().enumerate() {
            let mut record = task_record(
                &format!("t-term-{index}"),
                EnvironmentId::new("env-host").expect("env"),
            );
            record.task.request_id = format!("req-term-{index}");
            record.task.session_ref.native_session_id = format!("ses-term-{index}");
            record.state = (*task_state).to_string();
            registry
                .upsert_session(&record.task.session_ref, "observed")
                .expect("session");
            assert!(
                registry
                    .create_r7_task_atomic(
                        &record,
                        &format!("key-term-{index}"),
                        &format!("fp-term-{index}"),
                        1,
                        1,
                    )
                    .expect("insert")
            );
        }
        let mut active = task_record("t-active", EnvironmentId::new("env-host").expect("env"));
        active.task.request_id = "req-active".to_string();
        active.task.session_ref.native_session_id = "ses-active".to_string();
        registry
            .upsert_session(&active.task.session_ref, "observed")
            .expect("session active");
        assert!(
            registry
                .create_r7_task_atomic(&active, "key-active", "fp-active", 1, 1)
                .expect("insert active")
        );
    }
    for (index, _) in terminal_states.iter().enumerate() {
        let create = format!(
            r#"{{"runtime":"docker","environment_id":"env-host","profile_id":"sandbox-basic","request_key":"rq-term-{index}","task_id":"t-term-{index}"}}"#
        );
        let rejected = request(address, &send("POST", "/v1/sandboxes", &token, &create)).await;
        assert!(
            rejected.starts_with("HTTP/1.1 409"),
            "terminal task must not get a sandbox: {rejected}"
        );
    }
    let create = r#"{"runtime":"docker","environment_id":"env-host","profile_id":"sandbox-basic","request_key":"rq-active","task_id":"t-active"}"#;
    let created = request(address, &send("POST", "/v1/sandboxes", &token, create)).await;
    assert!(created.starts_with("HTTP/1.1 200"), "{created}");
    let created_json: serde_json::Value =
        serde_json::from_str(body(&created)).expect("create json");
    let id = created_json["sandbox"]["id"]
        .as_str()
        .expect("id")
        .to_string();
    let digest = created_json["plan_digest"]
        .as_str()
        .expect("digest")
        .to_string();
    let approve = format!(r#"{{"environment_id":"env-host","plan_digest":"{digest}"}}"#);
    let approved = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            &approve,
        ),
    )
    .await;
    assert!(approved.starts_with("HTTP/1.1 200"), "{approved}");
    {
        let registry = state.registry.lock().expect("registry");
        assert!(
            registry
                .update_r7_task("t-active", TASK_COMPLETED, None, None, None, false)
                .expect("complete task")
        );
    }
    // Cleanup of an already running sandbox is not blocked by task lifecycle.
    let stop = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/stop"),
            &token,
            r#"{"environment_id":"env-host"}"#,
        ),
    )
    .await;
    assert!(stop.starts_with("HTTP/1.1 200"), "{stop}");
    let stop_digest =
        serde_json::from_str::<serde_json::Value>(body(&stop)).expect("stop json")["plan_digest"]
            .as_str()
            .expect("digest")
            .to_string();
    let stop_approve =
        format!(r#"{{"environment_id":"env-host","plan_digest":"{stop_digest}","action":"stop"}}"#);
    let stopped = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            &stop_approve,
        ),
    )
    .await;
    assert!(stopped.starts_with("HTTP/1.1 200"), "{stopped}");
    assert_eq!(
        state.r8a_snapshot().sandboxes[&id].state,
        SandboxState::Stopped
    );
}

#[tokio::test]
async fn r8a_profile_removal_does_not_block_cleanup() {
    let dir = TempDir::new();
    let executor = Arc::new(FixtureExecutor::default());
    let (state, address, token) = start(
        &dir.0,
        vec![profile("sandbox-basic")],
        executor.clone(),
        grants(),
    )
    .await;
    let (id, digest) = create_planned(address, &token, "req-profile-removed").await;
    let approve = format!(r#"{{"environment_id":"env-host","plan_digest":"{digest}"}}"#);
    let created = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            &approve,
        ),
    )
    .await;
    assert!(created.starts_with("HTTP/1.1 200"), "{created}");
    let env_ref = state.r8a_snapshot().sandboxes[&id]
        .container_environment
        .clone()
        .expect("environment ref");
    assert_eq!(env_ref.kind, EnvironmentKind::Container);
    assert_eq!(env_ref.state, EnvironmentState::Online);

    let mut cfg = test_config(&dir.0, executor.clone(), None);
    cfg.profiles.clear();
    state.set_r8a_config(cfg);
    let stop = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/stop"),
            &token,
            r#"{"environment_id":"env-host"}"#,
        ),
    )
    .await;
    assert!(stop.starts_with("HTTP/1.1 200"), "{stop}");
    let stop_digest =
        serde_json::from_str::<serde_json::Value>(body(&stop)).expect("stop json")["plan_digest"]
            .as_str()
            .expect("digest")
            .to_string();
    let stop_approve =
        format!(r#"{{"environment_id":"env-host","plan_digest":"{stop_digest}","action":"stop"}}"#);
    let stopped = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            &stop_approve,
        ),
    )
    .await;
    assert!(stopped.starts_with("HTTP/1.1 200"), "{stopped}");
    assert_eq!(
        state.r8a_snapshot().sandboxes[&id].state,
        SandboxState::Stopped
    );
    let remove = request(
        address,
        &send(
            "DELETE",
            &format!("/v1/sandboxes/{id}"),
            &token,
            r#"{"environment_id":"env-host"}"#,
        ),
    )
    .await;
    assert!(remove.starts_with("HTTP/1.1 200"), "{remove}");
    let remove_digest = serde_json::from_str::<serde_json::Value>(body(&remove))
        .expect("remove json")["plan_digest"]
        .as_str()
        .expect("digest")
        .to_string();
    let remove_approve = format!(
        r#"{{"environment_id":"env-host","plan_digest":"{remove_digest}","action":"remove"}}"#
    );
    let removed = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            &remove_approve,
        ),
    )
    .await;
    assert!(removed.starts_with("HTTP/1.1 200"), "{removed}");
    assert!(state.r8a_snapshot().sandboxes.is_empty());
}

struct TimeoutExecutor {
    delay_action: Mutex<Option<PlanAction>>,
    plans: Mutex<Vec<ActionPlan>>,
}

#[async_trait]
impl ContainerExecutor for TimeoutExecutor {
    async fn execute(&self, plan: &ActionPlan) -> Result<ActionOutcome, PortError> {
        self.plans.lock().expect("plans").push(plan.clone());
        let should_delay = *self.delay_action.lock().expect("delay") == Some(plan.action);
        if should_delay {
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
        let container_id = match plan.action {
            PlanAction::Create | PlanAction::Start | PlanAction::Stop | PlanAction::Remove => {
                Some(OWNED_FULL_ID.to_string())
            }
            _ => plan.container_id.clone(),
        };
        Ok(ActionOutcome {
            action: plan.action,
            container_id,
            detail: "timeout fixture".to_string(),
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r8a_bounded_timeouts_do_not_dispatch_cleanup_after_hung_inspect() {
    let dir = TempDir::new();
    let executor = Arc::new(TimeoutExecutor {
        delay_action: Mutex::new(None),
        plans: Mutex::new(Vec::new()),
    });
    let (state, address, token) = start(
        &dir.0,
        vec![profile("sandbox-basic")],
        executor.clone(),
        grants(),
    )
    .await;
    let (id, digest) = create_planned(address, &token, "req-inspect-timeout").await;
    let approve = format!(r#"{{"environment_id":"env-host","plan_digest":"{digest}"}}"#);
    let created = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            &approve,
        ),
    )
    .await;
    assert!(created.starts_with("HTTP/1.1 200"), "{created}");
    assert_eq!(
        state.r8a_snapshot().sandboxes[&id].state,
        SandboxState::Running
    );

    let mut cfg = test_config(&dir.0, executor.clone(), None);
    cfg.inspect_timeout = Duration::from_millis(40);
    cfg.execution_timeout = Duration::from_secs(5);
    state.set_r8a_config(cfg);
    *executor.delay_action.lock().expect("delay") = Some(PlanAction::Inspect);
    let stop = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/stop"),
            &token,
            r#"{"environment_id":"env-host"}"#,
        ),
    )
    .await;
    assert!(stop.starts_with("HTTP/1.1 200"), "{stop}");
    let stop_digest =
        serde_json::from_str::<serde_json::Value>(body(&stop)).expect("stop json")["plan_digest"]
            .as_str()
            .expect("digest")
            .to_string();
    let stop_approve =
        format!(r#"{{"environment_id":"env-host","plan_digest":"{stop_digest}","action":"stop"}}"#);
    let timed_out = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            &stop_approve,
        ),
    )
    .await;
    assert!(timed_out.starts_with("HTTP/1.1 504"), "{timed_out}");
    assert_eq!(
        state.r8a_snapshot().sandboxes[&id].state,
        SandboxState::Running,
        "pre-stop inspect timeout must restore previous state"
    );
    assert!(
        !executor
            .plans
            .lock()
            .expect("plans")
            .iter()
            .any(|plan| plan.action == PlanAction::Stop),
        "stop must not dispatch after timed-out inspect"
    );

    // After the runtime recovers, the same saved plan may be approved again.
    *executor.delay_action.lock().expect("delay") = None;
    state.set_r8a_config(test_config(&dir.0, executor.clone(), None));
    let recovered = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            &stop_approve,
        ),
    )
    .await;
    assert!(recovered.starts_with("HTTP/1.1 200"), "{recovered}");
    assert_eq!(
        state.r8a_snapshot().sandboxes[&id].state,
        SandboxState::Stopped
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r8a_bounded_timeout_on_executor_marks_interrupted_without_retry() {
    let dir = TempDir::new();
    let executor = Arc::new(TimeoutExecutor {
        delay_action: Mutex::new(Some(PlanAction::Start)),
        plans: Mutex::new(Vec::new()),
    });
    let (state, address, token) = start(
        &dir.0,
        vec![profile("sandbox-basic")],
        executor.clone(),
        grants(),
    )
    .await;
    let mut cfg = test_config(&dir.0, executor.clone(), None);
    cfg.execution_timeout = Duration::from_millis(40);
    state.set_r8a_config(cfg);
    let (id, digest) = create_planned(address, &token, "req-start-timeout").await;
    let approve = format!(r#"{{"environment_id":"env-host","plan_digest":"{digest}"}}"#);
    let timed_out = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            &approve,
        ),
    )
    .await;
    assert!(timed_out.starts_with("HTTP/1.1 504"), "{timed_out}");
    let snapshot = state.r8a_snapshot();
    assert_eq!(snapshot.sandboxes[&id].state, SandboxState::Interrupted);
    assert_eq!(
        snapshot.sandboxes[&id].container_id.as_deref(),
        Some(OWNED_FULL_ID),
        "container id from create receipt preserved after start timeout"
    );
    let replay = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            &approve,
        ),
    )
    .await;
    assert!(replay.starts_with("HTTP/1.1 409"), "{replay}");
    assert_eq!(
        executor
            .plans
            .lock()
            .expect("plans")
            .iter()
            .filter(|plan| plan.action == PlanAction::Start)
            .count(),
        1,
        "start не повторяется автоматически"
    );
}

#[tokio::test]
async fn r8a_candidate_detail_is_sanitized_and_owned_inspect_is_scoped() {
    let dir = TempDir::new();
    let executor = Arc::new(FixtureExecutor::default());
    let (state, address, token) = start(
        &dir.0,
        vec![profile("sandbox-basic")],
        executor.clone(),
        grants(),
    )
    .await;

    let anonymous = request(
        address,
        &get("/v1/runtimes/docker/containers/abc123", "bad"),
    )
    .await;
    assert!(anonymous.starts_with("HTTP/1.1 401"), "{anonymous}");
    let detail = request(
        address,
        &get("/v1/runtimes/docker/containers/abc123", &token),
    )
    .await;
    assert!(detail.starts_with("HTTP/1.1 200"), "{detail}");
    assert!(detail.contains("\"id\":\"abc123\""), "{detail}");
    assert!(detail.contains("\"origin\":\"external\""), "{detail}");
    assert!(detail.contains("\"control\":\"observe\""), "{detail}");
    assert!(detail.contains("\"native\":\"NOT_VERIFIED\""), "{detail}");
    assert!(!detail.contains("argv"), "{detail}");
    let wrong_runtime = request(
        address,
        &get("/v1/runtimes/podman/containers/abc123", &token),
    )
    .await;
    assert!(wrong_runtime.starts_with("HTTP/1.1 404"), "{wrong_runtime}");
    let unknown = request(address, &get("/v1/runtimes/docker/containers/ffff", &token)).await;
    assert!(unknown.starts_with("HTTP/1.1 404"), "{unknown}");

    let (id, digest) = create_planned(address, &token, "req-inspect-route").await;
    let approve = format!(r#"{{"environment_id":"env-host","plan_digest":"{digest}"}}"#);
    let created = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            &approve,
        ),
    )
    .await;
    assert!(created.starts_with("HTTP/1.1 200"), "{created}");

    let missing_env = request(
        address,
        &get(&format!("/v1/sandboxes/{id}/inspect"), &token),
    )
    .await;
    assert!(missing_env.starts_with("HTTP/1.1 400"), "{missing_env}");
    let wrong_env = request(
        address,
        &get(
            &format!("/v1/sandboxes/{id}/inspect?environment_id=env-other"),
            &token,
        ),
    )
    .await;
    assert!(wrong_env.starts_with("HTTP/1.1 403"), "{wrong_env}");

    let mut no_inspect = grants();
    no_inspect.retain(|grant| grant.permission != "container.inspect");
    let mut restricted = test_config(&dir.0, executor.clone(), None);
    restricted.grants = no_inspect;
    state.set_r8a_config(restricted);
    let denied = request(
        address,
        &get(
            &format!("/v1/sandboxes/{id}/inspect?environment_id=env-host"),
            &token,
        ),
    )
    .await;
    assert!(denied.starts_with("HTTP/1.1 403"), "{denied}");

    state.set_r8a_config(test_config(&dir.0, executor.clone(), None));
    // The default fixture executor does not require a runtime identity, so
    // the read-only owned inspect proceeds through the saved durable identity.
    let allowed = request(
        address,
        &get(
            &format!("/v1/sandboxes/{id}/inspect?environment_id=env-host"),
            &token,
        ),
    )
    .await;
    assert!(allowed.starts_with("HTTP/1.1 200"), "{allowed}");
    assert!(allowed.contains("\"ownership_verified\":true"), "{allowed}");
    assert!(allowed.contains("\"container_id\":\"ctr-1\""), "{allowed}");
    assert!(allowed.contains("\"native\":\"NOT_VERIFIED\""), "{allowed}");
    assert!(
        executor
            .plans
            .lock()
            .expect("plans")
            .iter()
            .any(|plan| plan.action == PlanAction::Inspect),
        "owned inspect must use the container-only inspect plan"
    );
}

#[tokio::test]
async fn r8a_podman_plans_use_url_flag_and_isolated_create_flags() {
    let dir = TempDir::new();
    let (state, address, token) = start(
        &dir.0,
        vec![profile("sandbox-basic")],
        Arc::new(FixtureExecutor::default()),
        grants(),
    )
    .await;
    let create = r#"{"runtime":"podman","environment_id":"env-host","profile_id":"sandbox-basic","request_key":"req-podman"}"#;
    let response = request(address, &send("POST", "/v1/sandboxes", &token, create)).await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let value: serde_json::Value = serde_json::from_str(body(&response)).expect("json");
    let argv = value["plan"]["argv"]
        .as_array()
        .expect("argv")
        .iter()
        .map(|item| item.as_str().expect("str"))
        .collect::<Vec<_>>();
    assert_eq!(argv[0], "podman");
    assert_eq!(argv[1], "--url");
    assert!(argv[2].starts_with("unix:///"), "{argv:?}");
    assert!(argv.contains(&"--network"), "{argv:?}");
    assert!(argv.contains(&"none"), "{argv:?}");
    assert!(argv.contains(&"--pull"), "{argv:?}");
    assert!(argv.contains(&"never"), "{argv:?}");
    assert!(argv.contains(&"--cap-drop"), "{argv:?}");
    assert!(argv.contains(&"ALL"), "{argv:?}");
    assert!(argv.contains(&"--security-opt"), "{argv:?}");
    assert!(argv.contains(&"no-new-privileges"), "{argv:?}");
    let id = value["sandbox"]["id"].as_str().expect("id").to_string();
    assert_eq!(
        state.r8a_snapshot().sandboxes[&id].state,
        SandboxState::Planned
    );
}

#[tokio::test]
async fn r8a_caller_supplied_executable_argv_image_or_path_is_rejected() {
    let dir = TempDir::new();
    let executor = Arc::new(FixtureExecutor::default());
    let (state, address, token) = start(
        &dir.0,
        vec![profile("sandbox-basic")],
        executor.clone(),
        grants(),
    )
    .await;
    let create = r#"{"runtime":"docker","environment_id":"env-host","profile_id":"sandbox-basic","request_key":"req-extra","argv":["/bin/sh"],"image":"alpine:latest","endpoint":"tcp://evil:2375","path":"/etc"}"#;
    let rejected = request(address, &send("POST", "/v1/sandboxes", &token, create)).await;
    assert!(rejected.starts_with("HTTP/1.1 422"), "{rejected}");
    assert!(state.r8a_snapshot().sandboxes.is_empty());
    let attach = r#"{"runtime":"docker","environment_id":"env-host","executable":"/bin/sh"}"#;
    let rejected_attach = request(
        address,
        &send("POST", "/v1/containers/abc123/attach", &token, attach),
    )
    .await;
    assert!(
        rejected_attach.starts_with("HTTP/1.1 422"),
        "{rejected_attach}"
    );
    assert!(state.r8a_snapshot().attachments.is_empty());
    let probe =
        r#"{"runtime":"docker","environment_id":"env-host","socket":"/var/run/docker.sock"}"#;
    let rejected_probe = request(
        address,
        &send("POST", "/v1/containers/abc123/probe-plan", &token, probe),
    )
    .await;
    assert!(
        rejected_probe.starts_with("HTTP/1.1 422"),
        "{rejected_probe}"
    );
    assert!(executor.plans.lock().expect("plans").is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r8a_approve_client_drop_does_not_leave_executing_or_repeat() {
    use harnessport_core::r8a::SandboxState;
    let dir = TempDir::new();
    let recorder = Arc::new(FixtureExecutor::default());
    let executor = Arc::new(SlowExecutor {
        inner: recorder.clone(),
        delay: tokio::time::Duration::from_millis(350),
    });
    let (state, address, token) =
        start(&dir.0, vec![profile("sandbox-basic")], executor, grants()).await;
    let create = r#"{"runtime":"docker","environment_id":"env-host","profile_id":"sandbox-basic","request_key":"req-approve-drop"}"#;
    let created = request(address, &send("POST", "/v1/sandboxes", &token, create)).await;
    let created_body: serde_json::Value = serde_json::from_str(body(&created)).expect("json");
    let digest = created_body["plan_digest"]
        .as_str()
        .expect("digest")
        .to_string();
    let id = created_body["sandbox"]["id"]
        .as_str()
        .expect("id")
        .to_string();
    // Durable claim и executor уже в полёте; обрываем HTTP-клиент.
    let approve_body = format!(r#"{{"environment_id":"env-host","plan_digest":"{digest}"}}"#);
    let path = format!("/v1/sandboxes/{id}/approve");
    let raw = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{approve_body}",
        approve_body.len()
    );
    let mut stream = TcpStream::connect(address).await.expect("connect");
    stream.write_all(raw.as_bytes()).await.expect("write");
    stream.flush().await.expect("flush");
    tokio::time::sleep(Duration::from_millis(120)).await;
    drop(stream);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    let final_state = loop {
        let snapshot = state.r8a_snapshot();
        let current = snapshot.sandboxes.get(&id).expect("sandbox").state;
        if current != SandboxState::Executing {
            break current;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "sandbox навсегда остался executing после обрыва клиента"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    };
    assert_eq!(
        final_state,
        SandboxState::Running,
        "detached approve обязан довести ownership до проверенного running"
    );
    let plans = recorder.plans.lock().expect("plans").clone();
    assert_eq!(
        plans
            .iter()
            .filter(|plan| plan.action == PlanAction::Create)
            .count(),
        1,
        "executor не должен повторять create после обрыва клиента"
    );
    assert_eq!(
        plans
            .iter()
            .filter(|plan| plan.action == PlanAction::Start)
            .count(),
        1
    );
    // Следующий GET видит терминальное ownership и не получает чужой ответ.
    let fetched = request(
        address,
        &get(
            &format!("/v1/sandboxes/{id}?environment_id=env-host"),
            &token,
        ),
    )
    .await;
    assert!(fetched.starts_with("HTTP/1.1 200"), "{fetched}");
    let fetched: serde_json::Value = serde_json::from_str(body(&fetched)).expect("json");
    assert_eq!(fetched["sandbox"]["state"], "running");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r8a_orphaned_stopped_sandbox_reconciles_and_removes_after_restart() {
    let dir = TempDir::new();
    let fixture = Arc::new(FixtureExecutor::default());
    let (state, address, token, server) = start_full_with_server(
        &dir.0,
        vec![profile("sandbox-basic")],
        fixture,
        grants(),
        MountPolicy {
            allowed_roots: vec![mount_root(&dir.0)],
        },
    )
    .await;
    let id = create_stopped(address, &token, "req-orphan-reconcile").await;
    let snapshot = state.r8a_snapshot();
    assert_eq!(snapshot.sandboxes[&id].state, SandboxState::Stopped);
    let container_id = snapshot.sandboxes[&id]
        .container_id
        .clone()
        .expect("stopped fixture must have container id");
    server.abort();
    let _ = server.await;
    drop(state);

    rewrite_ownership_owner(&dir.0, 0, 0);
    let executor = Arc::new(ReconcileExecutor {
        inspect_id: Mutex::new(container_id.clone()),
        inspect_state: Mutex::new("exited".to_string()),
        fail_start: false,
        plans: Mutex::new(Vec::new()),
    });
    let (state, address, token, server) = start_full_with_server(
        &dir.0,
        vec![profile("sandbox-basic")],
        executor.clone(),
        grants(),
        MountPolicy {
            allowed_roots: vec![mount_root(&dir.0)],
        },
    )
    .await;
    let restarted = state.r8a_snapshot();
    assert_eq!(
        restarted.sandboxes[&id].state,
        SandboxState::Stopped,
        "stopped record must remain stopped after restart"
    );
    assert_eq!(restarted.sandboxes[&id].owner_pid, 0);

    let reconciled = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/reconcile"),
            &token,
            r#"{"environment_id":"env-host"}"#,
        ),
    )
    .await;
    assert!(reconciled.starts_with("HTTP/1.1 200"), "{reconciled}");
    let reconciled: serde_json::Value =
        serde_json::from_str(body(&reconciled)).expect("reconcile json");
    assert_eq!(reconciled["sandbox"]["state"], "stopped");
    assert_eq!(reconciled["inspected_state"], "exited");
    let after_reconcile = state.r8a_snapshot();
    let sandbox = &after_reconcile.sandboxes[&id];
    assert_eq!(sandbox.owner_pid, std::process::id());
    assert_eq!(sandbox.state, SandboxState::Stopped);
    let env = sandbox
        .container_environment
        .as_ref()
        .expect("container environment after reconcile");
    assert_eq!(env.state, EnvironmentState::Online);
    {
        let registry = state.registry.lock().expect("registry");
        let stored = registry
            .list_environments()
            .expect("environments")
            .into_iter()
            .find(|item| item.id == env.id)
            .expect("container environment registered");
        assert_eq!(stored.state, EnvironmentState::Online);
    }

    let remove = request(
        address,
        &send(
            "DELETE",
            &format!("/v1/sandboxes/{id}"),
            &token,
            r#"{"environment_id":"env-host"}"#,
        ),
    )
    .await;
    assert!(remove.starts_with("HTTP/1.1 200"), "{remove}");
    let remove_digest = serde_json::from_str::<serde_json::Value>(body(&remove))
        .expect("remove json")["plan_digest"]
        .as_str()
        .expect("remove digest")
        .to_string();
    let remove_approve = format!(
        r#"{{"environment_id":"env-host","plan_digest":"{remove_digest}","action":"remove"}}"#
    );
    let removed = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            &remove_approve,
        ),
    )
    .await;
    assert!(removed.starts_with("HTTP/1.1 200"), "{removed}");
    assert!(state.r8a_snapshot().sandboxes.is_empty());

    let actions: Vec<PlanAction> = executor
        .plans
        .lock()
        .expect("plans")
        .iter()
        .map(|plan| plan.action)
        .collect();
    assert_eq!(
        actions,
        vec![PlanAction::Inspect, PlanAction::Inspect, PlanAction::Remove],
        "reconcile then remove must inspect before each mutation and never stop: {actions:?}"
    );
    server.abort();
    let _ = server.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r8a_orphaned_stopped_sandbox_remove_reclaims_only_after_owned_inspect() {
    let dir = TempDir::new();
    let fixture = Arc::new(FixtureExecutor::default());
    let (state, address, token, server) = start_full_with_server(
        &dir.0,
        vec![profile("sandbox-basic")],
        fixture,
        grants(),
        MountPolicy {
            allowed_roots: vec![mount_root(&dir.0)],
        },
    )
    .await;
    let id = create_stopped(address, &token, "req-orphan-remove").await;
    assert!(state.r8a_snapshot().sandboxes[&id].container_id.is_some());
    server.abort();
    let _ = server.await;
    drop(state);
    rewrite_ownership_owner(&dir.0, 0, 0);

    let executor = Arc::new(FixtureExecutor::default());
    let (state, address, token, server) = start_full_with_server(
        &dir.0,
        vec![profile("sandbox-basic")],
        executor.clone(),
        grants(),
        MountPolicy {
            allowed_roots: vec![mount_root(&dir.0)],
        },
    )
    .await;
    assert_eq!(
        state.r8a_snapshot().sandboxes[&id].state,
        SandboxState::Stopped
    );

    let remove = request(
        address,
        &send(
            "DELETE",
            &format!("/v1/sandboxes/{id}"),
            &token,
            r#"{"environment_id":"env-host"}"#,
        ),
    )
    .await;
    assert!(remove.starts_with("HTTP/1.1 200"), "{remove}");
    let remove_digest = serde_json::from_str::<serde_json::Value>(body(&remove))
        .expect("remove json")["plan_digest"]
        .as_str()
        .expect("remove digest")
        .to_string();
    let remove_approve = format!(
        r#"{{"environment_id":"env-host","plan_digest":"{remove_digest}","action":"remove"}}"#
    );
    let removed = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            &remove_approve,
        ),
    )
    .await;
    assert!(removed.starts_with("HTTP/1.1 200"), "{removed}");
    assert!(state.r8a_snapshot().sandboxes.is_empty());
    let actions: Vec<PlanAction> = executor
        .plans
        .lock()
        .expect("plans")
        .iter()
        .map(|plan| plan.action)
        .collect();
    assert_eq!(
        actions,
        vec![PlanAction::Inspect, PlanAction::Remove],
        "orphaned remove must inspect exact owned id before remove: {actions:?}"
    );
    server.abort();
    let _ = server.await;
}

#[cfg(target_os = "linux")]
fn proc_start(pid: u32) -> u64 {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).expect("proc stat");
    let rest = text.rsplit_once(')').expect("stat fields").1;
    rest.split_whitespace()
        .nth(19)
        .expect("starttime")
        .parse()
        .expect("starttime number")
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r8a_live_foreign_owner_blocks_reconcile_remove_and_approve_after_restart() {
    let dir = TempDir::new();
    let mut child = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .expect("spawn foreign owner child");
    let child_pid = child.id();
    let child_start = proc_start(child_pid);
    let fixture = Arc::new(FixtureExecutor::default());
    let (state, address, token, server) = start_full_with_server(
        &dir.0,
        vec![profile("sandbox-basic")],
        fixture,
        grants(),
        MountPolicy {
            allowed_roots: vec![mount_root(&dir.0)],
        },
    )
    .await;
    let id = create_stopped(address, &token, "req-live-foreign").await;
    server.abort();
    let _ = server.await;
    drop(state);
    rewrite_ownership_owner(&dir.0, child_pid, child_start);

    let executor = Arc::new(FixtureExecutor::default());
    let (state, address, token, server) = start_full_with_server(
        &dir.0,
        vec![profile("sandbox-basic")],
        executor.clone(),
        grants(),
        MountPolicy {
            allowed_roots: vec![mount_root(&dir.0)],
        },
    )
    .await;
    let snapshot = state.r8a_snapshot();
    let sandbox = &snapshot.sandboxes[&id];
    assert_eq!(sandbox.owner_pid, child_pid);
    assert_eq!(sandbox.owner_start, child_start);

    let reconcile = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/reconcile"),
            &token,
            r#"{"environment_id":"env-host"}"#,
        ),
    )
    .await;
    assert!(reconcile.starts_with("HTTP/1.1 409"), "{reconcile}");
    let remove = request(
        address,
        &send(
            "DELETE",
            &format!("/v1/sandboxes/{id}"),
            &token,
            r#"{"environment_id":"env-host"}"#,
        ),
    )
    .await;
    assert!(remove.starts_with("HTTP/1.1 409"), "{remove}");
    let approve = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            r#"{"environment_id":"env-host","plan_digest":"deadbeef","action":"remove"}"#,
        ),
    )
    .await;
    assert!(approve.starts_with("HTTP/1.1 409"), "{approve}");
    let stop = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/stop"),
            &token,
            r#"{"environment_id":"env-host"}"#,
        ),
    )
    .await;
    assert!(stop.starts_with("HTTP/1.1 409"), "{stop}");

    assert!(
        executor.plans.lock().expect("plans").is_empty(),
        "live foreign owner must be rejected before any inspect/stop/remove"
    );
    let snapshot = state.r8a_snapshot();
    assert_eq!(snapshot.sandboxes[&id].state, SandboxState::Stopped);
    assert_eq!(snapshot.sandboxes[&id].owner_pid, child_pid);
    server.abort();
    let _ = server.await;
    let _ = child.kill();
    let _ = child.wait();
}
