//! R8a: локальные container runtime (Docker/Podman) — external observe/attach
//! и owned sandbox с ExecutionProfile.
//!
//! Инварианты:
//! - инвентарь и проброс метаданных — read-only, без exec/start/stop;
//! - любое мутирующее действие строится как точный argv-план и исполняется
//!   только через `ContainerExecutor`: реальный исполнитель возвращает
//!   `APPROVAL_REQUIRED` и ничего не запускает без отдельного согласования;
//! - external контейнер всегда observe-only: stop/remove для него невозможны;
//! - owned sandbox оперируется только при совпадении ownership-записи.

use crate::api::CoreState;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use harnessport_protocol::errors::{ErrorCode, PortError};
use harnessport_protocol::identity::{
    EnvironmentDescriptor, EnvironmentId, EnvironmentKind, EnvironmentState, HostOs,
};
use harnessport_runtimes::{
    ActionOutcome, ActionPlan, ApprovalGatedExecutor, ContainerExecutor, InspectedContainer,
    PlanAction, RuntimeKind, container_inspect_plan, container_probe_plan, local_endpoint,
    runtime_availability, sandbox_create_argv, sandbox_remove_plan, sandbox_start_plan,
    sandbox_stop_plan,
};
pub use harnessport_runtimes::{ExecutionProfile, MountPolicy, ProfileMount};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const OWNED_FILE: &str = "r8a-owned.json";

/// Разрешение оператора на конкретное runtime-действие.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeGrant {
    /// `container.probe`, `container.attach`, `sandbox.create`,
    /// `sandbox.stop`, `sandbox.remove`.
    pub permission: String,
    /// Среда.
    pub environment_id: EnvironmentId,
    /// Контейнер (для external).
    pub container_id: Option<String>,
    /// Task-scope (для owned sandbox).
    pub task_id: Option<String>,
}

impl RuntimeGrant {
    fn allows(
        &self,
        permission: &str,
        environment: &EnvironmentId,
        container: Option<&str>,
        task: Option<&str>,
    ) -> bool {
        self.permission == permission
            && &self.environment_id == environment
            && self
                .container_id
                .as_deref()
                .map(|value| Some(value) == container)
                .unwrap_or(true)
            && self
                .task_id
                .as_deref()
                .map(|value| Some(value) == task)
                .unwrap_or(true)
    }
}

/// Режим исполнения, закреплённый в durable ownership и plan digest.
/// Legacy-записи без поля читаются как `PlanOnly` и не допускаются к
/// реальному исполнению без нового плана/approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMode {
    /// Только план/fixture; реальный executor не допускается.
    #[default]
    PlanOnly,
    /// Ограниченный operator test mode для disposable runtime-тестов
    /// (НЕ production certification).
    RuntimeTest,
}

impl ExecutionMode {
    /// Стабильная строка для plan digest/ownership.
    pub fn as_str(self) -> &'static str {
        match self {
            ExecutionMode::PlanOnly => "plan_only",
            ExecutionMode::RuntimeTest => "runtime_test",
        }
    }
}

/// Ограниченный operator test mode для будущих disposable runtime-тестов.
/// Наличие daemon id и acknowledgement НЕ является сертификацией production
/// runtime; production остаётся default-deny до фактической сертификации.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeTestMode {
    /// Единственный environment, в котором разрешён этот test mode.
    pub environment_id: EnvironmentId,
    /// Тестируемый runtime.
    pub runtime: RuntimeKind,
    /// Закреплённый effective local endpoint.
    pub endpoint: String,
    /// Ожидаемый daemon id (проверяется перед каждой мутацией).
    pub daemon_id: String,
}

/// Конфигурация R8a (operator-provided; из клиента не меняется).
#[derive(Clone)]
pub struct R8aConfig {
    /// Исполнитель планов.
    pub executor: Arc<dyn ContainerExecutor>,
    /// Политика mounts.
    pub mount_policy: MountPolicy,
    /// Разрешённые ExecutionProfile.
    pub profiles: Vec<ExecutionProfile>,
    /// Явные grants.
    pub grants: Vec<RuntimeGrant>,
    /// Ограниченный disposable test mode; `None` — production default-deny.
    pub runtime_test_mode: Option<RuntimeTestMode>,
    /// Host runtime sockets (стандартные + effective env), недоступные для
    /// bind mount в sandbox.
    pub runtime_sockets: Vec<PathBuf>,
    /// Bounded timeout на один вызов executor (create/start/stop/remove).
    pub execution_timeout: Duration,
    /// Bounded timeout на pre-stop/remove inspect.
    pub inspect_timeout: Duration,
}

impl std::fmt::Debug for R8aConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("R8aConfig")
            .field("mount_policy", &self.mount_policy)
            .field("profiles", &self.profiles.len())
            .field("grants", &self.grants.len())
            .field("runtime_test_mode", &self.runtime_test_mode.is_some())
            .field("runtime_sockets", &self.runtime_sockets.len())
            .finish()
    }
}

impl Default for R8aConfig {
    fn default() -> Self {
        Self {
            executor: Arc::new(ApprovalGatedExecutor),
            mount_policy: MountPolicy::default(),
            profiles: Vec::new(),
            grants: Vec::new(),
            runtime_test_mode: None,
            runtime_sockets: harnessport_runtimes::default_runtime_socket_paths(),
            execution_timeout: Duration::from_secs(120),
            inspect_timeout: Duration::from_secs(15),
        }
    }
}

impl R8aConfig {
    fn profile(&self, id: &str) -> Result<ExecutionProfile, PortError> {
        self.profiles
            .iter()
            .find(|profile| profile.id == id)
            .cloned()
            .ok_or_else(|| {
                PortError::new(
                    ErrorCode::Unsupported,
                    "ExecutionProfile не сконфигурирован",
                )
            })
    }

    fn granted(
        &self,
        permission: &str,
        environment: &EnvironmentId,
        container: Option<&str>,
        task: Option<&str>,
    ) -> bool {
        self.grants
            .iter()
            .any(|grant| grant.allows(permission, environment, container, task))
    }
}

/// Состояние внешнего контейнера в observe-only режиме.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExternalAttachment {
    /// Runtime.
    pub runtime: String,
    /// Контейнер.
    pub container_id: String,
    /// Endpoint.
    pub endpoint: String,
    /// Среда.
    pub environment_id: String,
    /// Task, к которой привязано наблюдение (опционально).
    pub task_id: Option<String>,
}

/// Жизненный цикл owned sandbox.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SandboxState {
    /// План построен, исполнение не подтверждено.
    Planned,
    /// Создан.
    Created,
    /// Запущен.
    Running,
    /// Остановлен.
    Stopped,
    /// Удалён.
    Removed,
    /// Исполнение approve уже начато (атомарный claim).
    Executing,
    /// Прерван перезапуском Core.
    Interrupted,
}

/// Durable запись о владении owned sandbox.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OwnedSandbox {
    /// Идентификатор (детерминированный от request_key).
    pub id: String,
    /// Runtime.
    pub runtime: String,
    /// Container ID, если runtime исполнил план.
    pub container_id: Option<String>,
    /// Ключ идемпотентности.
    pub request_key: String,
    /// Профиль.
    pub profile_id: String,
    /// Неизменяемая среда, в которой создан sandbox.
    #[serde(default)]
    pub environment_id: String,
    /// Pinned локальный endpoint runtime.
    #[serde(default)]
    pub endpoint: String,
    /// Отпечаток версии профиля и scope (immutable).
    #[serde(default)]
    pub profile_fingerprint: String,
    /// Task-scope.
    pub task_id: Option<String>,
    /// Режим исполнения, закреплённый в ownership/digest (legacy = PlanOnly).
    #[serde(default)]
    pub execution_mode: ExecutionMode,
    /// Daemon id, закреплённый в ownership/digest (только RuntimeTest).
    #[serde(default)]
    pub daemon_id: Option<String>,
    /// Владелец Core.
    pub owner_pid: u32,
    /// Владелец Core (время старта).
    pub owner_start: u64,
    /// Состояние.
    pub state: SandboxState,
    /// Сохранённый точный план создания (для approve-пути).
    #[serde(default)]
    pub plan: Option<ActionPlan>,
    /// Digest сохранённого плана.
    #[serde(default)]
    pub plan_digest: Option<String>,
    /// Создан (unix ms).
    pub created_at_ms: u64,
    /// Отдельное container-окружение (стабильная ссылка, не host environment).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container_environment: Option<EnvironmentDescriptor>,
}

/// Состояние R8a.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct R8aState {
    /// External observe-сессии (ключ: runtime + container).
    pub attachments: HashMap<String, ExternalAttachment>,
    /// Owned sandbox (ключ: id).
    pub sandboxes: HashMap<String, OwnedSandbox>,
    /// Ключи идемпотентности → sandbox id.
    pub request_keys: HashMap<String, String>,
    /// Сколько записей помечено прерванными при старте.
    pub recovered: usize,
}

impl R8aState {
    /// Загружает и восстанавливает interrupted-состояния.
    pub fn load(directory: &FsPath) -> Result<Self, PortError> {
        let path = directory.join(OWNED_FILE);
        let mut state = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| {
                PortError::new(ErrorCode::EngineError, format!("r8a-owned.json: {error}"))
            })?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(error) => {
                return Err(PortError::new(
                    ErrorCode::EngineError,
                    format!("r8a-owned.json: {error}"),
                ));
            }
        };
        for sandbox in state.sandboxes.values_mut() {
            if matches!(
                sandbox.state,
                SandboxState::Running | SandboxState::Created | SandboxState::Executing
            ) {
                sandbox.state = SandboxState::Interrupted;
                state.recovered += 1;
            }
            if let Some(environment) = sandbox.container_environment.as_mut() {
                environment.state = EnvironmentState::Unknown;
            }
        }
        state.save(directory)?;
        Ok(state)
    }

    /// Атомарная запись ownership-файла.
    pub fn save(&self, directory: &FsPath) -> Result<(), PortError> {
        let path = directory.join(OWNED_FILE);
        let temporary = directory.join(format!("{OWNED_FILE}.tmp"));
        let bytes = serde_json::to_vec_pretty(self).map_err(|error| {
            PortError::new(ErrorCode::EngineError, format!("r8a-owned.json: {error}"))
        })?;
        std::fs::write(&temporary, bytes)
            .and_then(|()| std::fs::rename(&temporary, &path))
            .map_err(|error| {
                PortError::new(ErrorCode::EngineError, format!("r8a-owned.json: {error}"))
            })
    }
}

fn action_plan(sandbox: &OwnedSandbox, action: &str) -> Result<ActionPlan, PortError> {
    let runtime = parse_runtime(&sandbox.runtime)?;
    match action {
        "create" => sandbox
            .plan
            .clone()
            .ok_or_else(|| PortError::new(ErrorCode::Conflict, "у sandbox нет сохранённого плана")),
        "stop" => {
            let container_id = sandbox
                .container_id
                .as_deref()
                .ok_or_else(|| PortError::new(ErrorCode::Conflict, "sandbox без container_id"))?;
            Ok(sandbox_stop_plan(runtime, container_id))
        }
        "remove" => {
            let container_id = sandbox
                .container_id
                .as_deref()
                .ok_or_else(|| PortError::new(ErrorCode::Conflict, "sandbox без container_id"))?;
            Ok(sandbox_remove_plan(runtime, container_id))
        }
        other => Err(PortError::invalid_input(format!(
            "action должен быть create|stop|remove, получено {other}"
        ))),
    }
}

