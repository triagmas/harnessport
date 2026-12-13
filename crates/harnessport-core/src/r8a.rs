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
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use harnessport_protocol::errors::{ErrorCode, PortError};
use harnessport_protocol::identity::EnvironmentId;
use harnessport_runtimes::{
    ActionOutcome, ActionPlan, ApprovalGatedExecutor, ContainerExecutor, PlanAction, RuntimeKind,
    container_probe_plan, runtime_availability, sandbox_create_argv, sandbox_remove_plan,
    sandbox_start_plan, sandbox_stop_plan,
};
pub use harnessport_runtimes::{ExecutionProfile, MountPolicy, ProfileMount};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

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
}

impl std::fmt::Debug for R8aConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("R8aConfig")
            .field("mount_policy", &self.mount_policy)
            .field("profiles", &self.profiles.len())
            .field("grants", &self.grants.len())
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
    /// Task-scope.
    pub task_id: Option<String>,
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
            if matches!(sandbox.state, SandboxState::Running | SandboxState::Created) {
                sandbox.state = SandboxState::Interrupted;
                state.recovered += 1;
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

fn plan_digest(plan: &ActionPlan) -> String {
    let mut hasher = Sha256::new();
    hasher.update(format!("{:?}", plan.kind).as_bytes());
    hasher.update(b"|");
    hasher.update(format!("{:?}", plan.action).as_bytes());
    hasher.update(b"|");
    hasher.update(plan.command_line().as_bytes());
    format!("{:x}", hasher.finalize())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis() as u64)
        .unwrap_or(0)
}

fn owner_start() -> u64 {
    // Стабильная в пределах процесса метка; отдельного procfs-контракта нет.
    static START: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *START.get_or_init(now_ms)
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
        .route("/v1/sandboxes/{id}/approve", post(approve_sandbox))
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

#[derive(Deserialize)]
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
    if !config.granted("container.probe", &environment, Some(&container_id), None) {
        return fail(PortError::permission_required(
            "нужен scoped grant container.probe на контейнер",
        ));
    }
    let container = state
        .inventory_snapshot()
        .runtimes
        .containers
        .into_iter()
        .find(|candidate| candidate.id == container_id || candidate.name == container_id);
    let Some(container) = container else {
        return fail(PortError::new(
            ErrorCode::NotFound,
            "контейнер не найден в read-only инвентаре",
        ));
    };
    let plan = match container_probe_plan(container.runtime_kind, &container.id, &body.engine) {
        Ok(plan) => plan,
        Err(error) => return fail(error),
    };
    Json(json!({
        "plan": plan,
        "approval_required": true,
        "native": "NOT_VERIFIED"
    }))
    .into_response()
}

