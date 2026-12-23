//! R8a headless integration: local runtime providers, external observe/attach,
//! ExecutionProfile validation, owned sandbox lifecycle and approval gating.
//!
//! Реальные docker/podman не вызываются: executor фиксирует точные планы.

use async_trait::async_trait;
use harnessport_core::api::{CoreState, InventorySnapshot, build_router};
use harnessport_core::r8a::{
    ExecutionProfile, MountPolicy, R8aConfig, RuntimeCertification, RuntimeGrant, SandboxState,
};
use harnessport_protocol::errors::{ErrorCode, PortError};
use harnessport_protocol::identity::{
    EngineInstallationRef, EnvironmentDescriptor, EnvironmentId, EnvironmentKind, EnvironmentState,
    HostOs, SessionRef,
};
use harnessport_protocol::task::{TASK_ACCEPTED, TaskRecord, TaskRef};
use harnessport_runtimes::{
    ActionOutcome, ActionPlan, ContainerCandidate, ContainerExecutor, ContainerState, Control,
    Origin, PlanAction, RuntimeInventory, RuntimeKind,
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
        "sandbox.create",
        "sandbox.approve",
        "sandbox.stop",
        "sandbox.remove",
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

async fn start(
    dir: &std::path::Path,
    profile_list: Vec<ExecutionProfile>,
    executor: Arc<dyn ContainerExecutor>,
    grants: Vec<RuntimeGrant>,
) -> (CoreState, SocketAddr, String) {
    start_full(
        dir,
        profile_list,
        executor,
        grants,
        MountPolicy {
            allowed_roots: vec![PathBuf::from("/mnt/f/_Project")],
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
    let state = CoreState::new(dir).expect("state");
    state.set_inventory(inventory());
    state.set_r8a_config(R8aConfig {
        executor,
        mount_policy,
        profiles: profile_list,
        grants,
        certification: None,
    });
    let token = std::fs::read_to_string(dir.join("api-token"))
        .expect("token")
        .trim()
        .to_string();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("addr");
    let router = build_router(state.clone());
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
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
        certification: None,
    });
    let attached = request(
        address,
        &send("POST", "/v1/containers/abc123/attach", &token, attach_body),
    )
    .await;
    assert!(attached.starts_with("HTTP/1.1 200"), "{attached}");
    assert!(attached.contains("lifecycle_untouched"), "{attached}");
    assert_eq!(state.r8a_snapshot().attachments.len(), 1);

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
    let (state, address, token) =
        start(&dir.0, vec![profile("sandbox-basic")], executor, grants()).await;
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
    let _ = state;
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
        certification: None,
        grants: grants()
            .into_iter()
            .filter(|grant| grant.permission != "sandbox.approve")
            .collect(),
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
    assert_eq!(plans.len(), 4, "create + start + stop + remove");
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
        certification: None,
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
        certification: None,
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r8a_certification_gate_allows_only_matching_runtime_and_endpoint() {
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
    let endpoint = harnessport_runtimes::local_endpoint(RuntimeKind::Docker).expect("endpoint");

    // Сертификация другого runtime/endpoint — отказ до claim и без вызовов.
    state.set_r8a_config(R8aConfig {
        executor: executor.clone(),
        mount_policy: MountPolicy {
            allowed_roots: vec![PathBuf::from("/mnt/f/_Project")],
        },
        profiles: vec![profile("sandbox-basic")],
        grants: grants(),
        certification: Some(RuntimeCertification {
            runtime: RuntimeKind::Podman,
            endpoint: "unix:///run/user/1000/podman/podman.sock".to_string(),
            daemon_id: "daemon-1".to_string(),
        }),
    });
    let (id, digest) = create_planned(address, &token, "req-cert-mismatch").await;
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

    // Точная сертификация docker+endpoint — пропускает к executor один раз.
    state.set_r8a_config(R8aConfig {
        executor: executor.clone(),
        mount_policy: MountPolicy {
            allowed_roots: vec![PathBuf::from("/mnt/f/_Project")],
        },
        profiles: vec![profile("sandbox-basic")],
        grants: grants(),
        certification: Some(RuntimeCertification {
            runtime: RuntimeKind::Docker,
            endpoint,
            daemon_id: "daemon-1".to_string(),
        }),
    });
    let (id, digest) = create_planned(address, &token, "req-cert-ok").await;
    let approve = format!(r#"{{"environment_id":"env-host","plan_digest":"{digest}"}}"#);
    let allowed = request(
        address,
        &send(
            "POST",
            &format!("/v1/sandboxes/{id}/approve"),
            &token,
            &approve,
        ),
    )
    .await;
    assert!(allowed.starts_with("HTTP/1.1 200"), "{allowed}");
    assert_eq!(executor.calls.load(Ordering::SeqCst), 2, "create+start");
    assert_eq!(
        state.r8a_snapshot().sandboxes[&id].state,
        SandboxState::Running
    );
}