fn field(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

struct PlanIdentity<'a> {
    environment: &'a str,
    endpoint: &'a str,
    daemon_id: Option<&'a str>,
    execution_mode: ExecutionMode,
    task: Option<&'a str>,
    request_key: &'a str,
    profile_fingerprint: &'a str,
}

impl<'a> PlanIdentity<'a> {
    fn from_sandbox(sandbox: &'a OwnedSandbox) -> Self {
        Self {
            environment: &sandbox.environment_id,
            endpoint: &sandbox.endpoint,
            daemon_id: sandbox.daemon_id.as_deref(),
            execution_mode: sandbox.execution_mode,
            task: sandbox.task_id.as_deref(),
            request_key: &sandbox.request_key,
            profile_fingerprint: &sandbox.profile_fingerprint,
        }
    }
}

fn plan_digest(identity: PlanIdentity<'_>, plan: &ActionPlan) -> String {
    let PlanIdentity {
        environment,
        endpoint,
        daemon_id,
        execution_mode,
        task,
        request_key,
        profile_fingerprint: profile,
    } = identity;
    let mut hasher = Sha256::new();
    for value in [
        format!("{:?}", plan.kind).as_str(),
        format!("{:?}", plan.action).as_str(),
        environment,
        endpoint,
        daemon_id.unwrap_or(""),
        execution_mode.as_str(),
        task.unwrap_or(""),
        request_key,
        profile,
        plan.container_id.as_deref().unwrap_or(""),
    ] {
        field(&mut hasher, value.as_bytes());
    }
    field(&mut hasher, &(plan.argv.len() as u64).to_le_bytes());
    for argument in &plan.argv {
        field(&mut hasher, argument.as_bytes());
    }
    format!("{:x}", hasher.finalize())
}

fn profile_fingerprint(profile: &ExecutionProfile, runtime: RuntimeKind) -> String {
    let mut hasher = Sha256::new();
    field(
        &mut hasher,
        &serde_json::to_vec(profile).unwrap_or_default(),
    );
    field(&mut hasher, format!("{runtime:?}").as_bytes());
    format!("{:x}", hasher.finalize())
}

/// Opaque inventory endpoints are synthetic local-only identifiers produced by
/// `CliRuntimeProvider` (`local:<runtime>:<daemon_id>`); they never carry a
/// caller-controlled endpoint. They may be used for local read-only inventory
/// routes, but a concrete runtime argv must use the effective local endpoint.
fn is_local_inventory_endpoint(endpoint: &str, runtime: RuntimeKind) -> bool {
    let runtime_name = match runtime {
        RuntimeKind::Docker => "docker",
        RuntimeKind::Podman => "podman",
    };
    let prefix = format!("local:{runtime_name}:");
    let Some(daemon_id) = endpoint.strip_prefix(&prefix) else {
        return false;
    };
    !daemon_id.is_empty()
        && daemon_id.len() <= 128
        && daemon_id
            .chars()
            .all(|symbol| symbol.is_ascii_alphanumeric() || "-_.:".contains(symbol))
}

fn resolve_local_candidate_endpoint(endpoint: &str, runtime: RuntimeKind) -> Option<String> {
    if harnessport_runtimes::is_local_endpoint(endpoint) {
        return Some(endpoint.to_string());
    }
    if is_local_inventory_endpoint(endpoint, runtime) {
        return harnessport_runtimes::local_endpoint(runtime).ok();
    }
    None
}

fn binder(plan: ActionPlan, endpoint: &str) -> Result<ActionPlan, PortError> {
    let endpoint = match plan.kind {
        RuntimeKind::Docker => harnessport_runtimes::validate_docker_endpoint(endpoint)?,
        RuntimeKind::Podman => harnessport_runtimes::validate_podman_socket(endpoint)?,
    };
    let mut argv = plan.argv.clone();
    let flag = if plan.kind == RuntimeKind::Docker {
        "-H"
    } else {
        "--url"
    };
    argv.insert(1, endpoint);
    argv.insert(1, flag.to_string());
    Ok(ActionPlan { argv, ..plan })
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis() as u64)
        .unwrap_or(0)
}

fn owner_start() -> u64 {
    crate::r7::pid_start(std::process::id() as i64)
        .map(|value| value as u64)
        .unwrap_or(0)
}

fn owner_alive(sandbox: &OwnedSandbox) -> bool {
    let pid = i64::from(sandbox.owner_pid);
    crate::r7::pid_alive(pid)
        && crate::r7::pid_start(pid).map(|value| value as u64) == Some(sandbox.owner_start)
}

/// Осиротевшая durable запись бывшего Core: владелец мёртв (PID не существует
/// либо переиспользован с другим временем старта). Для неё cleanup/conversion
/// допустим только после bounded owned-inspect; живой чужой владелец никогда
/// не перехватывается.
fn orphaned_record(sandbox: &OwnedSandbox) -> bool {
    !owned_by_current(sandbox) && !owner_alive(sandbox)
}

/// Claim/cleanup разрешён: либо текущий владелец, либо мёртвая запись в
/// Planned/Stopped/Interrupted. Planned без container_id — cleanup-only без
/// runtime-вызова; Stopped/Interrupted с container_id проходят точный
/// owned-inspect перед мутацией.
fn reclaimable_after_restart(sandbox: &OwnedSandbox) -> bool {
    orphaned_record(sandbox)
        && matches!(
            sandbox.state,
            SandboxState::Planned | SandboxState::Stopped | SandboxState::Interrupted
        )
}

fn key(runtime: RuntimeKind, container_id: &str) -> String {
    format!("{runtime:?}:{container_id}")
}

fn status_for(code: ErrorCode) -> StatusCode {
    match code {
        ErrorCode::NotAuthenticated => StatusCode::UNAUTHORIZED,
        ErrorCode::PermissionRequired | ErrorCode::ApprovalRequired => StatusCode::FORBIDDEN,
        ErrorCode::InvalidInput => StatusCode::BAD_REQUEST,
        ErrorCode::NotFound | ErrorCode::SessionNotFound => StatusCode::NOT_FOUND,
        ErrorCode::Unsupported | ErrorCode::NotVerified => StatusCode::NOT_IMPLEMENTED,
        ErrorCode::Timeout => StatusCode::GATEWAY_TIMEOUT,
        ErrorCode::Busy | ErrorCode::Conflict => StatusCode::CONFLICT,
        _ => StatusCode::BAD_GATEWAY,
    }
}

fn fail(error: PortError) -> Response {
    (status_for(error.code), Json(error)).into_response()
}

#[allow(clippy::result_large_err)]
fn auth(state: &CoreState, headers: &HeaderMap) -> Result<(), Response> {
    if state.auth_accepts(headers) {
        Ok(())
    } else {
        Err((
            StatusCode::UNAUTHORIZED,
            Json(PortError::new(
                ErrorCode::NotAuthenticated,
                "нужен bearer-токен",
            )),
        )
            .into_response())
    }
}

/// Роуты R8a.
pub fn routes() -> Router<CoreState> {
    Router::new()
        .route("/v1/runtime-providers", get(providers))
        .route("/v1/runtimes/{kind}/containers", get(containers))
        .route(
            "/v1/runtimes/{kind}/containers/{container_id}",
            get(container_detail),
        )
        .route("/v1/containers/{container_id}/probe-plan", post(probe_plan))
        .route(
            "/v1/containers/{container_id}/attach",
            post(attach).delete(detach),
        )
        .route("/v1/execution-profiles", get(profiles))
        .route("/v1/sandboxes", get(list_sandboxes).post(create_sandbox))
        .route(
            "/v1/sandboxes/{id}",
            get(get_sandbox).delete(remove_sandbox),
        )
        .route("/v1/sandboxes/{id}/stop", post(stop_sandbox))
        .route("/v1/sandboxes/{id}/inspect", get(inspect_sandbox))
        .route("/v1/sandboxes/{id}/approve", post(approve_sandbox))
        .route("/v1/sandboxes/{id}/reconcile", post(reconcile_sandbox))
}

async fn providers(State(state): State<CoreState>, headers: HeaderMap) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let items: Vec<_> = [RuntimeKind::Docker, RuntimeKind::Podman]
        .into_iter()
        .map(|kind| {
            let availability = runtime_availability(kind);
            json!({
                "kind": kind,
                "executable": availability.executable,
                "available": availability.available,
                "detail": availability.detail,
                "external_control": availability.external_control,
                "owned_sandbox": availability.owned_sandbox,
                "native": "NOT_VERIFIED",
            })
        })
        .collect();
    Json(json!({ "items": items, "version": harnessport_runtimes::R8A_API_VERSION }))
        .into_response()
}

fn parse_kind(kind: &str) -> Result<RuntimeKind, PortError> {
    match kind {
        "docker" => Ok(RuntimeKind::Docker),
        "podman" => Ok(RuntimeKind::Podman),
        _ => Err(PortError::invalid_input(
            "runtime должен быть docker|podman",
        )),
    }
}

async fn containers(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Path(kind): Path<String>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let runtime = match parse_kind(&kind) {
        Ok(runtime) => runtime,
        Err(error) => return fail(error),
    };
    let inventory = state.inventory_snapshot();
    let items: Vec<_> = inventory
        .runtimes
        .containers
        .into_iter()
        .filter(|container| container.runtime_kind == runtime)
        .collect();
    Json(json!({
        "items": items,
        "runtime": runtime,
        "origin": "external",
        "control": "observe",
        "native": "NOT_VERIFIED"
    }))
    .into_response()
}