#[derive(Deserialize)]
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
    let config = state.r8a_config.lock().expect("r8a config").clone();
    if !config.granted(
        "container.attach",
        &environment,
        Some(&container_id),
        body.task_id.as_deref(),
    ) {
        return fail(PortError::permission_required(
            "нужен scoped grant container.attach",
        ));
    }
    let container = state
        .inventory_snapshot()
        .runtimes
        .containers
        .into_iter()
        .find(|candidate| candidate.id == container_id || candidate.name == container_id);
    let Some(container) = container else {
        return fail(PortError::new(ErrorCode::NotFound, "контейнер не найден"));
    };
    if container.runtime_kind != runtime {
        return fail(PortError::invalid_input(
            "runtime не совпадает с инвентарём",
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
    let mut r8a = state.r8a.lock().expect("r8a");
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

async fn list_sandboxes(State(state): State<CoreState>, headers: HeaderMap) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let r8a = state.r8a.lock().expect("r8a").clone();
    let items: Vec<_> = r8a.sandboxes.values().cloned().collect();
    Json(json!({ "items": items, "recovered": r8a.recovered, "native": "NOT_VERIFIED" }))
        .into_response()
}

#[derive(Deserialize)]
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
    let profile = match config.profile(&body.profile_id) {
        Ok(profile) => profile,
        Err(error) => return fail(error),
    };
    if let Err(error) = profile.validate(&config.mount_policy) {
        return fail(error);
    }
    // Idempotency: тот же request_key и профиль — тот же sandbox.
    {
        let r8a = state.r8a.lock().expect("r8a");
        if let Some(existing_id) = r8a.request_keys.get(&body.request_key) {
            if let Some(existing) = r8a.sandboxes.get(existing_id) {
                if existing.profile_id == profile.id && existing.runtime == body.runtime {
                    return Json(json!({
                        "sandbox": existing,
                        "replayed": true,
                        "native": "NOT_VERIFIED"
                    }))
                    .into_response();
                }
                return fail(PortError::new(
                    ErrorCode::Conflict,
                    "request_key уже использован с другим профилем/runtime",
                ));
            }
        }
    }
    let id = format!("sbx-{}", fnv1a(&body.request_key));
    let plan = ActionPlan {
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
    // Создание только планирует: исполнение — исключительно через approve с
    // точным plan_digest, чтобы ownership-запись всегда соответствовала argv.
    let digest = plan_digest(&plan);
    let sandbox = OwnedSandbox {
        id: id.clone(),
        runtime: format!("{runtime:?}").to_lowercase(),
        container_id: None,
        request_key: body.request_key.clone(),
        profile_id: profile.id.clone(),
        task_id: body.task_id.clone(),
        owner_pid: std::process::id(),
        owner_start: owner_start(),
        state: SandboxState::Planned,
        plan: Some(plan.clone()),
        plan_digest: Some(digest.clone()),
        created_at_ms: now_ms(),
    };
    {
        let mut r8a = state.r8a.lock().expect("r8a");
        r8a.request_keys
            .insert(body.request_key.clone(), id.clone());
        r8a.sandboxes.insert(id.clone(), sandbox.clone());
        let directory = state.state_dir.as_ref().clone();
        if let Err(error) = r8a.save(&directory) {
            return fail(error);
        }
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

async fn get_sandbox(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let r8a = state.r8a.lock().expect("r8a");
    match r8a.sandboxes.get(&id) {
        Some(sandbox) => {
            Json(json!({ "sandbox": sandbox, "native": "NOT_VERIFIED" })).into_response()
        }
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
    if !owned_by_current(&sandbox) {
        return fail(PortError::new(
            ErrorCode::Conflict,
            "sandbox принадлежит другому Core",
        ));
    }
    let Ok(environment) = EnvironmentId::new(&body.environment_id) else {
        return fail(PortError::invalid_input("environment_id невалиден"));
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
        Ok(plan) => Json(json!({
            "plan": plan,
            "plan_digest": plan_digest(&plan),
            "approval_required": true,
            "sandbox_id": id,
            "native": "NOT_VERIFIED"
        }))
        .into_response(),
        Err(error) => fail(error),
    }
}

#[derive(Deserialize)]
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
    if !owned_by_current(&sandbox) {
        return fail(PortError::new(
            ErrorCode::Conflict,
            "sandbox принадлежит другому Core",
        ));
    }
    let Ok(environment) = EnvironmentId::new(&body.environment_id) else {
        return fail(PortError::invalid_input("environment_id невалиден"));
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
    if sandbox.container_id.is_none() {
        // Записи без контейнера: удаление только ownership-записи, runtime нет.
        let mut r8a = state.r8a.lock().expect("r8a");
        r8a.sandboxes.remove(&id);
        r8a.request_keys.remove(&sandbox.request_key);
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
        Ok(plan) => Json(json!({
            "plan": plan,
            "plan_digest": plan_digest(&plan),
            "approval_required": true,
            "sandbox_id": id,
            "native": "NOT_VERIFIED"
        }))
        .into_response(),
        Err(error) => fail(error),
    }
}

fn restore_state(state: &CoreState, id: &str, previous: SandboxState) {
    let mut r8a = state.r8a.lock().expect("r8a");
    if let Some(sandbox) = r8a.sandboxes.get_mut(id) {
        sandbox.state = previous;
    }
    let directory = state.state_dir.as_ref().clone();
    let _ = r8a.save(&directory);
}

#[derive(Deserialize)]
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
    // Сериализация по sandbox id: два параллельных approve с одним digest не
    // должны оба пройти проверку состояния до записи результата.
    let lock = state.r8a_sandbox_lock(&id).await;
    let _guard = lock.lock().await;
    let config = state.r8a_config.lock().expect("r8a config").clone();
    let sandbox = {
        let r8a = state.r8a.lock().expect("r8a");
        r8a.sandboxes.get(&id).cloned()
    };
    let Some(sandbox) = sandbox else {
        return fail(PortError::new(ErrorCode::NotFound, "sandbox не найден"));
    };
    if !owned_by_current(&sandbox) {
        return fail(PortError::new(
            ErrorCode::Conflict,
            "sandbox принадлежит другому Core",
        ));
    }
    let Ok(environment) = EnvironmentId::new(&body.environment_id) else {
        return fail(PortError::invalid_input("environment_id невалиден"));
    };
    if !config.granted(
        "sandbox.approve",
        &environment,
        None,
        sandbox.task_id.as_deref(),
    ) {
        return fail(PortError::permission_required(
            "нужен scoped grant sandbox.approve",
        ));
    }
    let action = body.action.as_deref().unwrap_or("create");
    if action != "create" {
        let required = match action {
            "stop" => "sandbox.stop",
            "remove" => "sandbox.remove",
            _ => {
                return fail(PortError::invalid_input(
                    "action должен быть create|stop|remove",
                ));
            }
        };
        if !config.granted(required, &environment, None, sandbox.task_id.as_deref()) {
            return fail(PortError::permission_required(format!(
                "нужен scoped grant {required}"
            )));
        }
    }
    if action == "create" && sandbox.state != SandboxState::Planned {
        return fail(PortError::new(
            ErrorCode::Conflict,
            "create-approve допускается только из состояния planned",
        ));
    }
    if action == "stop" && !matches!(sandbox.state, SandboxState::Created | SandboxState::Running) {
        return fail(PortError::new(
            ErrorCode::Conflict,
            "stop-approve допускается только для created/running",
        ));
    }
    let plan = match action_plan(&sandbox, action) {
        Ok(plan) => plan,
        Err(error) => return fail(error),
    };
    let digest = plan_digest(&plan);
    if digest != body.plan_digest {
        return fail(PortError::permission_required(
            "plan_digest не совпадает с точным планом; исполнение отклонено",
        ));
    }
    // Атомарный claim под общим std Mutex: только один approve переводит
    // запись в Executing; параллельный увидит чужое состояние и получит 409.
    {
        let mut r8a = state.r8a.lock().expect("r8a");
        let Some(current) = r8a.sandboxes.get(&id) else {
            return fail(PortError::new(ErrorCode::NotFound, "sandbox не найден"));
        };
        let claimable = match action {
            "create" => current.state == SandboxState::Planned,
            "stop" => matches!(current.state, SandboxState::Created | SandboxState::Running),
            _ => true,
        };
        if !claimable {
            return fail(PortError::new(
                ErrorCode::Conflict,
                "approve уже выполнен или состояние изменилось",
            ));
        }
        let mut claimed = current.clone();
        claimed.state = SandboxState::Executing;
        r8a.sandboxes.insert(id.clone(), claimed);
        let directory = state.state_dir.as_ref().clone();
        if let Err(error) = r8a.save(&directory) {
            return fail(error);
        }
    }
    let previous_state = sandbox.state;
    let outcome = match config.executor.execute(&plan).await {
        Ok(outcome) => outcome,
        Err(error) if error.code == ErrorCode::ApprovalRequired => {
            restore_state(&state, &id, previous_state);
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
        Err(error) => {
            restore_state(&state, &id, previous_state);
            return fail(error);
        }
    };
    let expected = match action {
        "create" => PlanAction::Create,
        "stop" => PlanAction::Stop,
        _ => PlanAction::Remove,
    };
    if outcome.action != expected {
        restore_state(&state, &id, previous_state);
        return fail(PortError::new(
            ErrorCode::EngineError,
            "executor вернул чужое действие",
        ));
    }
    let mut updated = sandbox.clone();
    match action {
        "create" => {
            updated.container_id = outcome.container_id.clone();
            updated.state = SandboxState::Created;
            if let Some(container_id) = outcome.container_id.clone() {
                let start = sandbox_start_plan(
                    match parse_runtime(&sandbox.runtime) {
                        Ok(runtime) => runtime,
                        Err(error) => return fail(error),
                    },
                    &container_id,
                );
                match config.executor.execute(&start).await {
                    Ok(start_outcome) if start_outcome.action == PlanAction::Start => {
                        updated.state = SandboxState::Running;
                    }
                    Ok(_) => {
                        return fail(PortError::new(
                            ErrorCode::EngineError,
                            "executor вернул чужое действие",
                        ));
                    }
                    Err(error) => {
                        let mut r8a = state.r8a.lock().expect("r8a");
                        r8a.sandboxes.insert(id.clone(), updated.clone());
                        let directory = state.state_dir.as_ref().clone();
                        let _ = r8a.save(&directory);
                        return fail(error);
                    }
                }
            }
        }
        "stop" => updated.state = SandboxState::Stopped,
        _ => updated.state = SandboxState::Removed,
    }
    if action == "remove" {
        let mut r8a = state.r8a.lock().expect("r8a");
        r8a.sandboxes.remove(&id);
        r8a.request_keys.remove(&sandbox.request_key);
        let directory = state.state_dir.as_ref().clone();
        if let Err(error) = r8a.save(&directory) {
            return fail(error);
        }
        return Json(json!({
            "sandbox": updated,
            "plan_digest": digest,
            "executed": true,
            "removed": true,
            "native": "NOT_VERIFIED"
        }))
        .into_response();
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
    /// Заменяет конфигурацию R8a (только operator/harness).
    pub fn set_r8a_config(&self, config: R8aConfig) {
        *self.r8a_config.lock().expect("r8a config") = config;
    }

    /// Снимок R8a-состояния.
    pub fn r8a_snapshot(&self) -> R8aState {
        self.r8a.lock().expect("r8a").clone()
    }

    /// Возвращает lock конкретного sandbox для сериализации мутаций.
    pub(crate) async fn r8a_sandbox_lock(&self, id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.r8a_sandbox_locks.lock().await;
        locks
            .entry(id.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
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
            assert!(line.contains("harnessport.sandbox=req-1"), "{line}");
            assert!(!line.contains("--privileged"), "{line}");
        }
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
                task_id: None,
                owner_pid: 999_999,
                owner_start: 1,
                state: SandboxState::Running,
                plan: None,
                plan_digest: None,
                created_at_ms: 1,
            },
        );
        state.save(&directory).expect("save");
        let loaded = R8aState::load(&directory).expect("load");
        assert_eq!(loaded.recovered, 1);
        assert_eq!(loaded.sandboxes["sbx-1"].state, SandboxState::Interrupted);
    }
}