async fn container_detail(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Path((kind, container_id)): Path<(String, String)>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let runtime = match parse_kind(&kind) {
        Ok(runtime) => runtime,
        Err(error) => return fail(error),
    };
    let inventory = state.inventory_snapshot();
    let candidate = inventory
        .runtimes
        .containers
        .into_iter()
        .find(|container| container.runtime_kind == runtime && container.id == container_id);
    let Some(candidate) = candidate else {
        return fail(PortError::new(
            ErrorCode::NotFound,
            "контейнер не найден по точному id в read-only инвентаре",
        ));
    };
    if resolve_local_candidate_endpoint(&candidate.endpoint, runtime).is_none() {
        return fail(PortError::unsupported(
            "endpoint не локальный: inspect запрещён",
        ));
    }
    Json(json!({
        "item": candidate,
        "runtime": runtime,
        "origin": "external",
        "control": "observe",
        "native": "NOT_VERIFIED"
    }))
    .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProbeRequest {
    environment_id: String,
    engine: String,
}

async fn probe_plan(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Path(container_id): Path<String>,
    Json(body): Json<ProbeRequest>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let Ok(environment) = EnvironmentId::new(&body.environment_id) else {
        return fail(PortError::invalid_input("environment_id невалиден"));
    };
    let config = state.r8a_config.lock().expect("r8a config").clone();
    // Только точный ID из read-only инвентаря: имя не является идентичностью.
    let container = state
        .inventory_snapshot()
        .runtimes
        .containers
        .into_iter()
        .find(|candidate| candidate.id == container_id);
    let Some(container) = container else {
        return fail(PortError::new(
            ErrorCode::NotFound,
            "контейнер не найден по точному id в read-only инвентаре",
        ));
    };
    let Some(local_endpoint) =
        resolve_local_candidate_endpoint(&container.endpoint, container.runtime_kind)
    else {
        return fail(PortError::unsupported(
            "endpoint не локальный: probe запрещён",
        ));
    };
    if container.state != harnessport_runtimes::ContainerState::Running {
        return fail(PortError::new(
            ErrorCode::Conflict,
            "probe допустим только для running-контейнера",
        ));
    }
    if !config.granted("container.probe", &environment, Some(&container.id), None) {
        return fail(PortError::permission_required(
            "нужен scoped grant container.probe на точный container id",
        ));
    }
    let plan = match container_probe_plan(container.runtime_kind, &container.id, &body.engine) {
        Ok(plan) => plan,
        Err(error) => return fail(error),
    };
    let plan = match binder(plan, &local_endpoint) {
        Ok(plan) => plan,
        Err(error) => return fail(error),
    };
    Json(json!({
        "plan": plan,
        "endpoint": container.endpoint,
        "approval_required": true,
        "native": "NOT_VERIFIED"
    }))
    .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AttachRequest {
    runtime: String,
    environment_id: String,
    #[serde(default)]
    task_id: Option<String>,
}

async fn attach(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Path(container_id): Path<String>,
    Json(body): Json<AttachRequest>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let runtime = match parse_kind(&body.runtime) {
        Ok(runtime) => runtime,
        Err(error) => return fail(error),
    };
    let Ok(environment) = EnvironmentId::new(&body.environment_id) else {
        return fail(PortError::invalid_input("environment_id невалиден"));
    };
    let container = state
        .inventory_snapshot()
        .runtimes
        .containers
        .into_iter()
        .find(|candidate| candidate.id == container_id);
    let Some(container) = container else {
        return fail(PortError::new(
            ErrorCode::NotFound,
            "контейнер не найден по точному id",
        ));
    };
    if container.runtime_kind != runtime {
        return fail(PortError::invalid_input(
            "runtime не совпадает с инвентарём",
        ));
    }
    if resolve_local_candidate_endpoint(&container.endpoint, runtime).is_none() {
        return fail(PortError::unsupported(
            "endpoint не локальный: attach запрещён",
        ));
    }
    let config = state.r8a_config.lock().expect("r8a config").clone();
    if !config.granted(
        "container.attach",
        &environment,
        Some(&container.id),
        body.task_id.as_deref(),
    ) {
        return fail(PortError::permission_required(
            "нужен scoped grant container.attach на точный container id",
        ));
    }
    let attachment = ExternalAttachment {
        runtime: format!("{runtime:?}").to_lowercase(),
        container_id: container.id.clone(),
        endpoint: container.endpoint.clone(),
        environment_id: body.environment_id.clone(),
        task_id: body.task_id.clone(),
    };
    {
        let mut r8a = state.r8a.lock().expect("r8a");
        r8a.attachments
            .insert(key(runtime, &container.id), attachment.clone());
        let directory = state.state_dir.as_ref().clone();
        if let Err(error) = r8a.save(&directory) {
            return fail(error);
        }
    }
    Json(json!({
        "attachment": attachment,
        "control": "observe",
        "lifecycle_untouched": true,
        "native": "NOT_VERIFIED"
    }))
    .into_response()
}

async fn detach(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Path(container_id): Path<String>,
    Json(body): Json<AttachRequest>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let runtime = match parse_kind(&body.runtime) {
        Ok(runtime) => runtime,
        Err(error) => return fail(error),
    };
    let config = state.r8a_config.lock().expect("r8a config").clone();
    let mut r8a = state.r8a.lock().expect("r8a");
    let Some(attachment) = r8a.attachments.get(&key(runtime, &container_id)) else {
        return fail(PortError::new(ErrorCode::NotFound, "attachment не найден"));
    };
    if attachment.environment_id != body.environment_id {
        return fail(PortError::permission_required(
            "detach разрешён только в исходном environment",
        ));
    }
    let Ok(environment) = EnvironmentId::new(&attachment.environment_id) else {
        return fail(PortError::invalid_input("environment_id невалиден"));
    };
    if !config.granted(
        "container.attach",
        &environment,
        Some(&attachment.container_id),
        attachment.task_id.as_deref(),
    ) {
        return fail(PortError::permission_required(
            "нужен scoped grant container.attach на точный container id",
        ));
    }
    let removed = r8a.attachments.remove(&key(runtime, &container_id));
    let directory = state.state_dir.as_ref().clone();
    if let Err(error) = r8a.save(&directory) {
        return fail(error);
    }
    match removed {
        Some(attachment) => {
            Json(json!({ "detached": attachment, "native": "NOT_VERIFIED" })).into_response()
        }
        None => fail(PortError::new(ErrorCode::NotFound, "attachment не найден")),
    }
}

async fn profiles(State(state): State<CoreState>, headers: HeaderMap) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let config = state.r8a_config.lock().expect("r8a config").clone();
    Json(json!({
        "items": config.profiles,
        "mount_roots": config.mount_policy.allowed_roots,
        "native": "NOT_VERIFIED"
    }))
    .into_response()
}

async fn list_sandboxes(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let Some(environment_id) = query.get("environment_id") else {
        return fail(PortError::invalid_input(
            "нужен environment_id для scoped чтения",
        ));
    };
    let r8a = state.r8a.lock().expect("r8a").clone();
    let items: Vec<_> = r8a
        .sandboxes
        .values()
        .filter(|sandbox| &sandbox.environment_id == environment_id)
        .cloned()
        .collect();
    Json(json!({ "items": items, "recovered": r8a.recovered, "native": "NOT_VERIFIED" }))
        .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateSandboxRequest {
    runtime: String,
    environment_id: String,
    profile_id: String,
    request_key: String,
    #[serde(default)]
    task_id: Option<String>,
}

async fn create_sandbox(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Json(body): Json<CreateSandboxRequest>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    if body.request_key.is_empty() || body.request_key.len() > 128 {
        return fail(PortError::invalid_input(
            "request_key пуст или слишком длинный",
        ));
    }
    let runtime = match parse_kind(&body.runtime) {
        Ok(runtime) => runtime,
        Err(error) => return fail(error),
    };
    let Ok(environment) = EnvironmentId::new(&body.environment_id) else {
        return fail(PortError::invalid_input("environment_id невалиден"));
    };
    let config = state.r8a_config.lock().expect("r8a config").clone();
    if !config.granted(
        "sandbox.create",
        &environment,
        None,
        body.task_id.as_deref(),
    ) {
        return fail(PortError::permission_required(
            "нужен scoped grant sandbox.create",
        ));
    }
    if let Some(task_id) = body.task_id.as_deref() {
        if task_id.is_empty()
            || task_id.len() > 128
            || task_id.chars().any(|symbol| symbol.is_control())
        {
            return fail(PortError::invalid_input("task_id невалиден"));
        }
        let registry = state.registry.lock().expect("registry");
        match registry.get_r7_task(task_id) {
            Ok(Some(record)) => {
                if record.task.session_ref.installation.environment_id != environment {
                    return fail(PortError::invalid_input(
                        "task_id не принадлежит environment sandbox",
                    ));
                }
                if task_state_is_terminal(&record.state) {
                    return fail(PortError::new(
                        ErrorCode::Conflict,
                        "task_id уже в терминальном состоянии; новый sandbox запрещён",
                    ));
                }
            }
            Ok(None) => {
                return fail(PortError::new(
                    ErrorCode::NotFound,
                    "task_id не найден в Task Registry",
                ));
            }
            Err(error) => {
                return fail(PortError::new(
                    ErrorCode::EngineError,
                    format!("Task Registry недоступен: {error}"),
                ));
            }
        }
    }
    let profile = match config.profile(&body.profile_id) {
        Ok(profile) => profile,
        Err(error) => return fail(error),
    };
    if let Err(error) =
        profile.validate_with_runtime_sockets(&config.mount_policy, &config.runtime_sockets)
    {
        return fail(error);
    }
    if profile.mounts.iter().any(|mount| !mount.read_only)
        && !config.granted(
            "sandbox.mount_write",
            &environment,
            None,
            body.task_id.as_deref(),
        )
    {
        return fail(PortError::permission_required(
            "writable mount требует отдельный grant sandbox.mount_write",
        ));
    }
    let endpoint = match local_endpoint(runtime) {
        Ok(endpoint) => endpoint,
        Err(error) => return fail(error),
    };
    let fingerprint = profile_fingerprint(&profile, runtime);
    let (execution_mode, daemon_id) = match &config.runtime_test_mode {
        Some(test_mode)
            if test_mode.environment_id == environment
                && test_mode.runtime == runtime
                && test_mode.endpoint == endpoint =>
        {
            (
                ExecutionMode::RuntimeTest,
                Some(test_mode.daemon_id.clone()),
            )
        }
        _ => (ExecutionMode::PlanOnly, None),
    };
    let id = format!("sbx-{}", fnv1a(&body.request_key));
    let mut plan = ActionPlan {
        kind: runtime,
        action: PlanAction::Create,
        argv: sandbox_create_argv(
            runtime,
            &profile,
            &format!("harnessport-{id}"),
            &body.request_key,
        ),
        requires_approval: true,
        container_id: None,
        summary: "create owned sandbox".to_string(),
    };
    plan = match binder(plan, &endpoint) {
        Ok(plan) => plan,
        Err(error) => return fail(error),
    };
    let digest = plan_digest(
        PlanIdentity {
            environment: environment.as_str(),
            endpoint: &endpoint,
            daemon_id: daemon_id.as_deref(),
            execution_mode,
            task: body.task_id.as_deref(),
            request_key: &body.request_key,
            profile_fingerprint: &fingerprint,
        },
        &plan,
    );
    let sandbox = OwnedSandbox {
        id: id.clone(),
        runtime: format!("{runtime:?}").to_lowercase(),
        container_id: None,
        request_key: body.request_key.clone(),
        profile_id: profile.id.clone(),
        environment_id: body.environment_id.clone(),
        endpoint: endpoint.clone(),
        profile_fingerprint: fingerprint.clone(),
        task_id: body.task_id.clone(),
        execution_mode,
        daemon_id: daemon_id.clone(),
        owner_pid: std::process::id(),
        owner_start: owner_start(),
        state: SandboxState::Planned,
        plan: Some(plan.clone()),
        plan_digest: Some(digest.clone()),
        created_at_ms: now_ms(),
        container_environment: None,
    };
    let mut sandbox = sandbox;
    if let Err(error) = sync_container_environment(&state, &mut sandbox, EnvironmentState::Unknown)
    {
        return fail(error);
    }
    // Test-only: оба запроса доходят до границы create до захвата lock.
    #[cfg(test)]
    {
        let barrier = state
            .r8a_create_barrier
            .lock()
            .expect("r8a barrier")
            .clone();
        if let Some(barrier) = barrier {
            barrier.wait().await;
        }
    }
    // Compare + insert + persist — одна атомарная секция под общим lock.
    let mut r8a = state.r8a.lock().expect("r8a");
    if let Some(existing_id) = r8a.request_keys.get(&body.request_key) {
        match r8a.sandboxes.get(existing_id) {
            Some(existing) => {
                if existing.environment_id == body.environment_id
                    && existing.endpoint == endpoint
                    && existing.profile_fingerprint == fingerprint
                    && existing.task_id == body.task_id
                    && existing.runtime == format!("{runtime:?}").to_lowercase()
                    && existing.execution_mode == execution_mode
                    && existing.daemon_id == daemon_id
                {
                    return Json(json!({
                        "sandbox": existing.clone(),
                        "plan": existing.plan.clone(),
                        "plan_digest": existing.plan_digest.clone(),
                        "approval_required": true,
                        "replayed": true,
                        "native": "NOT_VERIFIED"
                    }))
                    .into_response();
                }
                return fail(PortError::new(
                    ErrorCode::Conflict,
                    "request_key уже использован с другим scope/профилем",
                ));
            }
            None => {
                // Tombstone удалённого ресурса: не создаём новый под тем же ключом.
                return fail(PortError::new(
                    ErrorCode::Conflict,
                    "request_key принадлежит удалённому sandbox; нужен новый ключ",
                ));
            }
        }
    }
    r8a.request_keys
        .insert(body.request_key.clone(), id.clone());
    r8a.sandboxes.insert(id.clone(), sandbox.clone());
    let directory = state.state_dir.as_ref().clone();
    if let Err(error) = r8a.save(&directory) {
        return fail(error);
    }
    Json(json!({
        "sandbox": sandbox,
        "plan": plan,
        "plan_digest": digest,
        "approval_required": true,
        "native": "NOT_VERIFIED"
    }))
    .into_response()
}

async fn inspect_sandbox(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let Some(environment_id) = query.get("environment_id") else {
        return fail(PortError::invalid_input(
            "нужен environment_id для scoped inspect",
        ));
    };
    let config = state.r8a_config.lock().expect("r8a config").clone();
    let sandbox = {
        let r8a = state.r8a.lock().expect("r8a");
        r8a.sandboxes.get(&id).cloned()
    };
    let Some(sandbox) = sandbox else {
        return fail(PortError::new(ErrorCode::NotFound, "sandbox не найден"));
    };
    if &sandbox.environment_id != environment_id {
        return fail(PortError::permission_required(
            "environment не совпадает с сохранённым",
        ));
    }
    let Ok(environment) = EnvironmentId::new(&sandbox.environment_id) else {
        return fail(PortError::invalid_input(
            "сохранённый environment_id невалиден",
        ));
    };
    if !owned_by_current(&sandbox) {
        return fail(PortError::new(
            ErrorCode::Conflict,
            "sandbox принадлежит другому Core",
        ));
    }
    let Some(container_id) = sandbox.container_id.as_deref() else {
        return fail(PortError::new(
            ErrorCode::Conflict,
            "sandbox без container_id: inspect невозможен",
        ));
    };
    if !config.granted(
        "container.inspect",
        &environment,
        Some(container_id),
        sandbox.task_id.as_deref(),
    ) {
        return fail(PortError::permission_required(
            "нужен scoped grant container.inspect на точный owned container",
        ));
    }
    let runtime = match parse_runtime(&sandbox.runtime) {
        Ok(runtime) => runtime,
        Err(error) => return fail(error),
    };
    if let Err(error) = real_execution_gate(&config, &sandbox, runtime) {
        return fail(error);
    }
    let inspected = match inspect_owned_bounded(&config, &sandbox).await {
        Ok(inspected) => inspected,
        Err(error) => return fail(error),
    };
    Json(json!({
        "sandbox_id": id,
        "environment_id": sandbox.environment_id,
        "container_id": inspected.container_id,
        "state": inspected.state,
        "ownership_verified": true,
        "native": "NOT_VERIFIED"
    }))
    .into_response()
}

async fn get_sandbox(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let Some(environment_id) = query.get("environment_id") else {
        return fail(PortError::invalid_input(
            "нужен environment_id для scoped чтения sandbox",
        ));
    };
    let r8a = state.r8a.lock().expect("r8a");
    match r8a.sandboxes.get(&id) {
        Some(sandbox) if &sandbox.environment_id == environment_id => {
            Json(json!({ "sandbox": sandbox, "native": "NOT_VERIFIED" })).into_response()
        }
        Some(_) => fail(PortError::permission_required(
            "environment не совпадает с сохранённым",
        )),
        None => fail(PortError::new(ErrorCode::NotFound, "sandbox не найден")),
    }
}

async fn stop_sandbox(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<StopRequest>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let config = state.r8a_config.lock().expect("r8a config").clone();
    let sandbox = {
        let r8a = state.r8a.lock().expect("r8a");
        r8a.sandboxes.get(&id).cloned()
    };
    let Some(sandbox) = sandbox else {
        return fail(PortError::new(ErrorCode::NotFound, "sandbox не найден"));
    };
    if !owned_by_current(&sandbox) && !reclaimable_after_restart(&sandbox) {
        return fail(PortError::new(
            ErrorCode::Conflict,
            "sandbox принадлежит другому Core",
        ));
    }
    if sandbox.environment_id != body.environment_id {
        return fail(PortError::permission_required(
            "environment не совпадает с сохранённым",
        ));
    }
    let Ok(environment) = EnvironmentId::new(&sandbox.environment_id) else {
        return fail(PortError::invalid_input(
            "сохранённый environment_id невалиден",
        ));
    };
    if !config.granted(
        "sandbox.stop",
        &environment,
        None,
        sandbox.task_id.as_deref(),
    ) {
        return fail(PortError::permission_required(
            "нужен scoped grant sandbox.stop",
        ));
    }
    if !matches!(sandbox.state, SandboxState::Created | SandboxState::Running) {
        return fail(PortError::new(
            ErrorCode::Conflict,
            "stop допускается только для created/running",
        ));
    }
    match action_plan(&sandbox, "stop") {
        Ok(plan) => match binder(plan, &sandbox.endpoint) {
            Ok(plan) => Json(json!({
                        "plan": plan,
                        "plan_digest": plan_digest(
                PlanIdentity::from_sandbox(&sandbox),
                &plan,
            ),
                        "approval_required": true,
                        "sandbox_id": id,
                        "native": "NOT_VERIFIED"
                    }))
            .into_response(),
            Err(error) => fail(error),
        },
        Err(error) => fail(error),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StopRequest {
    environment_id: String,
}

async fn remove_sandbox(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<StopRequest>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let config = state.r8a_config.lock().expect("r8a config").clone();
    let sandbox = {
        let r8a = state.r8a.lock().expect("r8a");
        r8a.sandboxes.get(&id).cloned()
    };
    let Some(sandbox) = sandbox else {
        return fail(PortError::new(ErrorCode::NotFound, "sandbox не найден"));
    };
    if !owned_by_current(&sandbox) && !reclaimable_after_restart(&sandbox) {
        return fail(PortError::new(
            ErrorCode::Conflict,
            "sandbox принадлежит другому Core",
        ));
    }
    if sandbox.environment_id != body.environment_id {
        return fail(PortError::permission_required(
            "environment не совпадает с сохранённым",
        ));
    }
    let Ok(environment) = EnvironmentId::new(&sandbox.environment_id) else {
        return fail(PortError::invalid_input(
            "сохранённый environment_id невалиден",
        ));
    };
    if !config.granted(
        "sandbox.remove",
        &environment,
        None,
        sandbox.task_id.as_deref(),
    ) {
        return fail(PortError::permission_required(
            "нужен scoped grant sandbox.remove",
        ));
    }
    if sandbox.state == SandboxState::Executing {
        return fail(PortError::new(
            ErrorCode::Conflict,
            "sandbox исполняется: удаление запрещено",
        ));
    }
    if sandbox.container_id.is_none() {
        // Cleanup-only, но только для записи, которая точно не запускалась:
        // состояние перепроверяется под общим lock (клон мог устареть), а
        // Interrupted без ID — это неизвестный результат, его сохраняем.
        let mut r8a = state.r8a.lock().expect("r8a");
        let Some(current) = r8a.sandboxes.get(&id) else {
            return fail(PortError::new(ErrorCode::NotFound, "sandbox не найден"));
        };
        if current.container_id.is_some()
            || current.state == SandboxState::Executing
            || current.environment_id != sandbox.environment_id
            || (!owned_by_current(current) && !reclaimable_after_restart(current))
        {
            return fail(PortError::new(
                ErrorCode::Conflict,
                "состояние изменилось: удаление записи отклонено",
            ));
        }
        if !matches!(current.state, SandboxState::Planned | SandboxState::Stopped) {
            return fail(PortError::new(
                ErrorCode::Conflict,
                "Interrupted/неизвестный ресурс требует reconciliation, а не cleanup",
            ));
        }
        r8a.sandboxes.remove(&id);
        let directory = state.state_dir.as_ref().clone();
        if let Err(error) = r8a.save(&directory) {
            return fail(error);
        }
        return Json(json!({
            "sandbox_id": id,
            "removed": true,
            "container_untouched": true,
            "native": "NOT_VERIFIED"
        }))
        .into_response();
    }
    match action_plan(&sandbox, "remove") {
        Ok(plan) => match binder(plan, &sandbox.endpoint) {
            Ok(plan) => Json(json!({
                        "plan": plan,
                        "plan_digest": plan_digest(
                PlanIdentity::from_sandbox(&sandbox),
                &plan,
            ),
                        "approval_required": true,
                        "sandbox_id": id,
                        "native": "NOT_VERIFIED"
                    }))
            .into_response(),
            Err(error) => fail(error),
        },
        Err(error) => fail(error),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApproveRequest {
    environment_id: String,
    plan_digest: String,
    #[serde(default)]
    action: Option<String>,
}

/// Approve-путь: исполняет ровно сохранённый план создания этого sandbox и
/// применяет результат к ownership-записи. Привязан к Task через grant
/// `sandbox.approve` и к точному digest плана.
async fn approve_sandbox(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<ApproveRequest>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let sandbox = {
        let r8a = state.r8a.lock().expect("r8a");
        r8a.sandboxes.get(&id).cloned()
    };
    let Some(sandbox) = sandbox else {
        return fail(PortError::new(ErrorCode::NotFound, "sandbox не найден"));
    };
    if !owned_by_current(&sandbox) && !reclaimable_after_restart(&sandbox) {
        return fail(PortError::new(
            ErrorCode::Conflict,
            "sandbox принадлежит другому Core",
        ));
    }
    if sandbox.environment_id != body.environment_id {
        return fail(PortError::permission_required(
            "environment не совпадает с сохранённым в ownership",
        ));
    }
    let action = body.action.as_deref().unwrap_or("create");
    if !matches!(action, "create" | "stop" | "remove") {
        return fail(PortError::invalid_input(
            "action должен быть create|stop|remove",
        ));
    }
    if action == "create" {
        if let Some(task_id) = sandbox.task_id.as_deref() {
            let Ok(environment) = EnvironmentId::new(&sandbox.environment_id) else {
                return fail(PortError::invalid_input("environment_id невалиден"));
            };
            if let Err(error) = ensure_task_startable(&state, task_id, &environment) {
                return fail(error);
            }
        }
    }
    let config = state.r8a_config.lock().expect("r8a config").clone();
    if let Err(error) = policy_allows(&config, &sandbox, action) {
        return fail(error);
    }
    let runtime = match parse_runtime(&sandbox.runtime) {
        Ok(runtime) => runtime,
        Err(error) => return fail(error),
    };
    if let Err(error) = real_execution_gate(&config, &sandbox, runtime) {
        return fail(error);
    }
    // Атомарный claim: ровно один approve переводит запись в Executing.
    let previous_state = {
        let mut r8a = state.r8a.lock().expect("r8a");
        let Some(current) = r8a.sandboxes.get(&id).cloned() else {
            return fail(PortError::new(ErrorCode::NotFound, "sandbox не найден"));
        };
        let claimable = match action {
            "create" => current.state == SandboxState::Planned,
            "stop" => matches!(current.state, SandboxState::Created | SandboxState::Running),
            _ => matches!(
                current.state,
                SandboxState::Created | SandboxState::Running | SandboxState::Stopped
            ),
        };
        if !claimable {
            return fail(PortError::new(
                ErrorCode::Conflict,
                "approve уже выполнен или состояние изменилось",
            ));
        }
        let previous = current.state;
        let mut claimed = current;
        claimed.state = SandboxState::Executing;
        claimed.owner_pid = std::process::id();
        claimed.owner_start = owner_start();
        r8a.sandboxes.insert(id.clone(), claimed);
        let directory = state.state_dir.as_ref().clone();
        if let Err(error) = r8a.save(&directory) {
            return fail(error);
        }
        previous
    };
    let action_owned = action.to_string();
    // После durable claim исполнение отделено от HTTP-handler: обрыв клиента
    // не снимает будущее executor-а, ownership получает терминальное
    // состояние (verified / approval_required / interrupted), а не зависает
    // навсегда в executing. Handler только ждёт результат для ответа.
    let operation = tokio::spawn(async move {
        let action = action_owned.as_str();
        let mut sandbox = sandbox;
        sandbox.owner_pid = std::process::id();
        sandbox.owner_start = owner_start();
        let plan = match action_plan(&sandbox, action) {
            Ok(plan) => plan,
            Err(error) => {
                if let Err(error) = set_state(&state, &id, previous_state) {
                    return fail(error);
                }
                return fail(error);
            }
        };
        // create-план уже сохранён с pinned endpoint; повторно не оборачиваем.
        let plan = if action == "create" {
            plan
        } else {
            match binder(plan, &sandbox.endpoint) {
                Ok(plan) => plan,
                Err(error) => {
                    if let Err(error) = set_state(&state, &id, previous_state) {
                        return fail(error);
                    }
                    return fail(error);
                }
            }
        };
        let digest = plan_digest(PlanIdentity::from_sandbox(&sandbox), &plan);
        let plan_matches = match action {
            "create" => sandbox.plan_digest.as_deref() == Some(digest.as_str()),
            _ => true,
        };
        if !plan_matches || digest != body.plan_digest {
            if let Err(error) = set_state(&state, &id, previous_state) {
                return fail(error);
            }
            return fail(PortError::permission_required(
                "plan_digest не совпадает с точным сохранённым планом",
            ));
        }
        if action != "create" {
            if let Err(error) = inspect_owned_bounded(&config, &sandbox).await {
                if let Err(save_error) = set_state(&state, &id, previous_state) {
                    return fail(save_error);
                }
                return fail(error);
            }
        }
        let outcome = match execute_bounded(&config, &plan).await {
            Ok(outcome) => outcome,
            Err(error) if error.code == ErrorCode::ApprovalRequired => {
                if let Err(error) = set_state(&state, &id, previous_state) {
                    return fail(error);
                }
                return (
                    status_for(error.code),
                    Json(json!({
                        "plan": plan,
                        "plan_digest": digest,
                        "approval_required": true,
                        "error": error,
                        "native": "NOT_VERIFIED"
                    })),
                )
                    .into_response();
            }
            Err(error) if error.code == ErrorCode::NotVerified => {
                // Доказанный отказ сертифицированного/тестового исполнителя до
                // dispatch (валидация плана или identity): мутация не выполнялась,
                // ownership возвращается к предыдущему состоянию; нужен новый план.
                if let Err(save_error) = set_state(&state, &id, previous_state) {
                    return fail(save_error);
                }
                return fail(error);
            }
            Err(error) => {
                // Неоднозначный исход: не откатываем и не повторяем; запись
                // помечается interrupted до ручной сверки.
                if let Err(error) = set_state(&state, &id, SandboxState::Interrupted) {
                    return fail(error);
                }
                return fail(error);
            }
        };
        let expected = match action {
            "create" => PlanAction::Create,
            "stop" => PlanAction::Stop,
            _ => PlanAction::Remove,
        };
        if outcome.action != expected {
            if let Err(error) = set_state(&state, &id, SandboxState::Interrupted) {
                return fail(error);
            }
            return fail(PortError::new(
                ErrorCode::EngineError,
                "executor вернул чужое действие",
            ));
        }
        match action {
            "create" => {
                let Some(container_id) = outcome.container_id.clone() else {
                    if let Err(error) = set_state(&state, &id, SandboxState::Interrupted) {
                        return fail(error);
                    }
                    return fail(PortError::new(
                        ErrorCode::EngineError,
                        "create не вернул container id: результат неизвестен",
                    ));
                };
                let mut updated = sandbox.clone();
                updated.container_id = Some(container_id.clone());
                // Claim продолжается до завершения start: конкурентные stop/remove
                // не могут захватить запись, пока start в полёте.
                updated.state = SandboxState::Executing;
                {
                    let mut r8a = state.r8a.lock().expect("r8a");
                    r8a.sandboxes.insert(id.clone(), updated.clone());
                    let directory = state.state_dir.as_ref().clone();
                    if let Err(error) = r8a.save(&directory) {
                        return fail(error);
                    }
                }
                let config = state.r8a_config.lock().expect("r8a config").clone();
                if let Err(error) = real_execution_gate(&config, &updated, runtime) {
                    if let Err(save_error) = set_state(&state, &id, SandboxState::Created) {
                        return fail(save_error);
                    }
                    return fail(error);
                }
                if let Err(error) = policy_allows(&config, &updated, "create") {
                    if let Err(save_error) = set_state(&state, &id, SandboxState::Created) {
                        return fail(save_error);
                    }
                    return fail(error);
                }
                let runtime = match parse_runtime(&updated.runtime) {
                    Ok(runtime) => runtime,
                    Err(error) => return fail(error),
                };
                let start = match binder(
                    sandbox_start_plan(runtime, &container_id),
                    &updated.endpoint,
                ) {
                    Ok(plan) => plan,
                    Err(error) => return fail(error),
                };
                match execute_bounded(&config, &start).await {
                    Ok(start_outcome) if start_outcome.action == PlanAction::Start => {
                        // Успешный start обязан вернуть тот же container id; чужой
                        // или отсутствующий id — неопределённый исход.
                        if start_outcome.container_id.as_deref() != Some(container_id.as_str()) {
                            if let Err(error) = set_state(&state, &id, SandboxState::Interrupted) {
                                return fail(error);
                            }
                            return fail(PortError::new(
                                ErrorCode::EngineError,
                                "start вернул чужой или отсутствующий container id; запись interrupted",
                            ));
                        }
                        updated.state = SandboxState::Running;
                        if let Err(error) = sync_container_environment(
                            &state,
                            &mut updated,
                            EnvironmentState::Online,
                        ) {
                            return fail(error);
                        }
                        let mut r8a = state.r8a.lock().expect("r8a");
                        r8a.sandboxes.insert(id.clone(), updated.clone());
                        let directory = state.state_dir.as_ref().clone();
                        if let Err(error) = r8a.save(&directory) {
                            return fail(error);
                        }
                        Json(json!({
                            "sandbox": updated,
                            "plan_digest": digest,
                            "executed": true,
                            "native": "NOT_VERIFIED"
                        }))
                        .into_response()
                    }
                    Ok(_) => {
                        if let Err(error) = set_state(&state, &id, SandboxState::Interrupted) {
                            return fail(error);
                        }
                        fail(PortError::new(
                            ErrorCode::EngineError,
                            "executor вернул чужое действие на start",
                        ))
                    }
                    Err(error) if error.code == ErrorCode::ApprovalRequired => {
                        // Доказанный отказ до dispatch: контейнер создан, но не
                        // запущен; ownership сохраняется как created.
                        if let Err(save_error) = set_state(&state, &id, SandboxState::Created) {
                            return fail(save_error);
                        }
                        (
                            status_for(error.code),
                            Json(json!({
                                "plan": start,
                                "approval_required": true,
                                "error": error,
                                "native": "NOT_VERIFIED"
                            })),
                        )
                            .into_response()
                    }
                    Err(error) if error.code == ErrorCode::NotVerified => {
                        // Отказ до dispatch (start не запускался): контейнер остаётся
                        // созданным, ownership сохраняется как created; новый план/approval.
                        if let Err(save_error) = set_state(&state, &id, SandboxState::Created) {
                            return fail(save_error);
                        }
                        fail(error)
                    }
                    Err(error) => {
                        // Неопределённый исход start: сохраняем Interrupted и ID.
                        if let Err(save_error) = set_state(&state, &id, SandboxState::Interrupted) {
                            return fail(save_error);
                        }
                        fail(error)
                    }
                }
            }
            "stop" => {
                let mut updated = sandbox.clone();
                updated.state = SandboxState::Stopped;
                if let Err(error) =
                    sync_container_environment(&state, &mut updated, EnvironmentState::Online)
                {
                    return fail(error);
                }
                let mut r8a = state.r8a.lock().expect("r8a");
                r8a.sandboxes.insert(id.clone(), updated.clone());
                let directory = state.state_dir.as_ref().clone();
                if let Err(error) = r8a.save(&directory) {
                    return fail(error);
                }
                Json(json!({
                    "sandbox": updated,
                    "plan_digest": digest,
                    "executed": true,
                    "native": "NOT_VERIFIED"
                }))
                .into_response()
            }
            _ => {
                let mut updated = sandbox.clone();
                updated.state = SandboxState::Removed;
                if let Err(error) =
                    sync_container_environment(&state, &mut updated, EnvironmentState::Offline)
                {
                    return fail(error);
                }
                let mut r8a = state.r8a.lock().expect("r8a");
                r8a.sandboxes.remove(&id);
                // Tombstone по request_key сохраняется: тот же ключ не создаст ресурс.
                let directory = state.state_dir.as_ref().clone();
                if let Err(error) = r8a.save(&directory) {
                    return fail(error);
                }
                Json(json!({
                    "sandbox": updated,
                    "plan_digest": digest,
                    "executed": true,
                    "removed": true,
                    "native": "NOT_VERIFIED"
                }))
                .into_response()
            }
        }
    });
    match operation.await {
        Ok(response) => response,
        Err(_) => fail(PortError::new(
            ErrorCode::EngineError,
            "sandbox operation завершилась без результата",
        )),
    }
}

/// Production default-deny: реальное исполнение не разрешается сертификацией
/// конфига. Допускается только явный ограниченный test mode для disposable
/// runtime-тестов, и только если immutable identity (runtime/environment/
/// endpoint/daemon id/execution mode) совпадает с durable ownership и plan
/// digest. Legacy-записи без identity (PlanOnly/None) требуют нового плана и
/// approval. Наличие daemon id/ack — не доказательство сертификации.
fn real_execution_gate(
    config: &R8aConfig,
    sandbox: &OwnedSandbox,
    runtime: RuntimeKind,
) -> Result<(), PortError> {
    if !config.executor.requires_runtime() {
        return Ok(());
    }
    let Some(test_mode) = &config.runtime_test_mode else {
        return Err(PortError::new(
            ErrorCode::NotVerified,
            "production runtime certification не выполнена: реальное исполнение заблокировано (допустим только ограниченный runtime_test_mode)",
        ));
    };
    let Ok(environment) = EnvironmentId::new(&sandbox.environment_id) else {
        return Err(PortError::new(
            ErrorCode::NotVerified,
            "ownership environment_id невалиден",
        ));
    };
    if sandbox.execution_mode != ExecutionMode::RuntimeTest {
        return Err(PortError::new(
            ErrorCode::NotVerified,
            "ownership без runtime_test identity (legacy/plan_only): нужен новый план и approval",
        ));
    }
    let Some(daemon_id) = sandbox.daemon_id.as_deref() else {
        return Err(PortError::new(
            ErrorCode::NotVerified,
            "ownership без закреплённого daemon_id: нужен новый план и approval",
        ));
    };
    if test_mode.environment_id != environment
        || test_mode.runtime != runtime
        || test_mode.endpoint != sandbox.endpoint
        || test_mode.daemon_id != daemon_id
    {
        return Err(PortError::new(
            ErrorCode::NotVerified,
            "immutable runtime identity изменилась (environment/runtime/endpoint/daemon_id/mode): нужен новый план и approval",
        ));
    }
    // Для requires_runtime=true identity обязательна: None (например,
    // OperatorExecutor или иной executor без закреплённой identity) не
    // допускается до dispatch. Executor обязан предъявить ту же identity,
    // что ownership/test mode: подмена executor A → B не должна доходить до
    // dispatch и мутировать daemon B.
    let Some(executor_identity) = config.executor.runtime_execution_identity() else {
        return Err(PortError::new(
            ErrorCode::NotVerified,
            "executor без закреплённой runtime_execution_identity: нужен новый план и approval",
        ));
    };
    if executor_identity.runtime != runtime
        || executor_identity.endpoint != sandbox.endpoint
        || executor_identity.daemon_id != daemon_id
    {
        return Err(PortError::new(
            ErrorCode::NotVerified,
            "executor identity не совпадает с ownership/test mode: нужен новый план и approval",
        ));
    }
    Ok(())
}

fn policy_allows(
    config: &R8aConfig,
    sandbox: &OwnedSandbox,
    action: &str,
) -> Result<(), PortError> {
    let Ok(environment) = EnvironmentId::new(&sandbox.environment_id) else {
        return Err(PortError::invalid_input(
            "сохранённый environment_id невалиден",
        ));
    };
    if !config.granted(
        "sandbox.approve",
        &environment,
        None,
        sandbox.task_id.as_deref(),
    ) {
        return Err(PortError::permission_required(
            "нужен scoped grant sandbox.approve",
        ));
    }
    let action_permission = match action {
        "create" => "sandbox.create",
        "stop" => "sandbox.stop",
        _ => "sandbox.remove",
    };
    if !config.granted(
        action_permission,
        &environment,
        None,
        sandbox.task_id.as_deref(),
    ) {
        return Err(PortError::permission_required(format!(
            "нужен scoped grant {action_permission}"
        )));
    }
    let runtime = parse_runtime(&sandbox.runtime)?;
    // Cleanup (stop/remove) использует durable ownership и pinned endpoint;
    // удалённый/изменённый профиль не должен блокировать остановку/удаление.
    if action == "create" {
        let profile = config.profile(&sandbox.profile_id)?;
        profile.validate_with_runtime_sockets(&config.mount_policy, &config.runtime_sockets)?;
        if profile_fingerprint(&profile, runtime) != sandbox.profile_fingerprint {
            return Err(PortError::new(
                ErrorCode::Conflict,
                "профиль изменился после создания плана: нужен новый план",
            ));
        }
        if local_endpoint(runtime)? != sandbox.endpoint {
            return Err(PortError::new(
                ErrorCode::Conflict,
                "runtime endpoint изменился: нужен новый план",
            ));
        }
        if profile.mounts.iter().any(|mount| !mount.read_only)
            && !config.granted(
                "sandbox.mount_write",
                &environment,
                None,
                sandbox.task_id.as_deref(),
            )
        {
            return Err(PortError::permission_required(
                "writable mount требует отдельный grant sandbox.mount_write",
            ));
        }
    }
    Ok(())
}

fn set_state(state: &CoreState, id: &str, next: SandboxState) -> Result<(), PortError> {
    let mut environment = None;
    {
        let mut r8a = state.r8a.lock().expect("r8a");
        if let Some(sandbox) = r8a.sandboxes.get_mut(id) {
            sandbox.state = next;
            let descriptor =
                container_environment_descriptor(sandbox, environment_state_for_sandbox(next));
            sandbox.container_environment = Some(descriptor.clone());
            environment = Some(descriptor);
        }
        let directory = state.state_dir.as_ref().clone();
        r8a.save(&directory)?;
    }
    if let Some(descriptor) = environment {
        let registry = state.registry.lock().expect("registry");
        registry.upsert_environment(&descriptor).map_err(|error| {
            PortError::new(
                ErrorCode::EngineError,
                format!("container environment registry: {error}"),
            )
        })?;
    }
    Ok(())
}

fn task_state_is_terminal(value: &str) -> bool {
    matches!(
        value,
        harnessport_protocol::task::TASK_COMPLETED
            | harnessport_protocol::task::TASK_FAILED
            | harnessport_protocol::task::TASK_CANCELED
            | harnessport_protocol::task::TASK_UNKNOWN
            | harnessport_protocol::task::TASK_DISCONNECTED
    )
}

fn ensure_task_startable(
    state: &CoreState,
    task_id: &str,
    environment: &EnvironmentId,
) -> Result<(), PortError> {
    let registry = state.registry.lock().expect("registry");
    let record = registry
        .get_r7_task(task_id)
        .map_err(|error| {
            PortError::new(
                ErrorCode::EngineError,
                format!("Task Registry недоступен: {error}"),
            )
        })?
        .ok_or_else(|| PortError::new(ErrorCode::NotFound, "task_id не найден в Task Registry"))?;
    if &record.task.session_ref.installation.environment_id != environment {
        return Err(PortError::invalid_input(
            "task_id не принадлежит environment sandbox",
        ));
    }
    if task_state_is_terminal(&record.state) {
        return Err(PortError::new(
            ErrorCode::Conflict,
            "task_id уже в терминальном состоянии; новый sandbox запрещён",
        ));
    }
    Ok(())
}

fn container_environment_descriptor(
    sandbox: &OwnedSandbox,
    env_state: EnvironmentState,
) -> EnvironmentDescriptor {
    let identity = format!(
        "{}|{}|{}",
        sandbox.runtime, sandbox.environment_id, sandbox.request_key
    );
    let id = EnvironmentId::new(format!("ctr-{}", fnv1a(&identity)))
        .expect("container environment id is non-empty");
    EnvironmentDescriptor {
        id,
        host_os: HostOs::Linux,
        kind: EnvironmentKind::Container,
        locator: format!("container://{}/{}", sandbox.runtime, sandbox.request_key),
        state: env_state,
    }
}

fn environment_state_for_sandbox(state: SandboxState) -> EnvironmentState {
    match state {
        SandboxState::Created | SandboxState::Running | SandboxState::Stopped => {
            EnvironmentState::Online
        }
        SandboxState::Removed => EnvironmentState::Offline,
        SandboxState::Planned | SandboxState::Executing | SandboxState::Interrupted => {
            EnvironmentState::Unknown
        }
    }
}

fn sync_container_environment(
    state: &CoreState,
    sandbox: &mut OwnedSandbox,
    env_state: EnvironmentState,
) -> Result<(), PortError> {
    let descriptor = container_environment_descriptor(sandbox, env_state);
    let registry = state.registry.lock().expect("registry");
    registry.upsert_environment(&descriptor).map_err(|error| {
        PortError::new(
            ErrorCode::EngineError,
            format!("container environment registry: {error}"),
        )
    })?;
    drop(registry);
    sandbox.container_environment = Some(descriptor);
    Ok(())
}

async fn execute_bounded(
    config: &R8aConfig,
    plan: &ActionPlan,
) -> Result<ActionOutcome, PortError> {
    let executor = config.executor.clone();
    match tokio::time::timeout(config.execution_timeout, executor.execute(plan)).await {
        Ok(result) => result,
        Err(_) => Err(PortError::new(
            ErrorCode::Timeout,
            "runtime executor превысил bounded timeout",
        )),
    }
}

async fn inspect_owned_bounded(
    config: &R8aConfig,
    sandbox: &OwnedSandbox,
) -> Result<InspectedContainer, PortError> {
    let runtime = parse_runtime(&sandbox.runtime)?;
    let container_id = sandbox.container_id.as_deref().ok_or_else(|| {
        PortError::new(
            ErrorCode::Conflict,
            "sandbox без container_id: inspect невозможен",
        )
    })?;
    let plan = binder(
        container_inspect_plan(runtime, container_id),
        &sandbox.endpoint,
    )?;
    let executor = config.executor.clone();
    let request_key = sandbox.request_key.clone();
    let inspected = match tokio::time::timeout(
        config.inspect_timeout,
        executor.inspect_owned(&plan, "core", &request_key),
    )
    .await
    {
        Ok(result) => result?,
        Err(_) => {
            return Err(PortError::new(
                ErrorCode::Timeout,
                "inspect container превысил bounded timeout",
            ));
        }
    };
    if inspected.container_id != container_id {
        return Err(PortError::new(
            ErrorCode::Conflict,
            "inspect вернул container id, не совпадающий с durable receipt",
        ));
    }
    if inspected.state.is_empty()
        || !inspected
            .state
            .chars()
            .all(|symbol| symbol.is_ascii_alphanumeric() || matches!(symbol, '_' | '-'))
    {
        return Err(PortError::new(
            ErrorCode::NotVerified,
            "inspect вернул недопустимое состояние контейнера",
        ));
    }
    Ok(inspected)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReconcileRequest {
    environment_id: String,
}

async fn reconcile_sandbox(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<ReconcileRequest>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let config = state.r8a_config.lock().expect("r8a config").clone();
    let sandbox = {
        let r8a = state.r8a.lock().expect("r8a");
        r8a.sandboxes.get(&id).cloned()
    };
    let Some(sandbox) = sandbox else {
        return fail(PortError::new(ErrorCode::NotFound, "sandbox не найден"));
    };
    if sandbox.environment_id != body.environment_id {
        return fail(PortError::permission_required(
            "environment не совпадает с сохранённым",
        ));
    }
    let Ok(environment) = EnvironmentId::new(&sandbox.environment_id) else {
        return fail(PortError::invalid_input(
            "сохранённый environment_id невалиден",
        ));
    };
    if !config.granted(
        "sandbox.reconcile",
        &environment,
        None,
        sandbox.task_id.as_deref(),
    ) {
        return fail(PortError::permission_required(
            "нужен scoped grant sandbox.reconcile",
        ));
    }
    if !owned_by_current(&sandbox) && owner_alive(&sandbox) {
        return fail(PortError::new(
            ErrorCode::Conflict,
            "sandbox принадлежит живому другому Core",
        ));
    }
    if sandbox.state != SandboxState::Interrupted
        && !(sandbox.state == SandboxState::Stopped && orphaned_record(&sandbox))
    {
        return fail(PortError::new(
            ErrorCode::Conflict,
            "reconcile допускается только для interrupted или осиротевшего stopped",
        ));
    }
    let Some(container_id) = sandbox.container_id.clone() else {
        return fail(PortError::new(
            ErrorCode::Conflict,
            "interrupted без container_id: безопасная сверка невозможна, нужен новый план",
        ));
    };
    let runtime = match parse_runtime(&sandbox.runtime) {
        Ok(runtime) => runtime,
        Err(error) => return fail(error),
    };
    if let Err(error) = real_execution_gate(&config, &sandbox, runtime) {
        return fail(error);
    }
    let inspected = match inspect_owned_bounded(&config, &sandbox).await {
        Ok(inspected) => inspected,
        Err(error) => return fail(error),
    };
    if inspected.container_id != container_id {
        return fail(PortError::new(
            ErrorCode::EngineError,
            "inspect вернул чужой container id",
        ));
    }
    let next_state = match inspected.state.as_str() {
        "running" => SandboxState::Running,
        "exited" | "stopped" => SandboxState::Stopped,
        "created" => SandboxState::Created,
        _ => {
            return fail(PortError::new(
                ErrorCode::NotVerified,
                "inspect state не допускает автоматического перехода; запись остаётся interrupted",
            ));
        }
    };
    let descriptor = {
        let mut r8a = state.r8a.lock().expect("r8a");
        let Some(current) = r8a.sandboxes.get(&id).cloned() else {
            return fail(PortError::new(ErrorCode::NotFound, "sandbox не найден"));
        };
        let state_allowed = current.state == SandboxState::Interrupted
            || (current.state == SandboxState::Stopped && orphaned_record(&current));
        if !state_allowed
            || current.container_id.as_deref() != Some(container_id.as_str())
            || (!owned_by_current(&current) && owner_alive(&current))
        {
            return fail(PortError::new(
                ErrorCode::Conflict,
                "sandbox изменён конкурентно: reconcile отменён",
            ));
        }
        let mut updated = current;
        updated.state = next_state;
        updated.owner_pid = std::process::id();
        updated.owner_start = owner_start();
        let descriptor =
            container_environment_descriptor(&updated, environment_state_for_sandbox(next_state));
        updated.container_environment = Some(descriptor.clone());
        r8a.sandboxes.insert(id.clone(), updated.clone());
        let directory = state.state_dir.as_ref().clone();
        if let Err(error) = r8a.save(&directory) {
            return fail(error);
        }
        descriptor
    };
    {
        let registry = state.registry.lock().expect("registry");
        if let Err(error) = registry.upsert_environment(&descriptor) {
            return fail(PortError::new(
                ErrorCode::EngineError,
                format!("container environment registry: {error}"),
            ));
        }
    }
    let sandbox = {
        let r8a = state.r8a.lock().expect("r8a");
        r8a.sandboxes.get(&id).cloned()
    };
    Json(json!({
        "sandbox": sandbox,
        "inspected_state": inspected.state,
        "reconciled": true,
        "native": "NOT_VERIFIED"
    }))
    .into_response()
}

fn parse_runtime(value: &str) -> Result<RuntimeKind, PortError> {
    match value {
        "docker" => Ok(RuntimeKind::Docker),
        "podman" => Ok(RuntimeKind::Podman),
        _ => Err(PortError::invalid_input(
            "runtime должен быть docker|podman",
        )),
    }
}

fn owned_by_current(sandbox: &OwnedSandbox) -> bool {
    sandbox.owner_pid == std::process::id() && sandbox.owner_start == owner_start()
}

fn fnv1a(value: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in value.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

/// Внутренние хелперы, доступные другим модулям крейта для тестов/injection.
impl CoreState {
    /// Test-only: барьер, который оба параллельных create проходят до захвата
    /// общего lock. Позволяет детерминированно проверить атомарность.
    #[cfg(test)]
    pub(crate) fn set_r8a_create_barrier(&self, barrier: Option<Arc<tokio::sync::Barrier>>) {
        *self.r8a_create_barrier.lock().expect("r8a barrier") = barrier;
    }

    /// Заменяет конфигурацию R8a (только operator/harness).
    pub fn set_r8a_config(&self, config: R8aConfig) {
        *self.r8a_config.lock().expect("r8a config") = config;
    }

    /// Снимок R8a-состояния.
    pub fn r8a_snapshot(&self) -> R8aState {
        self.r8a.lock().expect("r8a").clone()
    }

    /// Инспекция плана без выполнения (read-only).
    pub fn r8a_plan_inspect(&self, plan: &ActionPlan) -> ActionOutcome {
        ActionOutcome {
            action: plan.action,
            container_id: plan.container_id.clone(),
            detail: plan.command_line(),
        }
    }
}

/// Путь ownership-файла (для тестов и диагностики).
pub fn ownership_path(directory: &FsPath) -> PathBuf {
    directory.join(OWNED_FILE)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> ExecutionProfile {
        ExecutionProfile::basic(format!("ghcr.io/acme/sandbox@sha256:{}", "a".repeat(64)))
    }

    #[test]
    fn profile_rejects_root_network_and_unpinned_image() {
        let policy = MountPolicy::default();
        let mut root = profile();
        root.user = "0:0".to_string();
        assert_eq!(
            root.validate(&policy).expect_err("root").code,
            ErrorCode::PermissionRequired
        );
        let mut unpinned = profile();
        unpinned.image = "ghcr.io/acme/sandbox:latest".to_string();
        assert_eq!(
            unpinned.validate(&policy).expect_err("tag").code,
            ErrorCode::Unsupported
        );
        let mut mount = profile();
        mount.mounts.push(ProfileMount {
            source: PathBuf::from("/var/run/docker.sock"),
            target: PathBuf::from("/workspace"),
            read_only: true,
        });
        assert_eq!(
            mount.validate(&policy).expect_err("socket").code,
            ErrorCode::PermissionRequired
        );
    }

    #[test]
    fn create_argv_for_both_runtimes_has_isolated_flags() {
        for kind in [RuntimeKind::Docker, RuntimeKind::Podman] {
            let argv = sandbox_create_argv(kind, &profile(), "harnessport-t", "req-1");
            let line = argv.join(" ");
            assert!(line.contains("--network none"), "{line}");
            assert!(line.contains("--cap-drop ALL"), "{line}");
            assert!(line.contains("--security-opt no-new-privileges"), "{line}");
            assert!(line.contains("--pids-limit 64"), "{line}");
            assert!(line.contains("--memory 512m"), "{line}");
            assert!(line.contains("--user 65532:65532"), "{line}");
            assert!(line.contains("--cpus 0.500"), "{line}");
            assert!(line.contains("--pull never"), "{line}");
            assert!(line.contains("harnessport.sandbox=req-1"), "{line}");
            assert!(!line.contains("--privileged"), "{line}");
        }
    }

    #[test]
    fn mount_policy_rejects_broad_and_ambiguous_sources() {
        let policy = MountPolicy {
            allowed_roots: vec![std::env::temp_dir()],
        };
        let mut broad = profile();
        broad.mounts.push(ProfileMount {
            source: PathBuf::from("/"),
            target: PathBuf::from("/workspace"),
            read_only: true,
        });
        let error = broad.validate(&policy).expect_err("broad");
        assert_eq!(error.code, ErrorCode::PermissionRequired, "{error:?}");

        let mut comma = profile();
        comma.mounts.push(ProfileMount {
            source: PathBuf::from("/tmp/a,b"),
            target: PathBuf::from("/workspace"),
            read_only: true,
        });
        let error = comma.validate(&policy).expect_err("comma");
        assert_eq!(error.code, ErrorCode::InvalidInput, "{error:?}");

        let mut missing = profile();
        missing.mounts.push(ProfileMount {
            source: std::env::temp_dir().join("harnessport-does-not-exist"),
            target: PathBuf::from("/workspace"),
            read_only: true,
        });
        let error = missing.validate(&policy).expect_err("missing");
        assert_eq!(error.code, ErrorCode::Unsupported, "{error:?}");
    }

    #[test]
    fn mount_policy_rejects_broad_roots_and_canonical_escape() {
        for broad_root in ["/", "/home", "/var"] {
            let policy = MountPolicy {
                allowed_roots: vec![PathBuf::from(broad_root)],
            };
            let error = profile().validate(&policy).expect_err("broad root");
            assert_eq!(
                error.code,
                ErrorCode::PermissionRequired,
                "{broad_root}: {error:?}"
            );
        }
        let base = std::env::temp_dir().join(format!(
            "harnessport-mount-canonical-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|value| value.as_nanos())
                .unwrap_or(0)
        ));
        let inside = base.join("inside");
        let outside = base.join("outside");
        std::fs::create_dir_all(&inside).expect("inside");
        std::fs::create_dir_all(&outside).expect("outside");
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(&outside, inside.join("escape")).expect("escape symlink");
            let policy = MountPolicy {
                allowed_roots: vec![base.clone()],
            };
            let mut escaped = profile();
            escaped.mounts.push(ProfileMount {
                source: inside.join("escape"),
                target: PathBuf::from("/workspace"),
                read_only: true,
            });
            let error = escaped.validate(&policy).expect_err("canonical escape");
            assert_eq!(error.code, ErrorCode::PermissionRequired, "{error:?}");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    struct RuntimeExecutor;

    #[async_trait::async_trait]
    impl ContainerExecutor for RuntimeExecutor {
        fn requires_runtime(&self) -> bool {
            true
        }

        fn runtime_execution_identity(
            &self,
        ) -> Option<harnessport_runtimes::RuntimeExecutionIdentity> {
            Some(harnessport_runtimes::RuntimeExecutionIdentity {
                runtime: RuntimeKind::Docker,
                endpoint: "unix:///var/run/docker.sock".to_string(),
                daemon_id: "daemon-A".to_string(),
            })
        }

        async fn execute(&self, _plan: &ActionPlan) -> Result<ActionOutcome, PortError> {
            Err(PortError::new(ErrorCode::NotVerified, "test executor"))
        }
    }

    struct IdentitylessRuntimeExecutor;

    #[async_trait::async_trait]
    impl ContainerExecutor for IdentitylessRuntimeExecutor {
        fn requires_runtime(&self) -> bool {
            true
        }

        async fn execute(&self, _plan: &ActionPlan) -> Result<ActionOutcome, PortError> {
            Err(PortError::new(
                ErrorCode::NotVerified,
                "identityless test executor",
            ))
        }
    }

    fn test_sandbox() -> OwnedSandbox {
        OwnedSandbox {
            id: "sbx-test".to_string(),
            runtime: "docker".to_string(),
            container_id: None,
            request_key: "req-test".to_string(),
            profile_id: "sandbox-basic".to_string(),
            environment_id: "env-host".to_string(),
            endpoint: "unix:///var/run/docker.sock".to_string(),
            profile_fingerprint: "0".repeat(64),
            task_id: None,
            execution_mode: ExecutionMode::RuntimeTest,
            daemon_id: Some("daemon-A".to_string()),
            owner_pid: std::process::id(),
            owner_start: 1,
            state: SandboxState::Planned,
            plan: None,
            plan_digest: None,
            created_at_ms: 1,
            container_environment: None,
        }
    }

    #[test]
    fn real_execution_gate_default_denies_and_requires_immutable_test_identity() {
        let sandbox = test_sandbox();
        let default = R8aConfig::default();
        real_execution_gate(&default, &sandbox, RuntimeKind::Docker).expect("fixture executor");

        // Production default-deny: даже при полном test identity на записи,
        // без явного operator test mode реальный executor запрещён.
        let mut test_mode = default.clone();
        test_mode.executor = Arc::new(RuntimeExecutor);
        let error = real_execution_gate(&test_mode, &sandbox, RuntimeKind::Docker)
            .expect_err("production default deny");
        assert_eq!(error.code, ErrorCode::NotVerified);

        test_mode.runtime_test_mode = Some(RuntimeTestMode {
            environment_id: EnvironmentId::new("env-host").expect("env"),
            runtime: RuntimeKind::Podman,
            endpoint: "unix:///run/user/1000/podman/podman.sock".to_string(),
            daemon_id: "daemon-A".to_string(),
        });
        assert_eq!(
            real_execution_gate(&test_mode, &sandbox, RuntimeKind::Docker)
                .expect_err("wrong runtime")
                .code,
            ErrorCode::NotVerified
        );

        test_mode.runtime_test_mode = Some(RuntimeTestMode {
            environment_id: EnvironmentId::new("env-host").expect("env"),
            runtime: RuntimeKind::Docker,
            endpoint: "unix:///var/run/docker.sock".to_string(),
            daemon_id: "daemon-A".to_string(),
        });
        real_execution_gate(&test_mode, &sandbox, RuntimeKind::Docker).expect("test mode");

        // requires_runtime=true с identity None (OperatorExecutor и подобные)
        // не допускается даже при точном совпадении test mode и ownership.
        let mut identityless = test_mode.clone();
        identityless.executor = Arc::new(IdentitylessRuntimeExecutor);
        let error = real_execution_gate(&identityless, &sandbox, RuntimeKind::Docker)
            .expect_err("missing executor identity");
        assert_eq!(error.code, ErrorCode::NotVerified);
        assert!(
            error.message.contains("runtime_execution_identity"),
            "{error:?}"
        );

        // Test mode ограничен одним environment: другой environment в
        // ownership/запросе не проходит даже при совпадении runtime/endpoint.
        let mut foreign_env = sandbox.clone();
        foreign_env.environment_id = "env-other".to_string();
        assert_eq!(
            real_execution_gate(&test_mode, &foreign_env, RuntimeKind::Docker)
                .expect_err("foreign environment")
                .code,
            ErrorCode::NotVerified
        );

        // Legacy/plan-only запись без identity не переходит к реальному
        // исполнению даже при включённом test mode — нужен новый план.
        let mut legacy = sandbox.clone();
        legacy.execution_mode = ExecutionMode::PlanOnly;
        legacy.daemon_id = None;
        assert_eq!(
            real_execution_gate(&test_mode, &legacy, RuntimeKind::Docker)
                .expect_err("legacy")
                .code,
            ErrorCode::NotVerified
        );

        // Смена daemon id (A → B) на том же endpoint ломает совпадение с
        // durable ownership: нужен новый план.
        let mut switched_daemon = sandbox.clone();
        switched_daemon.daemon_id = Some("daemon-B".to_string());
        assert_eq!(
            real_execution_gate(&test_mode, &switched_daemon, RuntimeKind::Docker)
                .expect_err("daemon switched")
                .code,
            ErrorCode::NotVerified
        );

        // Смена endpoint в ownership без нового плана также запрещена.
        let mut switched_endpoint = sandbox.clone();
        switched_endpoint.endpoint = "unix:///run/other.sock".to_string();
        assert_eq!(
            real_execution_gate(&test_mode, &switched_endpoint, RuntimeKind::Docker)
                .expect_err("endpoint switched")
                .code,
            ErrorCode::NotVerified
        );

        // Невалидный environment в ownership отклоняется.
        let mut bad_env = sandbox;
        bad_env.environment_id = String::new();
        assert_eq!(
            real_execution_gate(&test_mode, &bad_env, RuntimeKind::Docker)
                .expect_err("bad env")
                .code,
            ErrorCode::NotVerified
        );
    }

    #[test]
    fn legacy_owned_sandbox_json_loads_as_plan_only_without_identity() {
        let legacy = r#"{
            "id":"sbx-legacy","runtime":"docker","container_id":"ctr1",
            "request_key":"req","profile_id":"sandbox-basic","environment_id":"env-host",
            "endpoint":"unix:///var/run/docker.sock","profile_fingerprint":"00",
            "task_id":null,"owner_pid":1,"owner_start":1,"state":"running",
            "plan":null,"plan_digest":null,"created_at_ms":1
        }"#;
        let sandbox: OwnedSandbox = serde_json::from_str(legacy).expect("legacy json");
        assert_eq!(sandbox.execution_mode, ExecutionMode::PlanOnly);
        assert_eq!(sandbox.daemon_id, None);
    }

    #[test]
    fn state_restart_marks_executing_as_interrupted() {
        let directory = std::env::temp_dir().join(format!(
            "harnessport-r8a-exec-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(&directory).expect("dir");
        let mut state = R8aState::default();
        let mut sandbox = OwnedSandbox {
            id: "sbx-exec".to_string(),
            runtime: "docker".to_string(),
            container_id: None,
            request_key: "req-exec".to_string(),
            profile_id: "sandbox-basic".to_string(),
            environment_id: "env-host".to_string(),
            endpoint: "unix:///var/run/docker.sock".to_string(),
            profile_fingerprint: "0".repeat(64),
            task_id: None,
            execution_mode: ExecutionMode::PlanOnly,
            daemon_id: None,
            owner_pid: 999_999,
            owner_start: 1,
            state: SandboxState::Executing,
            plan: None,
            plan_digest: None,
            created_at_ms: 1,
            container_environment: None,
        };
        sandbox.created_at_ms = 2;
        state.sandboxes.insert("sbx-exec".to_string(), sandbox);
        state.save(&directory).expect("save");
        let loaded = R8aState::load(&directory).expect("load");
        assert_eq!(loaded.recovered, 1);
        assert_eq!(
            loaded.sandboxes["sbx-exec"].state,
            SandboxState::Interrupted
        );
    }

    struct NoopExecutor;

    #[async_trait::async_trait]
    impl ContainerExecutor for NoopExecutor {
        async fn execute(&self, plan: &ActionPlan) -> Result<ActionOutcome, PortError> {
            Ok(ActionOutcome {
                action: plan.action,
                container_id: Some("ctr-test".to_string()),
                detail: "noop".to_string(),
            })
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_create_boundary_smoke_one_insert() {
        use axum::extract::State;
        #[cfg(windows)]
        let directory = {
            let base = std::env::var_os("USERPROFILE")
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir)
                .join(".harnessport-r8a-tests");
            if let Some(parent) = base.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let path = base.join(format!(
                "harnessport-r8a-race-{}-{}",
                std::process::id(),
                now_ms()
            ));
            crate::win_acl::ensure_secure_dir(&path).expect("secure dir");
            path
        };
        #[cfg(not(windows))]
        let directory = std::env::temp_dir().join(format!(
            "harnessport-r8a-race-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let state = CoreState::new(&directory).expect("state");
        let environment = EnvironmentId::new("env-host").expect("env");
        state.set_r8a_config(R8aConfig {
            executor: Arc::new(NoopExecutor),
            mount_policy: MountPolicy::default(),
            profiles: vec![ExecutionProfile::basic(format!(
                "ghcr.io/acme/sandbox@sha256:{}",
                "a".repeat(64)
            ))],
            runtime_test_mode: None,
            runtime_sockets: harnessport_runtimes::default_runtime_socket_paths(),
            grants: vec![RuntimeGrant {
                permission: "sandbox.create".to_string(),
                environment_id: environment.clone(),
                container_id: None,
                task_id: None,
            }],
            execution_timeout: std::time::Duration::from_secs(120),
            inspect_timeout: std::time::Duration::from_secs(15),
        });
        state.set_r8a_create_barrier(Some(Arc::new(tokio::sync::Barrier::new(2))));
        let token = std::fs::read_to_string(directory.join("api-token"))
            .expect("token")
            .trim()
            .to_string();
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {token}").parse().expect("header"),
        );
        let body = || CreateSandboxRequest {
            runtime: "docker".to_string(),
            environment_id: "env-host".to_string(),
            profile_id: "sandbox-basic".to_string(),
            request_key: "req-unit-race".to_string(),
            task_id: None,
        };
        let first = create_sandbox(State(state.clone()), headers.clone(), Json(body()));
        let second = create_sandbox(State(state.clone()), headers, Json(body()));
        let (first, second) = tokio::join!(first, second);
        assert_eq!(first.status(), StatusCode::OK);
        assert_eq!(second.status(), StatusCode::OK);
        let first_body = axum::body::to_bytes(first.into_body(), 64 * 1024)
            .await
            .expect("body");
        let second_body = axum::body::to_bytes(second.into_body(), 64 * 1024)
            .await
            .expect("body");
        let first: serde_json::Value = serde_json::from_slice(&first_body).expect("json");
        let second: serde_json::Value = serde_json::from_slice(&second_body).expect("json");
        assert_eq!(first["sandbox"]["id"], second["sandbox"]["id"]);
        let replayed = [&first, &second]
            .iter()
            .filter(|value| value["replayed"] == true)
            .count();
        // Smoke: на границе create оба запроса доходят до lock. Это НЕ
        // доказательство regression-детекции: при отсутствии await между
        // проверкой и вставкой один хендлер успевает завершить обе секции.
        assert_eq!(
            replayed, 1,
            "ровно один replay при двух параллельных create"
        );
        assert_eq!(state.r8a_snapshot().sandboxes.len(), 1);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn state_restart_marks_running_sandbox_interrupted() {
        let directory = std::env::temp_dir().join(format!(
            "harnessport-r8a-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(&directory).expect("dir");
        let mut state = R8aState::default();
        state.sandboxes.insert(
            "sbx-1".to_string(),
            OwnedSandbox {
                id: "sbx-1".to_string(),
                runtime: "docker".to_string(),
                container_id: Some("abc".to_string()),
                request_key: "req".to_string(),
                profile_id: "sandbox-basic".to_string(),
                environment_id: "env-host".to_string(),
                endpoint: "unix:///var/run/docker.sock".to_string(),
                profile_fingerprint: "0".repeat(64),
                task_id: None,
                execution_mode: ExecutionMode::PlanOnly,
                daemon_id: None,
                owner_pid: 999_999,
                owner_start: 1,
                state: SandboxState::Running,
                plan: None,
                plan_digest: None,
                created_at_ms: 1,
                container_environment: None,
            },
        );
        state.save(&directory).expect("save");
        let loaded = R8aState::load(&directory).expect("load");
        assert_eq!(loaded.recovered, 1);
        assert_eq!(loaded.sandboxes["sbx-1"].state, SandboxState::Interrupted);
    }
}
