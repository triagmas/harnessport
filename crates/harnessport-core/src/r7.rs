//! R7 Backend API: tasks, scoped events, approvals/questions and opt-in
//! tool/MCP provisioning.
//!
//! Только loopback API с bearer-токеном. Все операции проверяют полный
//! SessionRef, operator-configured binding и scoped grant. Fixture MCP path не
//! является native provisioning: production tool/MCP в рабочих профилях не
//! устанавливается.

use crate::api::{CoreState, WatchBinding};
use crate::events::now_rfc3339;
use crate::grants::{Grant, GrantScope, GrantStore};
use crate::plugin_process::{DISPATCH_GATE_DENIED_MESSAGE, ProcessAdapter};
use crate::ports::plugin::PluginPort;
use crate::r7_config::BindingEnv;
use crate::registry::Registry;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::FutureExt;
use harnessport_protocol::capability::CapabilitySet;
use harnessport_protocol::errors::{ErrorCode, PortError};
use harnessport_protocol::events::{EventEnvelope, EventPayload};
use harnessport_protocol::identity::{EnvironmentDescriptor, EnvironmentId, SessionRef};
use harnessport_protocol::task::{
    TASK_ACCEPTED, TASK_CANCELED, TASK_COMPLETED, TASK_DISCONNECTED, TASK_FAILED, TASK_UNKNOWN,
    TASK_WAITING, TASK_WORKING, TaskRecord, TaskRef,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};

/// R7 resource version, отдаётся в `/v1/health` и `/v1/r7`.
pub const R7_API_VERSION: &str = "r7/1";

const MAX_TASK_TEXT: usize = 65_536;
const MAX_TOOL_ARGUMENT: usize = 4_096;
const MAX_MCP_FRAME: usize = 64 * 1024;
const MAX_PROVISION_TTL_MS: u64 = 600_000;

/// Provision/approval fixture state. Task records живут в Registry.
#[derive(Debug, Default)]
pub struct R7State {
    provisions: HashMap<String, Provision>,
    approvals: HashMap<String, ApprovalRecord>,
    discovered: Vec<DiscoveredEngine>,
    unavailable: Vec<UnavailableEngine>,
    next_id: u64,
}

/// Operator-configured R7 defaults. Empty = deny everything.
#[derive(Debug, Default)]
pub struct R7Config {
    pub bindings: Vec<WatchBinding>,
    /// Remote bindings derived from `--r8b-config` (synthetic r8b:// manifest).
    pub remote_bindings: Vec<WatchBinding>,
    pub environments: Vec<EnvironmentDescriptor>,
    /// Id окружений, добавленных из --r8b-config; при переконфигурации
    /// заменяются, но не смешиваются с локальными.
    pub remote_environment_ids: Vec<EnvironmentId>,
    /// Allowlisted env-переменные, привязанные к конкретному binding.
    pub binding_envs: Vec<BindingEnv>,
    pub grants: GrantStore,
    /// R8b operator grants (scoped by environment/installation/session/task).
    pub remote_grants: GrantStore,
    pub mcp_server: Option<PathBuf>,
    pub fixture_approvals: bool,
    pub generation: u64,
}

#[derive(Debug, Clone)]
pub(crate) struct DiscoveredEngine {
    pub(crate) binding: WatchBinding,
    pub(crate) capabilities: Vec<harnessport_protocol::capability::Capability>,
    pub(crate) sessions: Vec<SessionRef>,
    /// Trusted transport binding per discovered session (`identity_key` -> `web`).
    /// Empty for adapters that do not publish transport metadata; unknown,
    /// ambiguous and contradictory metadata fail closed at discovery parse.
    pub(crate) session_transports: BTreeMap<String, String>,
    pub(crate) truncated: bool,
    pub(crate) reason: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct DiscoveredSessions {
    sessions: Vec<SessionRef>,
    session_transports: BTreeMap<String, String>,
    truncated: bool,
    reason: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct UnavailableEngine {
    pub(crate) binding: WatchBinding,
    pub(crate) code: ErrorCode,
    pub(crate) message: String,
}

impl R7State {
    pub(crate) fn discovered_snapshot(&self) -> Vec<DiscoveredEngine> {
        self.discovered.clone()
    }
}

/// Retained R6 observer adapter used by attach/poll/detach routes.
pub struct AttachmentHandle {
    adapter: Arc<tokio::sync::Mutex<ProcessAdapter>>,
    session_ref: SessionRef,
    expires_at: SystemTime,
    adapter_id: String,
    grant: Grant,
    generation: u64,
    _permit: tokio::sync::OwnedSemaphorePermit,
}

struct McpSession {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl std::fmt::Debug for McpSession {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("McpSession")
    }
}

impl McpSession {
    async fn start(program: &std::path::Path) -> Result<Self, PortError> {
        let mut child = tokio::process::Command::new(program)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| {
                PortError::new(ErrorCode::EngineError, format!("MCP spawn: {error}"))
            })?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| PortError::new(ErrorCode::EngineError, "MCP stdin недоступен"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| PortError::new(ErrorCode::EngineError, "MCP stdout недоступен"))?;
        Ok(Self {
            child,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: 1,
        })
    }

    async fn read_frame(&mut self) -> Result<Vec<u8>, PortError> {
        let mut output = Vec::with_capacity(4096);
        loop {
            let buffer = self.stdout.fill_buf().await.map_err(|error| {
                PortError::new(ErrorCode::Disconnected, format!("MCP read: {error}"))
            })?;
            if buffer.is_empty() {
                return Err(PortError::new(
                    ErrorCode::Disconnected,
                    "MCP server закрыл stdout",
                ));
            }
            if let Some(position) = buffer.iter().position(|byte| *byte == b'\n') {
                if output.len() + position + 1 > MAX_MCP_FRAME {
                    return Err(PortError::new(
                        ErrorCode::EngineError,
                        "MCP frame слишком большой",
                    ));
                }
                output.extend_from_slice(&buffer[..=position]);
                self.stdout.consume(position + 1);
                break;
            }
            if output.len() + buffer.len() > MAX_MCP_FRAME {
                return Err(PortError::new(
                    ErrorCode::EngineError,
                    "MCP frame слишком большой",
                ));
            }
            let length = buffer.len();
            output.extend_from_slice(buffer);
            self.stdout.consume(length);
        }
        Ok(output)
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value, PortError> {
        let id = self.next_id;
        self.next_id += 1;
        let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let mut line = serde_json::to_string(&request)
            .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?;
        if line.len() > MAX_MCP_FRAME {
            return Err(PortError::invalid_input("MCP request слишком большой"));
        }
        line.push('\n');
        let operation = async {
            self.stdin
                .write_all(line.as_bytes())
                .await
                .map_err(|error| {
                    PortError::new(ErrorCode::Disconnected, format!("MCP write: {error}"))
                })?;
            self.stdin.flush().await.map_err(|error| {
                PortError::new(ErrorCode::Disconnected, format!("MCP flush: {error}"))
            })?;
            self.read_frame().await
        };
        let response = tokio::time::timeout(Duration::from_secs(5), operation)
            .await
            .map_err(|_| PortError::new(ErrorCode::Timeout, "MCP operation timeout"))??;
        let response = String::from_utf8(response)
            .map_err(|_| PortError::new(ErrorCode::EngineError, "MCP frame не UTF-8"))?;
        let parsed: Value = serde_json::from_str(&response)
            .map_err(|_| PortError::new(ErrorCode::EngineError, "MCP response не JSON"))?;
        if parsed.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Err(PortError::new(
                ErrorCode::EngineError,
                "MCP envelope invalid",
            ));
        }
        if parsed.get("id").and_then(Value::as_u64) != Some(id) {
            return Err(PortError::new(
                ErrorCode::EngineError,
                "MCP correlation mismatch",
            ));
        }
        if parsed.get("error").is_some() {
            return Err(PortError::new(ErrorCode::EngineError, "MCP server error"));
        }
        parsed
            .get("result")
            .cloned()
            .ok_or_else(|| PortError::new(ErrorCode::EngineError, "MCP response без result"))
    }

    async fn shutdown(&mut self) {
        let _ = self.child.kill().await;
    }
}

impl std::fmt::Debug for AttachmentHandle {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AttachmentHandle")
            .field("session_ref", &self.session_ref)
            .field("adapter_id", &self.adapter_id)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

impl Provision {
    async fn shutdown(self) {
        self.client.lock().await.shutdown().await;
    }
}

fn provision_valid(state: &CoreState, provision: &Provision) -> bool {
    provision.deadline > Instant::now()
        && policy_generation(state) == provision.generation
        && state.r7_grant_allows("tool.provide", &provision.scope)
        && state.r7_binding_for(&provision.session_ref).is_some()
}

#[derive(Debug)]
struct Provision {
    id: String,
    tool_id: String,
    session_ref: SessionRef,
    scope: GrantScope,
    expires_at: SystemTime,
    deadline: Instant,
    generation: u64,
    tools: Value,
    client: Arc<tokio::sync::Mutex<McpSession>>,
    calls: Arc<tokio::sync::Semaphore>,
    _permit: tokio::sync::OwnedSemaphorePermit,
}

#[derive(Debug, Clone)]
struct ApprovalRecord {
    id: String,
    kind: String,
    session_ref: SessionRef,
    task_id: Option<String>,
    action: String,
    options: Value,
    state: String,
    decision: Option<String>,
    answer: Option<String>,
    native_applied: bool,
    created_at: String,
}

/// Routes are merged into the existing authenticated loopback router.
pub fn router() -> Router<CoreState> {
    Router::new()
        .route("/v1/r7", get(meta))
        .route("/v1/engines", get(engines))
        .route("/v1/engines/refresh", post(refresh_engines))
        .route("/v1/projects", get(projects))
        .route("/v1/models", get(models))
        .route("/v1/sessions/history", post(session_history))
        .route("/v1/sessions/attach", post(attach_session))
        .route("/v1/sessions/{attachment_id}/poll", post(poll_attachment))
        .route(
            "/v1/sessions/{attachment_id}/detach",
            post(detach_attachment),
        )
        .route("/v1/tasks", get(list_tasks).post(create_task))
        .route("/v1/tasks/{task_id}", get(get_task))
        .route("/v1/tasks/{task_id}/cancel", post(cancel_task))
        .route("/v1/tools", get(list_tools))
        .route("/v1/approvals", get(list_approvals).post(seed_approval))
        .route(
            "/v1/approvals/{approval_id}/resolve",
            post(resolve_approval),
        )
        .route("/v1/questions", get(list_questions))
        .route(
            "/v1/questions/{question_id}/resolve",
            post(resolve_question),
        )
        .route("/v1/mcp/provisions", get(list_provisions).post(provision))
        .route("/v1/mcp/provisions/{provision_id}", get(get_provision))
        .route(
            "/v1/mcp/provisions/{provision_id}/call",
            post(call_provision),
        )
        .route(
            "/v1/mcp/provisions/{provision_id}/unprovide",
            post(unprovide),
        )
}

fn status_for(code: ErrorCode) -> StatusCode {
    match code {
        ErrorCode::NotAuthenticated => StatusCode::UNAUTHORIZED,
        ErrorCode::PermissionRequired => StatusCode::FORBIDDEN,
        ErrorCode::InvalidInput => StatusCode::BAD_REQUEST,
        ErrorCode::NotFound | ErrorCode::SessionNotFound => StatusCode::NOT_FOUND,
        ErrorCode::Unsupported | ErrorCode::NotVerified | ErrorCode::RemoteUnsupported => {
            StatusCode::NOT_IMPLEMENTED
        }
        ErrorCode::Timeout => StatusCode::GATEWAY_TIMEOUT,
        ErrorCode::Busy | ErrorCode::Conflict => StatusCode::CONFLICT,
        _ => StatusCode::BAD_GATEWAY,
    }
}

fn fail(error: PortError) -> Response {
    (status_for(error.code), Json(error)).into_response()
}

/// Adapter/MCP errors sanitized by code; client validation messages stay useful.
fn fail_adapter(error: PortError) -> Response {
    match error.code {
        ErrorCode::InvalidInput | ErrorCode::NotFound | ErrorCode::Conflict => fail(error),
        code => fail(PortError::new(code, safe_error_message(code))),
    }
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

impl CoreState {
    /// Реальная adapter discovery: detect + listSessions для каждого
    /// operator binding. Ничего не создаёт по caller-supplied ref.
    ///
    /// Каждый binding авторизуется согласованным policy snapshot (binding +
    /// покрывающий grant + expiry + generation под одним lock). Snapshot
    /// перепроверяется после каждого await, а записи в Registry и публикация
    /// `discovered` выполняются под тем же config lock: отозванный/истёкший
    /// discovery не оставляет новых сессий.
    pub async fn discover_r7(&self) -> Result<(), PortError> {
        let _guard = self.r7_discovery_lock.lock().await;
        self.discover_r7_locked().await
    }

    /// Explicit bounded refresh (no auto-connect): runs the same single-flight
    /// discovery as startup and returns only freshly discovered remote engines
    /// for already-online hosts. Offline hosts are skipped, never connected.
    pub async fn refresh_r7_authorized(&self) -> Result<Value, PortError> {
        let _guard = self.r7_discovery_lock.lock().await;
        self.discover_r7_locked().await?;
        let discovered = self.r7.lock().expect("r7 state").discovered_snapshot();
        let host_bindings = {
            let config = self.r8b.config_snapshot();
            config
                .bindings
                .iter()
                .map(|binding| {
                    (
                        binding.watch_binding.manifest.clone(),
                        binding.host_id.clone(),
                    )
                })
                .collect::<Vec<_>>()
        };
        let remote = discovered
            .into_iter()
            .filter_map(|engine| {
                CoreState::r8b_binding_for_manifest(&engine.binding.manifest)?;
                let host_id = host_bindings
                    .iter()
                    .find(|(manifest, _)| manifest == &engine.binding.manifest)
                    .map(|(_, host_id)| host_id.clone());
                Some(json!({
                    "remote_host_id": host_id,
                    "environment_id": engine.binding.environment_id,
                    "engine_id": engine.binding.engine_id,
                    "installation_id": engine.binding.installation_id,
                    "status": "available",
                    "capabilities": engine.capabilities,
                    "sessions": engine.sessions,
                    "truncated": engine.truncated,
                    "reason": engine.reason,
                    "native_live": "NOT_VERIFIED"
                }))
            })
            .collect::<Vec<_>>();
        Ok(json!(remote))
    }

    async fn discover_r7_locked(&self) -> Result<(), PortError> {
        let (bindings, environments, generation) = {
            let config = self.r7_config.lock().expect("r7 config");
            (
                config
                    .bindings
                    .iter()
                    .chain(config.remote_bindings.iter())
                    .cloned()
                    .collect::<Vec<_>>(),
                config.environments.clone(),
                config.generation,
            )
        };
        let mut staged = Vec::new();
        let mut unavailable: Vec<(Option<PolicySnapshot>, UnavailableEngine)> = Vec::new();
        for binding in bindings {
            // Policy generation обязана совпадать со снимком инвентаря: замена
            // binding/grant до запуска адаптера не должна запускать старый manifest.
            if policy_generation(self) != generation {
                return Err(PortError::permission_required(
                    "policy discovery изменился до запуска адаптера; binding отклонён",
                ));
            }
            let is_remote = CoreState::r8b_binding_for_manifest(&binding.manifest).is_some();
            if is_remote && self.r8b_ensure_binding_online(&binding).is_err() {
                // Offline remote hosts are omitted from discovery instead of
                // failing local discovery; remote tasks recheck online state.
                continue;
            }
            let snapshot = match binding_snapshot(self, &binding, "session.read") {
                Ok(snapshot) => snapshot,
                Err(BindingSnapshotError::Denied(error)) => {
                    // Отказ по правам для одной установки не запускает процесс
                    // и не срывает discovery остальных установок: установка
                    // публикуется как unavailable без сессий.
                    unavailable.push((
                        None,
                        UnavailableEngine {
                            binding,
                            code: error.code,
                            message: safe_error_message(error.code).to_string(),
                        },
                    ));
                    continue;
                }
                Err(BindingSnapshotError::Changed(error)) => return Err(error),
            };
            if snapshot.generation != generation || !snapshot_valid(self, &snapshot) {
                return Err(PortError::permission_required(
                    "discovery binding/grant устарел до запуска адаптера",
                ));
            }
            let binding = snapshot.binding.clone();
            let mut adapter = match self.start_adapter_for_binding(&binding).await {
                Ok(adapter) => adapter,
                Err(error) => {
                    unavailable.push((
                        Some(snapshot.clone()),
                        UnavailableEngine {
                            binding,
                            code: error.code,
                            message: safe_error_message(error.code).to_string(),
                        },
                    ));
                    continue;
                }
            };
            // Запуск адаптера — await: policy могла измениться между стартом
            // процесса и detect.
            if !snapshot_valid(self, &snapshot) {
                adapter.shutdown().await;
                return Err(PortError::permission_required(
                    "grant/policy discovery истёк после запуска адаптера; detect не выполняется",
                ));
            }
            let capabilities = match adapter.detect(binding.environment_id.clone()).await {
                Ok(capabilities) => capabilities,
                Err(error) => {
                    adapter.shutdown().await;
                    unavailable.push((
                        Some(snapshot.clone()),
                        UnavailableEngine {
                            binding,
                            code: error.code,
                            message: safe_error_message(error.code).to_string(),
                        },
                    ));
                    continue;
                }
            };
            if !snapshot_valid(self, &snapshot) {
                adapter.shutdown().await;
                return Err(PortError::permission_required(
                    "grant/policy discovery истёк после detect",
                ));
            }
            adapter = adapter.with_policy(
                CapabilitySet::from(capabilities.clone()),
                GrantStore::from([snapshot.grant.clone()]),
            );
            let sessions = match adapter.list_sessions(binding.environment_id.clone()).await {
                Ok(value) => match parse_discovered_sessions(&value, &binding) {
                    Ok(parsed) => parsed,
                    Err(()) => {
                        adapter.shutdown().await;
                        unavailable.push((
                            Some(snapshot.clone()),
                            UnavailableEngine {
                                binding,
                                code: ErrorCode::EngineError,
                                message: "discovery вернул некорректную или чужую сессию"
                                    .to_string(),
                            },
                        ));
                        continue;
                    }
                },
                Err(error) => {
                    adapter.shutdown().await;
                    unavailable.push((
                        Some(snapshot.clone()),
                        UnavailableEngine {
                            binding,
                            code: error.code,
                            message: safe_error_message(error.code).to_string(),
                        },
                    ));
                    continue;
                }
            };
            if !snapshot_valid(self, &snapshot) {
                adapter.shutdown().await;
                return Err(PortError::permission_required(
                    "grant/policy discovery истёк во время listSessions",
                ));
            }
            adapter.shutdown().await;
            if !snapshot_valid(self, &snapshot) {
                return Err(PortError::permission_required(
                    "grant/policy discovery истёк во время shutdown; результат отброшен",
                ));
            }
            staged.push((snapshot, capabilities, sessions));
        }
        // Фиксация: registry и r7 state под одним config lock, expiry
        // проверяется в момент записи, поэтому revoke/expiry не оставляют
        // неавторизованных строк.
        let registry = self.registry_handle();
        let registry = registry.lock().expect("registry");
        let mut r7 = self.r7.lock().expect("r7 state");
        let config = self.r7_config.lock().expect("r7 config");
        let now = SystemTime::now();
        let unavailable_still_valid = unavailable.iter().all(|(snapshot, engine)| match snapshot {
            Some(snapshot) => snapshot_valid_locked(&config, snapshot, now),
            // Denied entry: policy must not have changed since the inventory
            // snapshot and the exact binding must still exist (still denied or
            // no longer present are both fail-closed).
            None => {
                config.generation == generation
                    && config
                        .bindings
                        .iter()
                        .chain(config.remote_bindings.iter())
                        .any(|binding| same_binding(binding, &engine.binding))
            }
        });
        if !discovery_commit_valid(&config, generation, &staged, now) || !unavailable_still_valid {
            return Err(PortError::permission_required(
                "grant/binding/policy discovery истёк до записи; сессии не сохранены",
            ));
        }
        // Discovery, где ни одна установка не была допущена (все отказаны
        // по правам), не должен считаться успешным: отчёт остаётся fail-closed.
        if staged.is_empty()
            && !unavailable.is_empty()
            && unavailable.iter().all(|(snapshot, _)| snapshot.is_none())
        {
            return Err(PortError::permission_required(
                "discovery: ни один binding не имеет действующего grant session.read",
            ));
        }
        for environment in &environments {
            registry
                .upsert_environment(environment)
                .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?;
        }
        for (_, _, parsed) in &staged {
            for session in &parsed.sessions {
                registry
                    .upsert_session(session, "discovered")
                    .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?;
            }
        }
        r7.discovered = staged
            .into_iter()
            .map(|(snapshot, capabilities, parsed)| DiscoveredEngine {
                binding: snapshot.binding,
                capabilities,
                sessions: parsed.sessions,
                session_transports: parsed.session_transports,
                truncated: parsed.truncated,
                reason: parsed.reason,
            })
            .collect();
        r7.unavailable = unavailable.into_iter().map(|(_, engine)| engine).collect();
        drop(config);
        Ok(())
    }

    /// Восстанавливает только задачи мёртвых владельцев; живые Core не трогает.
    pub fn recover_r7_tasks(&self) -> Result<usize, PortError> {
        self.recover_r7_tasks_impl(false)
    }

    /// Вызывается до первого Task текущего процесса: pid, совпавший с current,
    /// означает переиспользованный PID предыдущего Core, а не живого владельца.
    pub fn recover_r7_tasks_at_startup(&self) -> Result<usize, PortError> {
        self.recover_r7_tasks_impl(true)
    }

    fn recover_r7_tasks_impl(&self, startup: bool) -> Result<usize, PortError> {
        let registry = self.registry_handle();
        let registry = registry.lock().expect("registry");
        let current = std::process::id() as i64;
        let mut recovered = 0;
        let incomplete = registry
            .list_incomplete_r7_tasks()
            .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?;
        for (task_id, owner_pid, owner_start) in incomplete {
            if startup && owner_pid == current {
                // PID переиспользован после прошлого Core; текущая Task ещё не создана.
            } else {
                let same_process = owner_pid == current
                    && (owner_start == 0 || pid_start(owner_pid) == Some(owner_start));
                let reused_pid = owner_start != 0 && pid_start(owner_pid) != Some(owner_start);
                if same_process || (pid_alive(owner_pid) && !reused_pid) {
                    continue;
                }
            }
            if registry
                .transition_r7_task(
                    &task_id,
                    &["accepted", "working", "waiting"],
                    TASK_DISCONNECTED,
                    None,
                    Some("DISCONNECTED"),
                    Some("Core process, владевший Task, завершился"),
                    false,
                )
                .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?
            {
                recovered += 1;
            }
        }
        Ok(recovered)
    }
}

#[cfg(unix)]
pub(crate) fn pid_alive(pid: i64) -> bool {
    if pid <= 0 {
        return false;
    }
    if unsafe { libc::kill(pid as i32, 0) } == 0 {
        return true;
    }
    // EPERM означает, что процесс существует, но недоступен для signal 0.
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(unix)]
pub(crate) fn pid_start(pid: i64) -> Option<i64> {
    if pid <= 0 {
        return None;
    }
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = stat.rsplit_once(')')?.1;
    rest.split_whitespace().nth(19)?.parse().ok()
}

#[cfg(windows)]
pub(crate) fn pid_start(pid: i64) -> Option<i64> {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    if pid <= 0 {
        return None;
    }
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid as u32) };
    if handle.is_null() {
        return None;
    }
    let mut creation = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut exit = creation;
    let mut kernel = creation;
    let mut user = creation;
    let ok = unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) };
    unsafe { CloseHandle(handle) };
    (ok != 0)
        .then(|| (((creation.dwHighDateTime as u64) << 32) | creation.dwLowDateTime as u64) as i64)
}

#[cfg(windows)]
pub(crate) fn pid_alive(pid: i64) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    if pid <= 0 {
        return false;
    }
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid as u32) };
    if handle.is_null() {
        // Доступ запрещён => процесс существует, но защищён; не считаем мёртвым.
        return std::io::Error::last_os_error().raw_os_error() == Some(5);
    }
    let mut exit_code = 0u32;
    let ok = unsafe { GetExitCodeProcess(handle, &mut exit_code) };
    unsafe { CloseHandle(handle) };
    ok != 0 && exit_code == 259
}

/// Transport metadata in discovery is untrusted adapter input: only a single
/// explicit `web` transport is accepted for R7 send; `sdk`, unknown names,
/// duplicates, empty/non-array values and conflicting sessions fail closed.
fn parse_transport_binding(item: &Value) -> Result<Option<String>, ()> {
    let Some(transports) = item.get("transports") else {
        return Ok(None);
    };
    let Some(list) = transports.as_array() else {
        return Err(());
    };
    if list.is_empty() || list.len() > 4 {
        return Err(());
    }
    let mut names = std::collections::BTreeSet::new();
    for entry in list {
        let Some(name) = entry.as_str() else {
            return Err(());
        };
        if name != "web" {
            return Err(());
        }
        if name.is_empty() || !names.insert(name) {
            return Err(());
        }
    }
    // Only "web" is accepted above; a single web entry is the sole supported
    // send transport binding.
    Ok(Some("web".to_string()))
}

fn parse_discovered_sessions(
    value: &Value,
    binding: &WatchBinding,
) -> Result<DiscoveredSessions, ()> {
    let items = value.get("sessions").and_then(Value::as_array).ok_or(())?;
    let mut sessions = Vec::with_capacity(items.len());
    let mut session_transports = BTreeMap::new();
    for item in items {
        let session: SessionRef = serde_json::from_value(item.clone()).map_err(|_| ())?;
        session.validate().map_err(|_| ())?;
        if !session_matches_binding(&session, binding) {
            return Err(());
        }
        let key = session.identity_key();
        let transport = parse_transport_binding(item)?;
        if sessions
            .iter()
            .any(|existing: &SessionRef| existing.identity_key() == key)
        {
            // Duplicate identity requires consistent transport metadata when
            // the adapter publishes it; absent/conflicting metadata is
            // ambiguous and fails closed.
            let existing = session_transports.get(&key);
            match (existing, transport.as_deref()) {
                (Some(left), Some(right)) if left == right => continue,
                (None, None) => continue,
                _ => return Err(()),
            }
        }
        if let Some(transport) = transport {
            session_transports.insert(key, transport);
        }
        sessions.push(session);
    }
    let truncated = match value.get("truncated") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(_) => return Err(()),
    };
    let reason = match value.get("reason") {
        None | Some(Value::Null) => None,
        Some(Value::String(text))
            if !text.is_empty()
                && text.len() <= 64
                && text.chars().all(|symbol| {
                    symbol.is_ascii_lowercase()
                        || symbol.is_ascii_digit()
                        || symbol == '_'
                        || symbol == '-'
                }) =>
        {
            Some(text.clone())
        }
        Some(_) => return Err(()),
    };
    Ok(DiscoveredSessions {
        sessions,
        session_transports,
        truncated,
        reason: if truncated {
            Some(reason.unwrap_or_else(|| "adapter_truncated".to_string()))
        } else {
            None
        },
    })
}

async fn meta(State(state): State<CoreState>, headers: HeaderMap) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    Json(json!({
        "protocolVersion": "1",
        "apiVersion": R7_API_VERSION,
        "capabilities": [
            "environments","engines","projects","sessions","models:unsupported",
            "tasks","tasks.cancel:unsupported","events.scoped","tools","approvals",
            "questions","mcp.provision.fixture","engines.refresh"
        ],
        "nativeLive": "NOT_VERIFIED",
        "controller": "UNSUPPORTED",
        "bridge": "NOT_INSTALLED"
    }))
    .into_response()
}

async fn engines(State(state): State<CoreState>, headers: HeaderMap) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    Json(local_engines_payload(&state)).into_response()
}

fn local_engines_payload(state: &CoreState) -> Value {
    let (discovered, unavailable) = {
        let r7 = state.r7.lock().expect("r7 state");
        (r7.discovered.clone(), r7.unavailable.clone())
    };
    let mut items: Vec<Value> = discovered
        .iter()
        .filter(|engine| CoreState::r8b_binding_for_manifest(&engine.binding.manifest).is_none())
        .map(|engine| {
            json!({
                "environment_id": engine.binding.environment_id,
                "engine_id": engine.binding.engine_id,
                "installation_id": engine.binding.installation_id,
                "status": "available",
                "capabilities": engine.capabilities,
                "sessions": engine.sessions,
                "truncated": engine.truncated,
                "reason": engine.reason,
                "native_live": "NOT_VERIFIED"
            })
        })
        .collect();
    for engine in unavailable
        .iter()
        .filter(|engine| CoreState::r8b_binding_for_manifest(&engine.binding.manifest).is_none())
    {
        items.push(json!({
            "environment_id": engine.binding.environment_id,
            "engine_id": engine.binding.engine_id,
            "installation_id": engine.binding.installation_id,
            "status": "unavailable",
            "capabilities": [],
            "sessions": [],
            "error": {
                "code": serde_json::to_value(engine.code).unwrap_or(Value::Null),
                "message": engine.message,
            },
            "native_live": "NOT_VERIFIED"
        }));
    }
    json!({ "items": items, "source": "adapter-detect-listSessions" })
}

/// Bounded explicit refresh: same single-flight/policy contract as startup
/// discovery, but never connects an offline remote host. Grants and
/// generation are rechecked after the await; remote engines stay filtered
/// out of the local list and are returned per host by that host's route.
async fn refresh_engines(State(state): State<CoreState>, headers: HeaderMap) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let refreshed =
        match tokio::time::timeout(Duration::from_secs(120), state.refresh_r7_authorized()).await {
            Ok(result) => result,
            Err(_) => Err(PortError::new(
                ErrorCode::Timeout,
                "bounded R7 discovery refresh превысил 120s",
            )),
        };
    match refreshed {
        Ok(remote_engines) => Json(json!({
            "refreshed": true,
            "items": local_engines_payload(&state)["items"],
            "remote_engines": remote_engines,
            "source": "adapter-detect-listSessions",
            "auto_connect": false
        }))
        .into_response(),
        Err(error) => fail(error),
    }
}

async fn projects(State(state): State<CoreState>, headers: HeaderMap) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let discovered = state.r7.lock().expect("r7 state").discovered.clone();
    let mut projects: Vec<Value> = Vec::new();
    for engine in discovered {
        for session in engine.sessions {
            if let Some(project) = session.project_id {
                let item = json!({
                    "id": project,
                    "environment_id": session.installation.environment_id,
                    "installation_id": session.installation.installation_id,
                    "engine_id": session.installation.engine_id
                });
                if !projects.iter().any(|existing| existing == &item) {
                    projects.push(item);
                }
            }
        }
    }
    Json(json!({ "items": projects })).into_response()
}

async fn models(State(state): State<CoreState>, headers: HeaderMap) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    Json(json!({
        "supported": false,
        "items": [],
        "reason": "current engine adapters do not expose a verified model discovery contract",
        "status": "NOT_VERIFIED"
    }))
    .into_response()
}

async fn list_tools(State(state): State<CoreState>, headers: HeaderMap) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    Json(json!({
        "items": [echo_tool_descriptor()],
        "native_tools": "NOT_VERIFIED",
        "default": "deny"
    }))
    .into_response()
}

fn echo_tool_descriptor() -> Value {
    json!({
        "id": "echo",
        "protocol": "mcp-jsonrpc-2",
        "source": "harnessport-fixture",
        "description": "Echoes bounded text through the isolated tool protocol fixture",
        "inputSchema": {
            "type": "object",
            "properties": { "text": { "type": "string", "maxLength": MAX_TOOL_ARGUMENT } },
            "required": ["text"],
            "additionalProperties": false
        },
        "native": false
    })
}

#[derive(Deserialize)]
struct CreateTaskRequest {
    session_ref: SessionRef,
    request_id: String,
    text: String,
    #[serde(default)]
    model: Option<String>,
}

fn validate_token(field: &str, value: &str, max: usize) -> Result<(), PortError> {
    if value.is_empty() || value.len() > max {
        return Err(PortError::invalid_input(format!(
            "{field} должен быть непустым и не длиннее {max}"
        )));
    }
    if !value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':'))
    {
        return Err(PortError::invalid_input(format!(
            "{field} содержит недопустимые символы"
        )));
    }
    Ok(())
}

fn task_id_for(session: &SessionRef, request_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(session.identity_key().as_bytes());
    hasher.update(b"\0");
    hasher.update(request_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(R7_API_VERSION.as_bytes());
    hasher.update(b"\0task");
    format!("t7-{}", &hex(&hasher.finalize())[..32])
}

/// Извлекает подтверждённую discovery transport-привязку для точной сессии.
/// None — адаптер не публикует transport metadata (стандартный контракт).
/// Err — metadata отсутствует/неоднозначна или не является web: fail closed.
fn discovered_transport(
    discovered: &[DiscoveredEngine],
    binding: &WatchBinding,
    session: &SessionRef,
) -> Result<Option<String>, PortError> {
    let engine = discovered
        .iter()
        .find(|engine| same_binding(&engine.binding, binding));
    let Some(engine) = engine else {
        return Err(PortError::new(
            ErrorCode::NotFound,
            "discovery engine не найден; transport не подтверждён",
        ));
    };
    if !engine
        .sessions
        .iter()
        .any(|existing| existing.identity_key() == session.identity_key())
    {
        return Err(PortError::new(
            ErrorCode::NotFound,
            "сессия не найдена discovery; transport не подтверждён",
        ));
    }
    let key = session.identity_key();
    match engine.session_transports.get(&key) {
        Some(transport) if transport == "web" => Ok(Some("web".to_string())),
        Some(_) => Err(PortError::new(
            ErrorCode::Unsupported,
            "discovery transport не подтверждён как web; отправка отклонена",
        )),
        None if engine.session_transports.is_empty() => Ok(None),
        None => Err(PortError::new(
            ErrorCode::Unsupported,
            "transport сессии не подтверждён discovery; отправка отклонена",
        )),
    }
}

fn session_matches_binding(session: &SessionRef, binding: &WatchBinding) -> bool {
    session.installation.environment_id == binding.environment_id
        && session.installation.installation_id == binding.installation_id
        && session.installation.engine_id == binding.engine_id
}

fn session_scope(session: &SessionRef) -> GrantScope {
    GrantScope {
        environment_id: session.installation.environment_id.clone(),
        installation_id: Some(session.installation.installation_id.clone()),
        engine_id: Some(session.installation.engine_id.clone()),
        session_ref: Some(session.clone()),
        task_id: None,
    }
}

fn request_key(session: &SessionRef, request_id: &str) -> String {
    format!(
        "{}|{}|{}|{}",
        session.installation.environment_id,
        session.installation.installation_id,
        session.installation.engine_id,
        request_id
    )
}

fn payload_fingerprint(session: &SessionRef, text: &str, model: Option<&str>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(session.identity_key().as_bytes());
    hasher.update(b"\0");
    hasher.update((text.len() as u64).to_be_bytes());
    hasher.update(text.as_bytes());
    hasher.update(b"\0");
    hasher.update(model.unwrap_or("").as_bytes());
    hex(&hasher.finalize())
}

fn hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push_str(&format!("{byte:02x}"));
    }
    output
}

/// Согласованный снимок operator-policy: binding, покрывающий grant с его
/// expiry и generation читаются под одним lock конфигурации, поэтому их нельзя
/// скомбинировать из разных состояний policy.
#[derive(Debug, Clone)]
struct PolicySnapshot {
    generation: u64,
    binding: WatchBinding,
    grant: Grant,
}

fn same_binding(left: &WatchBinding, right: &WatchBinding) -> bool {
    left.manifest == right.manifest
        && left.environment_id == right.environment_id
        && left.installation_id == right.installation_id
        && left.engine_id == right.engine_id
}

/// Один снимок: binding + покрывающий grant + expiry + generation.
fn policy_snapshot(
    state: &CoreState,
    permission: &str,
    scope: &GrantScope,
) -> Result<PolicySnapshot, PortError> {
    scope.validate()?;
    let now = SystemTime::now();
    let config = state.r7_config.lock().expect("r7 config");
    let Some(binding) = config
        .bindings
        .iter()
        .chain(config.remote_bindings.iter())
        .find(|binding| {
            binding.environment_id == scope.environment_id
                && scope
                    .installation_id
                    .as_ref()
                    .map(|value| value == &binding.installation_id)
                    .unwrap_or(true)
                && scope
                    .engine_id
                    .as_ref()
                    .map(|value| value == &binding.engine_id)
                    .unwrap_or(true)
        })
        .cloned()
    else {
        return Err(PortError::unsupported(
            "operator binding для этой установки не сконфигурирован",
        ));
    };
    let Some(expires_at) = config
        .grants
        .expiry_for(permission, scope, now)
        .or_else(|| config.remote_grants.expiry_for(permission, scope, now))
    else {
        return Err(PortError::permission_required(format!(
            "нет действующего scoped grant {permission}"
        )));
    };
    Ok(PolicySnapshot {
        generation: config.generation,
        binding,
        grant: Grant {
            id: format!(
                "r7-{permission}-{}",
                scope
                    .session_ref
                    .as_ref()
                    .map(|session| session.native_session_id.clone())
                    .unwrap_or_else(|| scope.environment_id.to_string())
            ),
            permission: permission.to_string(),
            scope: scope.clone(),
            expires_at,
        },
    })
}

/// Классификация отказа snapshot: denied (нет grant/истёк) не запускает
/// установку, но не отменяет discovery других; changed (binding заменён или
/// отсутствует в конфиге) запрещает публикацию всего inventory.
#[derive(Debug)]
enum BindingSnapshotError {
    Denied(PortError),
    Changed(PortError),
}

/// Snapshot для конкретной установки: под одним config lock выбирается
/// точный binding (environment+installation+engine+manifest), а grant сужается
/// до точной identity установки (environment+installation+engine). Broad
/// environment-scoped grant по-прежнему покрывает этот запрос через covers,
/// но чужой installation/engine не подставляется.
fn binding_snapshot(
    state: &CoreState,
    binding: &WatchBinding,
    permission: &str,
) -> Result<PolicySnapshot, BindingSnapshotError> {
    let scope = GrantScope {
        environment_id: binding.environment_id.clone(),
        installation_id: Some(binding.installation_id.clone()),
        engine_id: Some(binding.engine_id.clone()),
        session_ref: None,
        task_id: None,
    };
    if let Err(error) = scope.validate() {
        return Err(BindingSnapshotError::Changed(error));
    }
    let now = SystemTime::now();
    let config = state.r7_config.lock().expect("r7 config");
    let Some(exact) = config
        .bindings
        .iter()
        .chain(config.remote_bindings.iter())
        .find(|candidate| same_binding(candidate, binding))
        .cloned()
    else {
        return Err(BindingSnapshotError::Changed(
            PortError::permission_required(
                "discovery binding устарел/заменён; установка не запускалась",
            ),
        ));
    };
    let Some(expires_at) = config
        .grants
        .expiry_for(permission, &scope, now)
        .or_else(|| config.remote_grants.expiry_for(permission, &scope, now))
    else {
        return Err(BindingSnapshotError::Denied(
            PortError::permission_required(format!(
                "нет действующего scoped grant {permission} для установки {}",
                binding.installation_id
            )),
        ));
    };
    Ok(PolicySnapshot {
        generation: config.generation,
        binding: exact,
        grant: Grant {
            id: format!("r7-{permission}-{}", binding.installation_id),
            permission: permission.to_string(),
            scope,
            expires_at,
        },
    })
}

/// Проверка фиксации discovery под уже взятым config lock: generation снимка
/// инвентаря должна совпадать (в том числе для пустого inventory), а каждый
/// staged snapshot остаётся действительным в момент записи.
fn discovery_commit_valid(
    config: &R7Config,
    generation: u64,
    staged: &[(
        PolicySnapshot,
        Vec<harnessport_protocol::capability::Capability>,
        DiscoveredSessions,
    )],
    now: SystemTime,
) -> bool {
    config.generation == generation
        && staged
            .iter()
            .all(|(snapshot, ..)| snapshot_valid_locked(config, snapshot, now))
}

fn snapshot_valid_locked(config: &R7Config, snapshot: &PolicySnapshot, now: SystemTime) -> bool {
    snapshot.grant.expires_at > now
        && config.generation == snapshot.generation
        && config
            .bindings
            .iter()
            .chain(config.remote_bindings.iter())
            .any(|binding| same_binding(binding, &snapshot.binding))
        && (config
            .grants
            .allows(&snapshot.grant.permission, &snapshot.grant.scope, now)
            || config
                .remote_grants
                .allows(&snapshot.grant.permission, &snapshot.grant.scope, now))
}

fn grant_live(state: &CoreState, grant: &Grant) -> bool {
    grant.expires_at > SystemTime::now() && state.r7_grant_allows(&grant.permission, &grant.scope)
}

fn policy_generation(state: &CoreState) -> u64 {
    state.r7_config.lock().expect("r7 config").generation
}

/// Повторная проверка после await/IPC: expiry проверяется в момент вызова, а
/// generation гарантирует, что grant/binding не были заменены.
fn snapshot_valid(state: &CoreState, snapshot: &PolicySnapshot) -> bool {
    let now = SystemTime::now();
    let config = state.r7_config.lock().expect("r7 config");
    snapshot_valid_locked(&config, snapshot, now)
}

fn approval_scope(session: &SessionRef, task_id: Option<&String>) -> GrantScope {
    let mut scope = session_scope(session);
    scope.task_id = task_id.cloned();
    scope
}

fn task_scope(record: &TaskRecord) -> GrantScope {
    let mut scope = session_scope(&record.task.session_ref);
    scope.task_id = Some(record.task.task_id.clone());
    scope
}

fn append_task_event(state: &CoreState, record: &TaskRecord) {
    let event = EventEnvelope::new(
        record.task.session_ref.installation.environment_id.clone(),
        EventPayload::Task {
            task_id: record.task.task_id.clone(),
            state: record.state.clone(),
        },
    )
    .with_session(record.task.session_ref.clone())
    .with_task(record.task.task_id.clone());
    let _ = state.append_event(event);
}

async fn create_task(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Json(body): Json<CreateTaskRequest>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    if body.text.is_empty() || body.text.len() > MAX_TASK_TEXT {
        return fail(PortError::invalid_input(format!(
            "text должен быть непустым и не длиннее {MAX_TASK_TEXT} байт"
        )));
    }
    if let Err(error) = validate_token("request_id", &body.request_id, 128) {
        return fail_adapter(error);
    }
    if body.model.is_some() {
        return fail(PortError::unsupported(
            "выбор модели не подтверждён текущими адаптерами; используйте нативную модель сессии",
        ));
    }
    if let Err(error) = body.session_ref.validate() {
        return fail(PortError::new(
            ErrorCode::SessionNotFound,
            error.to_string(),
        ));
    }
    let snapshot = match policy_snapshot(&state, "session.send", &session_scope(&body.session_ref))
    {
        Ok(snapshot) => snapshot,
        Err(error) => return fail_adapter(error),
    };
    let binding = snapshot.binding.clone();
    if let Err(error) = state.r8b_ensure_binding_online(&binding) {
        return fail(error);
    }
    let discovered = state.r7.lock().expect("r7 state").discovered.clone();
    if !discovered.iter().any(|engine| {
        engine.binding.environment_id == binding.environment_id
            && engine.binding.installation_id == binding.installation_id
            && engine.binding.engine_id == binding.engine_id
            && engine
                .sessions
                .iter()
                .any(|session| session.identity_key() == body.session_ref.identity_key())
    }) {
        return fail(PortError::new(
            ErrorCode::NotFound,
            "сессия не найдена через adapter discovery; Task не создан",
        ));
    }
    let key = request_key(&body.session_ref, &body.request_id);
    let fingerprint = payload_fingerprint(&body.session_ref, &body.text, None);
    let registry = state.registry_handle();
    {
        let registry = registry.lock().expect("registry");
        match registry.get_r7_task_by_request(&key) {
            Ok(Some(existing)) => {
                let stored = registry.r7_task_fingerprint(&key).ok().flatten();
                if existing.task.session_ref.identity_key() != body.session_ref.identity_key()
                    || stored.as_deref() != Some(fingerprint.as_str())
                {
                    return fail(PortError::new(
                        ErrorCode::Conflict,
                        "request_id уже использован с другим SessionRef/payload",
                    ));
                }
                if !state.r7_grant_allows("task.read", &task_scope(&existing)) {
                    return fail(PortError::permission_required(
                        "нет task.read для сохранённого результата",
                    ));
                }
                return (StatusCode::OK, Json(existing)).into_response();
            }
            Ok(None) => {}
            Err(error) => return fail(PortError::new(ErrorCode::EngineError, error.to_string())),
        }
    }

    let now = now_rfc3339();
    let record = TaskRecord {
        task: TaskRef::new(
            task_id_for(&body.session_ref, &body.request_id),
            body.request_id.clone(),
            body.session_ref.clone(),
        ),
        state: TASK_ACCEPTED.to_string(),
        result: None,
        error_code: None,
        error_message: None,
        cancel_requested: false,
        created_at: now.clone(),
        updated_at: now,
    };
    let created = {
        let registry = registry.lock().expect("registry");
        match registry.create_r7_task_atomic(
            &record,
            &key,
            &fingerprint,
            std::process::id() as i64,
            pid_start(std::process::id() as i64).unwrap_or(0),
        ) {
            Ok(created) => created,
            Err(error) => {
                return fail(PortError::new(ErrorCode::EngineError, error.to_string()));
            }
        }
    };
    if !created {
        let registry = registry.lock().expect("registry");
        match registry.get_r7_task_by_request(&key) {
            Ok(Some(existing)) => {
                let stored = registry.r7_task_fingerprint(&key).ok().flatten();
                if stored.as_deref() != Some(fingerprint.as_str()) {
                    return fail(PortError::new(
                        ErrorCode::Conflict,
                        "request_id уже использован с другим payload",
                    ));
                }
                if !state.r7_grant_allows("task.read", &task_scope(&existing)) {
                    return fail(PortError::permission_required(
                        "нет task.read для сохранённого результата",
                    ));
                }
                return (StatusCode::OK, Json(existing)).into_response();
            }
            _ => return fail(PortError::new(ErrorCode::Conflict, "Task уже создан")),
        }
    }
    append_task_event(&state, &record);

    let task_ref = record.task.clone();
    let session_for_send = body.session_ref.clone();
    let text_for_send = body.text.clone();
    let request_for_send = body.request_id.clone();
    let state_for_operation = state.clone();
    let snapshot_for_operation = snapshot.clone();
    let binding_for_operation = binding.clone();
    let registry_for_operation = registry.clone();
    let fallback_snapshot = snapshot.clone();
    let fallback_state = state.clone();
    let fallback_registry = registry.clone();
    let fallback_task = record.task.clone();
    let fallback_session = body.session_ref.clone();
    let fallback_text = body.text.clone();
    let fallback_request = body.request_id.clone();
    let fallback_binding = binding.clone();
    // Сразу после durable accepted спавним операцию, которой владеет задача, а
    // не HTTP-handler: обрыв клиента на slow initialize/detect больше не
    // отменяет старт, отправку, reconcile или durable finish. Ниже worker
    // ограничивает initialize/detect, перепроверяет policy перед dispatch,
    // ставит fence, честно различает pre-dispatch failed и post-dispatch
    // unknown и всегда завершает Task терминальным состоянием.
    let send_started = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let send_started_for_task = Arc::clone(&send_started);
    let operation = tokio::spawn(async move {
        let task_state = TaskWorker {
            state: state_for_operation,
            registry: registry_for_operation,
            task_ref,
            session: session_for_send,
            text: text_for_send,
            request_id: request_for_send,
            binding: binding_for_operation,
            snapshot: snapshot_for_operation,
            send_started: send_started_for_task,
        };
        let task_state = Arc::new(task_state);
        let worker_state = Arc::clone(&task_state);
        let result = std::panic::AssertUnwindSafe(worker_state.run())
            .catch_unwind()
            .await;
        match result {
            Ok(response) => response,
            Err(_) => task_state.abort_finish().await,
        }
    });
    match operation.await {
        Ok(response) => response,
        Err(join_error) => {
            // Join error допустим только при панике/отмене самой задачи;
            // handler остаётся жив, поэтому завершаем Task по durable факту.
            let helper = TaskWorker {
                state: fallback_state,
                registry: fallback_registry,
                task_ref: fallback_task,
                session: fallback_session,
                text: fallback_text,
                request_id: fallback_request,
                binding: fallback_binding,
                snapshot: fallback_snapshot,
                send_started: Arc::clone(&send_started),
            };
            let _ = join_error;
            helper.abort_finish().await
        }
    }
}

/// Fence/handoff для owned worker: `send_started` выставляется до вызова
/// adapter.send_message (включая dispatch gate), поэтому panic после этой
/// точки не может объявить unknown-исход failed.
struct TaskWorker {
    state: CoreState,
    registry: Arc<Mutex<Registry>>,
    task_ref: TaskRef,
    session: SessionRef,
    text: String,
    request_id: String,
    binding: WatchBinding,
    snapshot: PolicySnapshot,
    send_started: Arc<std::sync::atomic::AtomicBool>,
}

impl TaskWorker {
    async fn shutdown_bounded(mut adapter: ProcessAdapter) {
        let _ = tokio::time::timeout(Duration::from_secs(2), adapter.shutdown()).await;
    }

    /// Pre-dispatch отказ: Task уже принят, но send доказанно не начат.
    async fn fail_pre_dispatch(
        &self,
        adapter: Option<ProcessAdapter>,
        error: PortError,
        http_status: StatusCode,
    ) -> Response {
        if let Some(adapter) = adapter {
            Self::shutdown_bounded(adapter).await;
        }
        let expected = current_running_state(&self.state, &self.task_ref);
        match finish_task(
            &self.state,
            &self.task_ref,
            TASK_FAILED,
            None,
            Some(&error),
            Some((expected, "pre-dispatch")),
        ) {
            Ok(record) => (http_status, Json(record)).into_response(),
            Err(error) => fail(error),
        }
    }

    async fn abort_finish(&self) -> Response {
        // Паника/join error: если send_started=false, отправка доказанно не
        // начиналась (включая остаток initialize/detect), иначе исход unknown.
        let state_name = if self.send_started.load(std::sync::atomic::Ordering::SeqCst) {
            TASK_UNKNOWN
        } else {
            TASK_FAILED
        };
        let error = PortError::new(
            ErrorCode::EngineError,
            if state_name == TASK_FAILED {
                "task worker завершился аварийно до dispatch"
            } else {
                "task worker завершился аварийно после возможного dispatch; исход неизвестен"
            },
        );
        let expected = current_running_state(&self.state, &self.task_ref);
        match finish_task(
            &self.state,
            &self.task_ref,
            state_name,
            None,
            Some(&error),
            Some((expected, "abort")),
        ) {
            Ok(record) => (StatusCode::BAD_GATEWAY, Json(record)).into_response(),
            Err(error) => fail(error),
        }
    }

    async fn run(self: Arc<Self>) -> Response {
        // 1. Bounded initialize/start. Клиент может уйти, но эта задача
        // продолжает владеть процессом и durable Task.
        let adapter = match tokio::time::timeout(
            Duration::from_secs(10),
            self.state.start_adapter_for_binding(&self.binding),
        )
        .await
        {
            Ok(Ok(adapter)) => adapter,
            Ok(Err(error)) => {
                return self
                    .fail_pre_dispatch(None, error, StatusCode::BAD_GATEWAY)
                    .await;
            }
            Err(_) => {
                let error = PortError::new(
                    ErrorCode::Timeout,
                    "initialize адаптера превысил bounded deadline",
                );
                return self
                    .fail_pre_dispatch(None, error, StatusCode::BAD_GATEWAY)
                    .await;
            }
        };
        // 2. Bounded detect. Ошибка/таймаут — доказанный pre-dispatch отказ.
        let mut adapter = adapter;
        let capabilities = match tokio::time::timeout(
            Duration::from_secs(10),
            adapter.detect(self.binding.environment_id.clone()),
        )
        .await
        {
            Ok(Ok(capabilities)) => capabilities,
            Ok(Err(error)) => {
                return self
                    .fail_pre_dispatch(Some(adapter), error, StatusCode::BAD_GATEWAY)
                    .await;
            }
            Err(_) => {
                let error = PortError::new(
                    ErrorCode::Timeout,
                    "detect адаптера превысил bounded deadline",
                );
                return self
                    .fail_pre_dispatch(Some(adapter), error, StatusCode::BAD_GATEWAY)
                    .await;
            }
        };
        // 3. Свежая policy-проверка ДО перевода в working и dispatch:
        // отозванный/истёкший grant или заменённый binding не запускают send.
        if !snapshot_valid(&self.state, &self.snapshot) {
            let error = PortError::permission_required(
                "grant/binding/policy истёк после detect; отправка не начиналась",
            );
            return self
                .fail_pre_dispatch(Some(adapter), error, StatusCode::FORBIDDEN)
                .await;
        }
        let fresh_snapshot =
            match policy_snapshot(&self.state, "session.send", &session_scope(&self.session)) {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    return self
                        .fail_pre_dispatch(Some(adapter), error, StatusCode::FORBIDDEN)
                        .await;
                }
            };
        if !same_binding(&fresh_snapshot.binding, &self.binding)
            || fresh_snapshot.generation != self.snapshot.generation
        {
            let error = PortError::permission_required(
                "binding/policy заменён после detect; отправка не начиналась",
            );
            return self
                .fail_pre_dispatch(Some(adapter), error, StatusCode::FORBIDDEN)
                .await;
        }
        if !capabilities
            .iter()
            .any(|capability| capability.name == "session.send" && capability.supported)
        {
            let error = PortError::unsupported("адаптер не заявил session.send");
            return self
                .fail_pre_dispatch(Some(adapter), error, StatusCode::NOT_IMPLEMENTED)
                .await;
        }
        // 4. Trusted transport binding из текущего discovery: только явный
        // web/None. Unknown/contradictory/ambiguous transport — fail closed до
        // durable dispatch и без запуска нативного send.
        let transport = {
            let discovered = self.state.r7.lock().expect("r7 state").discovered.clone();
            match discovered_transport(&discovered, &self.binding, &self.session) {
                Ok(transport) => transport,
                Err(error) => {
                    return self
                        .fail_pre_dispatch(Some(adapter), error, StatusCode::BAD_GATEWAY)
                        .await;
                }
            }
        };
        // 5. accepted -> working (durable claim шага) с event.
        let claimed = {
            let registry = self.registry.lock().expect("registry");
            registry.transition_r7_task(
                &self.task_ref.task_id,
                &[TASK_ACCEPTED],
                TASK_WORKING,
                None,
                None,
                None,
                false,
            )
        };
        match claimed {
            Ok(true) => {}
            Ok(false) => {
                Self::shutdown_bounded(adapter).await;
                let existing = {
                    let registry = self.registry.lock().expect("registry");
                    registry.get_r7_task(&self.task_ref.task_id).ok().flatten()
                };
                return match existing {
                    Some(existing)
                        if self
                            .state
                            .r7_grant_allows("task.read", &task_scope(&existing)) =>
                    {
                        (StatusCode::OK, Json(existing)).into_response()
                    }
                    Some(_) => fail(PortError::permission_required(
                        "нет task.read для сохранённого результата",
                    )),
                    None => fail(PortError::new(ErrorCode::Conflict, "Task уже выполняется")),
                };
            }
            Err(error) => {
                Self::shutdown_bounded(adapter).await;
                return fail(PortError::new(ErrorCode::EngineError, error.to_string()));
            }
        }
        let working_record = TaskRecord {
            task: self.task_ref.clone(),
            state: TASK_WORKING.to_string(),
            result: None,
            error_code: None,
            error_message: None,
            cancel_requested: false,
            created_at: String::new(),
            updated_at: String::new(),
        };
        append_task_event(&self.state, &working_record);

        // 6. Финальная fence-перепроверка непосредственно перед dispatch: клон
        // старого grant недостаточен после revocation. Adapter получает свежий
        // grant и dispatch gate, который выполняется ещё раз внутри owned
        // send-задачи до mark_dispatched/IPC.
        let gate_snapshot = fresh_snapshot.clone();
        if !grant_live(&self.state, &fresh_snapshot.grant)
            || !snapshot_valid(&self.state, &gate_snapshot)
        {
            let error = PortError::permission_required(
                "grant/policy отозван sebelum dispatch; отправка не начиналась",
            );
            return self
                .fail_pre_dispatch(Some(adapter), error, StatusCode::FORBIDDEN)
                .await;
        }
        let state_for_gate = self.state.clone();
        let binding_for_gate = self.binding.clone();
        let session_for_gate = self.session.clone();
        let generation_for_gate = fresh_snapshot.generation;
        let dispatch_gate = Arc::new(move || -> Result<(), PortError> {
            let now = SystemTime::now();
            let config = state_for_gate.r7_config.lock().expect("r7 config");
            let exact_binding = config
                .bindings
                .iter()
                .chain(config.remote_bindings.iter())
                .any(|candidate| same_binding(candidate, &binding_for_gate));
            let scope = session_scope(&session_for_gate);
            let live = config.grants.allows("session.send", &scope, now)
                || config.remote_grants.allows("session.send", &scope, now);
            if config.generation == generation_for_gate && exact_binding && live {
                Ok(())
            } else {
                Err(PortError::permission_required(DISPATCH_GATE_DENIED_MESSAGE))
            }
        });
        adapter = adapter
            .with_policy(
                CapabilitySet::from([harnessport_protocol::capability::Capability::supported(
                    "session.send",
                )]),
                GrantStore::from([fresh_snapshot.grant.clone()]),
            )
            .with_dispatch_gate(move || dispatch_gate());
        self.send_started
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let sent = tokio::time::timeout(
            Duration::from_secs(15),
            adapter.send_message_with_transport(
                self.session.clone(),
                self.text.clone(),
                self.request_id.clone(),
                transport,
            ),
        )
        .await;
        let sent = match sent {
            Ok(result) => result,
            Err(_) => {
                let error = PortError::new(
                    ErrorCode::Timeout,
                    "sendMessage превысил bounded deadline; исход неизвестен",
                );
                let response = match finish_task(
                    &self.state,
                    &self.task_ref,
                    TASK_UNKNOWN,
                    None,
                    Some(&error),
                    None,
                ) {
                    Ok(record) => (StatusCode::GATEWAY_TIMEOUT, Json(record)).into_response(),
                    Err(error) => fail(error),
                };
                Self::shutdown_bounded(adapter).await;
                return response;
            }
        };
        if !snapshot_valid(&self.state, &self.snapshot)
            || !grant_live(&self.state, &fresh_snapshot.grant)
        {
            let error = PortError::permission_required(
                "grant/binding/policy истёк во время send; исход не выдан как успех",
            );
            let _ = finish_task(
                &self.state,
                &self.task_ref,
                TASK_UNKNOWN,
                None,
                Some(&error),
                None,
            );
            Self::shutdown_bounded(adapter).await;
            return fail_adapter(error);
        }
        match sent {
            Ok(value) => {
                let safe = sanitize_send_result(&value, &self.request_id);
                if validate_send_correlation(&self.session, &self.request_id, &value).is_err() {
                    let error = PortError::new(
                        ErrorCode::NotVerified,
                        "адаптер не подтвердил полную correlation request/SessionRef",
                    );
                    let response = match finish_task(
                        &self.state,
                        &self.task_ref,
                        TASK_UNKNOWN,
                        None,
                        Some(&error),
                        None,
                    ) {
                        Ok(record) => (StatusCode::BAD_GATEWAY, Json(record)).into_response(),
                        Err(error) => fail(error),
                    };
                    Self::shutdown_bounded(adapter).await;
                    return response;
                }
                let terminal = terminal_state(&value);
                match terminal {
                    Some(TASK_COMPLETED) | Some(TASK_CANCELED) => {
                        let state_name = terminal.unwrap_or(TASK_COMPLETED);
                        let response = match finish_task(
                            &self.state,
                            &self.task_ref,
                            state_name,
                            Some(&safe),
                            None,
                            None,
                        ) {
                            Ok(record) => (StatusCode::ACCEPTED, Json(record)).into_response(),
                            Err(error) => fail(error),
                        };
                        Self::shutdown_bounded(adapter).await;
                        response
                    }
                    Some(TASK_FAILED) => {
                        let error =
                            PortError::new(ErrorCode::EngineError, "адаптер сообщил failed");
                        let response = match finish_task(
                            &self.state,
                            &self.task_ref,
                            TASK_FAILED,
                            None,
                            Some(&error),
                            None,
                        ) {
                            Ok(record) => (StatusCode::BAD_GATEWAY, Json(record)).into_response(),
                            Err(error) => fail(error),
                        };
                        Self::shutdown_bounded(adapter).await;
                        response
                    }
                    _ => {
                        let error = PortError::new(
                            ErrorCode::NotVerified,
                            "adapter accepted-only: нет подтверждённого completion path",
                        );
                        let response = match finish_task(
                            &self.state,
                            &self.task_ref,
                            TASK_UNKNOWN,
                            None,
                            Some(&error),
                            None,
                        ) {
                            Ok(record) => (StatusCode::ACCEPTED, Json(record)).into_response(),
                            Err(error) => fail(error),
                        };
                        Self::shutdown_bounded(adapter).await;
                        response
                    }
                }
            }
            Err(error) => {
                let pre_dispatch_denied = error.code == ErrorCode::PermissionRequired
                    && error.message == DISPATCH_GATE_DENIED_MESSAGE;
                if pre_dispatch_denied {
                    // Gate отказал до mark_dispatched/IPC: отправка доказанно
                    // не начиналась. Task переводится из working в failed;
                    // ProcessAdapter уже освободил pending бронь.
                    let response = match finish_task(
                        &self.state,
                        &self.task_ref,
                        TASK_FAILED,
                        None,
                        Some(&error),
                        Some((TASK_WORKING, "dispatch gate")),
                    ) {
                        Ok(record) => (StatusCode::FORBIDDEN, Json(record)).into_response(),
                        Err(error) => fail(error),
                    };
                    Self::shutdown_bounded(adapter).await;
                    response
                } else {
                    let state_name = match error.code {
                        ErrorCode::Disconnected => TASK_DISCONNECTED,
                        _ => TASK_UNKNOWN,
                    };
                    let response = match finish_task(
                        &self.state,
                        &self.task_ref,
                        state_name,
                        None,
                        Some(&error),
                        None,
                    ) {
                        Ok(record) => (status_for(error.code), Json(record)).into_response(),
                        Err(error) => fail(error),
                    };
                    Self::shutdown_bounded(adapter).await;
                    response
                }
            }
        }
    }
}

fn current_running_state(state: &CoreState, task: &TaskRef) -> &'static str {
    let registry = state.registry_handle();
    let registry = registry.lock().expect("registry");
    match registry.get_r7_task(&task.task_id).ok().flatten() {
        Some(record) if record.state == TASK_ACCEPTED => TASK_ACCEPTED,
        _ => TASK_WORKING,
    }
}

fn validate_send_correlation(
    requested: &SessionRef,
    request_id: &str,
    value: &Value,
) -> Result<(), PortError> {
    if value.get("requestId").and_then(Value::as_str) != Some(request_id)
        || value.get("accepted").and_then(Value::as_bool) != Some(true)
    {
        return Err(PortError::new(
            ErrorCode::NotVerified,
            "adapter response: requestId/accepted:true не подтверждены",
        ));
    }
    let Some(returned) = value
        .get("session_ref")
        .cloned()
        .and_then(|item| serde_json::from_value::<SessionRef>(item).ok())
    else {
        return Err(PortError::new(
            ErrorCode::NotVerified,
            "adapter response: отсутствует полный SessionRef",
        ));
    };
    if &returned != requested || returned.validate().is_err() {
        return Err(PortError::new(
            ErrorCode::NotVerified,
            "adapter response: foreign/malformed SessionRef",
        ));
    }
    Ok(())
}

fn terminal_state(value: &Value) -> Option<&'static str> {
    match value.get("status").and_then(Value::as_str) {
        Some("completed" | "succeeded") => Some(TASK_COMPLETED),
        Some("failed" | "error") => Some(TASK_FAILED),
        Some("canceled" | "cancelled") => Some(TASK_CANCELED),
        _ => None,
    }
}

fn sanitize_send_result(value: &Value, request_id: &str) -> Value {
    let mut result = serde_json::Map::new();
    if let Some(accepted) = value.get("accepted").and_then(Value::as_bool) {
        result.insert("accepted".to_string(), Value::Bool(accepted));
    }
    if value.get("requestId").and_then(Value::as_str) == Some(request_id) {
        result.insert(
            "requestId".to_string(),
            Value::String(request_id.to_string()),
        );
    }
    if let Some(status) = value.get("status").and_then(Value::as_str) {
        if matches!(
            status,
            "accepted" | "working" | "completed" | "succeeded" | "failed" | "canceled"
        ) {
            result.insert("status".to_string(), Value::String(status.to_string()));
        }
    }
    if let Some(count) = value.get("sendCount").and_then(Value::as_u64) {
        if count <= 1_000_000 {
            result.insert("sendCount".to_string(), Value::from(count));
        }
    }
    Value::Object(result)
}

fn safe_error_message(code: ErrorCode) -> &'static str {
    match code {
        ErrorCode::PermissionRequired => "требуется scoped grant",
        ErrorCode::Unsupported => "операция не поддержана адаптером",
        ErrorCode::Timeout => "истёк deadline операции",
        ErrorCode::Disconnected => "адаптер отключён",
        ErrorCode::SessionNotFound => "нативная сессия не найдена",
        _ => "ошибка движка",
    }
}

fn finish_task(
    state: &CoreState,
    task: &TaskRef,
    state_name: &str,
    result: Option<&Value>,
    error: Option<&PortError>,
    expected: Option<(&str, &str)>,
) -> Result<TaskRecord, PortError> {
    let code = error.map(|error| {
        serde_json::to_value(error.code)
            .ok()
            .and_then(|value| value.as_str().map(ToString::to_string))
            .unwrap_or_else(|| "ENGINE_ERROR".to_string())
    });
    let message = error.map(|error| safe_error_message(error.code));
    let from: Vec<&str> = match expected {
        Some((from, _)) => vec![from],
        None => vec![TASK_WORKING],
    };
    let registry = state.registry_handle();
    let changed = {
        let registry = registry.lock().expect("registry");
        registry
            .transition_r7_task(
                &task.task_id,
                &from,
                state_name,
                result,
                code.as_deref(),
                message,
                false,
            )
            .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?
    };
    let record = {
        let registry = registry.lock().expect("registry");
        registry
            .get_r7_task(&task.task_id)
            .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?
            .ok_or_else(|| {
                PortError::new(ErrorCode::EngineError, "Task не найден после перехода")
            })?
    };
    if changed {
        append_task_event(state, &record);
    }
    Ok(record)
}

#[derive(Deserialize)]
struct HistoryRequest {
    session_ref: SessionRef,
}

async fn session_history(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Json(body): Json<HistoryRequest>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    if body.session_ref.validate().is_err() {
        return fail(PortError::new(
            ErrorCode::SessionNotFound,
            "session_ref невалиден",
        ));
    }
    let Some(binding) = state.r7_binding_for(&body.session_ref) else {
        return fail(PortError::unsupported(
            "operator binding не сконфигурирован",
        ));
    };
    let discovered = state.r7.lock().expect("r7 state").discovered.clone();
    if !discovered.iter().any(|engine| {
        engine.binding.environment_id == binding.environment_id
            && engine.binding.installation_id == binding.installation_id
            && engine.binding.engine_id == binding.engine_id
            && engine
                .sessions
                .iter()
                .any(|session| session.identity_key() == body.session_ref.identity_key())
    }) {
        return fail(PortError::new(
            ErrorCode::NotFound,
            "сессия не найдена discovery",
        ));
    }
    // История — отдельное явное право оператора, не выводится из broad
    // session.read; плюс отдельная capability history.read у адаптера.
    let snapshot = match policy_snapshot(&state, "history.read", &session_scope(&body.session_ref))
    {
        Ok(snapshot) => snapshot,
        // Владельцу нужно явное действие: выдать history.read grant. Сообщение
        // содержит только имя permission, без путей и данных адаптера.
        Err(error) if error.code == ErrorCode::PermissionRequired => return fail(error),
        Err(error) => return fail_adapter(error),
    };
    let grant = snapshot.grant.clone();
    let binding = snapshot.binding.clone();
    let mut adapter = match state.start_adapter_for_binding(&binding).await {
        Ok(adapter) => adapter,
        Err(error) => return fail_adapter(error),
    };
    let capabilities = match adapter.detect(binding.environment_id.clone()).await {
        Ok(capabilities) => capabilities,
        Err(error) => {
            adapter.shutdown().await;
            return fail_adapter(error);
        }
    };
    if !snapshot_valid(&state, &snapshot)
        || !capabilities
            .iter()
            .any(|capability| capability.name == "history.read" && capability.supported)
    {
        adapter.shutdown().await;
        return fail(PortError::unsupported(
            "history.read не подтверждён/истёк (list и history — разные capability)",
        ));
    }
    adapter = adapter.with_policy(
        CapabilitySet::from([harnessport_protocol::capability::Capability::supported(
            "history.read",
        )]),
        GrantStore::from([grant.clone()]),
    );
    let result = adapter.get_history(body.session_ref.clone()).await;
    adapter.shutdown().await;
    if !snapshot_valid(&state, &snapshot) {
        return fail(PortError::permission_required(
            "grant/binding/policy истёк во время history; результат не выдан",
        ));
    }
    let value = match result {
        Ok(value) => value,
        Err(error) => return fail_adapter(error),
    };
    let validated =
        match harnessport_protocol::history::validate_history_document(&value, &body.session_ref) {
            Ok(validated) => validated,
            Err(error) => return fail(error),
        };
    let projection = harnessport_protocol::history::project_history(&validated);
    let messages: Vec<Value> = projection
        .messages
        .iter()
        .map(|message| {
            json!({
                "message_id": message.message_id,
                "role": message.role,
                "text": message.text
            })
        })
        .collect();
    Json(json!({
        "schema": projection.schema,
        "session_ref": projection.session_ref,
        "source": projection.source,
        "messages": messages,
        "message_count": messages.len(),
        "truncated": projection.truncated,
        "persisted": false,
        "native": "NOT_VERIFIED"
    }))
    .into_response()
}

#[derive(Deserialize)]
struct AttachRequest {
    session_ref: SessionRef,
}

async fn attach_session(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Json(body): Json<AttachRequest>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let snapshot = match policy_snapshot(&state, "session.watch", &session_scope(&body.session_ref))
    {
        Ok(snapshot) => snapshot,
        Err(error) => return fail_adapter(error),
    };
    let binding = snapshot.binding.clone();
    if CoreState::r8b_binding_for_manifest(&binding.manifest).is_some() {
        return fail(PortError::new(
            ErrorCode::RemoteUnsupported,
            "remote MCP provisioning не поддержан в R8b",
        ));
    }
    let discovered = state.r7.lock().expect("r7 state").discovered.clone();
    if !discovered.iter().any(|engine| {
        engine.binding.environment_id == binding.environment_id
            && engine.binding.installation_id == binding.installation_id
            && engine.binding.engine_id == binding.engine_id
            && engine
                .sessions
                .iter()
                .any(|session| session.identity_key() == body.session_ref.identity_key())
    }) {
        return fail(PortError::new(
            ErrorCode::NotFound,
            "сессия не найдена discovery",
        ));
    }
    let grant = snapshot.grant.clone();
    // Слот резервируется до любого spawn; permit освобождается при любом выходе.
    let permit = match state.r7_attachment_slots.clone().try_acquire_owned() {
        Ok(permit) => permit,
        Err(_) => {
            return fail(PortError::new(
                ErrorCode::Busy,
                "лимит active attachments (8)",
            ));
        }
    };
    let mut adapter = match state.start_adapter_for_binding(&binding).await {
        Ok(adapter) => adapter,
        Err(error) => return fail_adapter(error),
    };
    let capabilities = match adapter.detect(binding.environment_id.clone()).await {
        Ok(capabilities) => capabilities,
        Err(error) => {
            adapter.shutdown().await;
            return fail_adapter(error);
        }
    };
    if !capabilities
        .iter()
        .any(|capability| capability.name == "session.attach" && capability.supported)
    {
        adapter.shutdown().await;
        return fail(PortError::unsupported("адаптер не заявил session.attach"));
    }
    if !snapshot_valid(&state, &snapshot) {
        adapter.shutdown().await;
        return fail(PortError::permission_required(
            "grant/binding/policy изменился во время attach setup",
        ));
    }
    adapter = adapter.with_policy(
        CapabilitySet::from([harnessport_protocol::capability::Capability::supported(
            "session.attach",
        )]),
        GrantStore::from([grant.clone()]),
    );
    let attached = match adapter
        .attach_session(body.session_ref.clone(), "observe")
        .await
    {
        Ok(value) => value,
        Err(error) => {
            adapter.shutdown().await;
            return fail_adapter(error);
        }
    };
    let Some(adapter_id) = attached
        .get("attachment_id")
        .and_then(Value::as_str)
        .map(ToString::to_string)
    else {
        adapter.shutdown().await;
        return fail(PortError::new(
            ErrorCode::EngineError,
            "attach без attachment_id",
        ));
    };
    if !snapshot_valid(&state, &snapshot) {
        let _ = adapter.detach_attachment(&adapter_id).await;
        adapter.shutdown().await;
        return fail(PortError::permission_required(
            "grant/binding/policy истёк во время attach",
        ));
    }
    let http_handle = format!(
        "http-att-{}-{}",
        std::process::id(),
        state
            .r7_attachment_counter
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    state.r7_attachments.lock().expect("attachments").insert(
        http_handle.clone(),
        AttachmentHandle {
            adapter: Arc::new(tokio::sync::Mutex::new(adapter)),
            session_ref: body.session_ref.clone(),
            expires_at: grant.expires_at,
            adapter_id: adapter_id.clone(),
            grant,
            generation: snapshot.generation,
            _permit: permit,
        },
    );
    let reaper_map = Arc::clone(&state.r7_attachments);
    let reaper_config = Arc::clone(&state.r7_config);
    let reaper_handle = http_handle.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(250)).await;
            let should_cleanup = {
                let map = reaper_map.lock().expect("attachments");
                match map.get(&reaper_handle) {
                    Some(handle) => {
                        handle.expires_at <= SystemTime::now()
                            || reaper_config.lock().expect("r7 config").generation
                                != handle.generation
                    }
                    None => break,
                }
            };
            if should_cleanup {
                let removed = reaper_map
                    .lock()
                    .expect("attachments")
                    .remove(&reaper_handle);
                if let Some(handle) = removed {
                    let mut adapter = handle.adapter.lock().await;
                    let _ = adapter.detach_attachment(&handle.adapter_id).await;
                    adapter.shutdown().await;
                }
                break;
            }
        }
    });
    Json(json!({
        "attachment_id": http_handle,
        "native_attachment_id": adapter_id,
        "session_ref": body.session_ref,
        "mode": "observe",
        "status": "attached",
        "native": "NOT_VERIFIED"
    }))
    .into_response()
}

#[derive(Deserialize)]
struct PollRequest {
    #[serde(default)]
    max_events: Option<u32>,
}

async fn cleanup_attachment(
    attachments: &Arc<Mutex<HashMap<String, AttachmentHandle>>>,
    http_handle: &str,
) {
    let handle = attachments.lock().expect("attachments").remove(http_handle);
    if let Some(handle) = handle {
        let mut adapter = handle.adapter.lock().await;
        let _ = adapter.detach_attachment(&handle.adapter_id).await;
        adapter.shutdown().await;
    }
}

async fn poll_attachment(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Path(http_handle): Path<String>,
    Json(body): Json<PollRequest>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let handle = state
        .r7_attachments
        .lock()
        .expect("attachments")
        .get(&http_handle)
        .map(|handle| {
            (
                Arc::clone(&handle.adapter),
                handle.session_ref.clone(),
                handle.expires_at,
                handle.adapter_id.clone(),
                handle.grant.clone(),
                handle.generation,
            )
        });
    let Some((adapter, session_ref, expires_at, adapter_id, grant, generation)) = handle else {
        return fail(PortError::new(ErrorCode::NotFound, "attachment не найден"));
    };
    if expires_at <= SystemTime::now()
        || state.r7_binding_for(&session_ref).is_none()
        || state.r7_config.lock().expect("r7 config").generation != generation
        || !state.r7_grant_allows("session.watch", &session_scope(&session_ref))
    {
        cleanup_attachment(&state.r7_attachments, &http_handle).await;
        return fail(PortError::permission_required(
            "attachment/grant/policy истёк",
        ));
    }
    let mut adapter = adapter.lock().await;
    // Между clone handle и lock слот мог быть удалён/detach-нут, а политика —
    // заменена; проверяем это уже после ожидания lock, до IPC.
    let still_owned = state
        .r7_attachments
        .lock()
        .expect("attachments")
        .get(&http_handle)
        .map(|handle| handle.adapter_id == adapter_id)
        .unwrap_or(false);
    if !still_owned {
        return fail(PortError::new(ErrorCode::NotFound, "attachment уже удалён"));
    }
    if !grant_live(&state, &grant)
        || state.r7_binding_for(&session_ref).is_none()
        || state.r7_config.lock().expect("r7 config").generation != generation
    {
        let _ = adapter.detach_attachment(&adapter_id).await;
        adapter.shutdown().await;
        state
            .r7_attachments
            .lock()
            .expect("attachments")
            .remove(&http_handle);
        return fail(PortError::permission_required(
            "grant/policy истёк после ожидания attachment lock",
        ));
    }
    let result = adapter
        .next_attach_events(&adapter_id, body.max_events.unwrap_or(100).clamp(1, 100))
        .await;
    if !grant_live(&state, &grant)
        || state.r7_binding_for(&session_ref).is_none()
        || state.r7_config.lock().expect("r7 config").generation != generation
        || !state
            .r7_attachments
            .lock()
            .expect("attachments")
            .contains_key(&http_handle)
    {
        let _ = adapter.detach_attachment(&adapter_id).await;
        adapter.shutdown().await;
        state
            .r7_attachments
            .lock()
            .expect("attachments")
            .remove(&http_handle);
        return fail(PortError::permission_required(
            "attachment/grant/policy изменился во время poll; события не выданы",
        ));
    }
    match result {
        Ok(value) => {
            let Some(events) = value.get("events").and_then(Value::as_array) else {
                let _ = adapter.detach_attachment(&adapter_id).await;
                adapter.shutdown().await;
                state
                    .r7_attachments
                    .lock()
                    .expect("attachments")
                    .remove(&http_handle);
                return fail(PortError::new(
                    ErrorCode::NotVerified,
                    "attach response без events array",
                ));
            };
            for event in events {
                let Some(reference) = event
                    .get("session_ref")
                    .and_then(|item| serde_json::from_value::<SessionRef>(item.clone()).ok())
                else {
                    let _ = adapter.detach_attachment(&adapter_id).await;
                    adapter.shutdown().await;
                    state
                        .r7_attachments
                        .lock()
                        .expect("attachments")
                        .remove(&http_handle);
                    return fail(PortError::new(
                        ErrorCode::NotVerified,
                        "attach event без проверяемой identity",
                    ));
                };
                if reference.identity_key() != session_ref.identity_key() {
                    let _ = adapter.detach_attachment(&adapter_id).await;
                    adapter.shutdown().await;
                    state
                        .r7_attachments
                        .lock()
                        .expect("attachments")
                        .remove(&http_handle);
                    return fail(PortError::permission_required(
                        "attach event чужой SessionRef",
                    ));
                }
            }
            let closed = value
                .get("closed")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if closed {
                state
                    .r7_attachments
                    .lock()
                    .expect("attachments")
                    .remove(&http_handle);
                let _ = adapter.detach_attachment(&adapter_id).await;
                adapter.shutdown().await;
            }
            // После shutdown/await authorization может истечь: буфер не отдаём.
            if !grant_live(&state, &grant)
                || state.r7_binding_for(&session_ref).is_none()
                || state.r7_config.lock().expect("r7 config").generation != generation
            {
                return fail(PortError::permission_required(
                    "grant/policy истёк во время terminal cleanup; события не выданы",
                ));
            }
            Json(value).into_response()
        }
        Err(error) => {
            let _ = adapter.detach_attachment(&adapter_id).await;
            adapter.shutdown().await;
            state
                .r7_attachments
                .lock()
                .expect("attachments")
                .remove(&http_handle);
            fail_adapter(error)
        }
    }
}

async fn detach_attachment(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Path(http_handle): Path<String>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let handle = state
        .r7_attachments
        .lock()
        .expect("attachments")
        .remove(&http_handle);
    let Some(handle) = handle else {
        return fail(PortError::new(ErrorCode::NotFound, "attachment не найден"));
    };
    let mut adapter = handle.adapter.lock().await;
    let result = adapter.detach_attachment(&handle.adapter_id).await;
    adapter.shutdown().await;
    match result {
        Ok(_) => Json(json!({"detached": true, "attachment_id": http_handle})).into_response(),
        Err(error) => fail_adapter(error),
    }
}

#[derive(Deserialize)]
struct TaskListQuery {
    #[serde(default = "default_limit")]
    limit: u32,
}
fn default_limit() -> u32 {
    50
}

async fn list_tasks(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Query(query): Query<TaskListQuery>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let items = match state
        .registry_handle()
        .lock()
        .expect("registry")
        .list_r7_tasks(query.limit)
    {
        Ok(items) => items,
        Err(error) => return fail(PortError::new(ErrorCode::EngineError, error.to_string())),
    };
    let visible: Vec<_> = items
        .into_iter()
        .filter(|record| state.r7_grant_allows("task.read", &task_scope(record)))
        .collect();
    Json(json!({ "items": visible })).into_response()
}

async fn get_task(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Path(task_id): Path<String>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let existing = match state
        .registry_handle()
        .lock()
        .expect("registry")
        .get_r7_task(&task_id)
    {
        Ok(Some(record)) => record,
        Ok(None) => return fail(PortError::new(ErrorCode::NotFound, "task не найден")),
        Err(error) => return fail(PortError::new(ErrorCode::EngineError, error.to_string())),
    };
    if !state.r7_grant_allows("task.read", &task_scope(&existing)) {
        return fail(PortError::permission_required("нет scoped grant task.read"));
    }
    Json(existing).into_response()
}

async fn cancel_task(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Path(task_id): Path<String>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let existing = match state
        .registry_handle()
        .lock()
        .expect("registry")
        .get_r7_task(&task_id)
    {
        Ok(Some(record)) => record,
        Ok(None) => return fail(PortError::new(ErrorCode::NotFound, "task не найден")),
        Err(error) => return fail(PortError::new(ErrorCode::EngineError, error.to_string())),
    };
    if !state.r7_grant_allows("task.cancel", &task_scope(&existing)) {
        return fail(PortError::permission_required(
            "нет scoped grant task.cancel",
        ));
    }
    if [
        TASK_COMPLETED,
        TASK_FAILED,
        TASK_CANCELED,
        TASK_UNKNOWN,
        TASK_DISCONNECTED,
    ]
    .contains(&existing.state.as_str())
    {
        return fail(PortError::new(
            ErrorCode::Conflict,
            "task уже в терминальном состоянии",
        ));
    }
    fail(PortError::unsupported(
        "нативный cancel не подтверждён ни одним адаптером; task оставлен без изменений",
    ))
}

#[derive(Deserialize)]
struct ApprovalQuery {
    #[serde(default)]
    session_id: Option<String>,
}

async fn list_approvals(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Query(query): Query<ApprovalQuery>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let r7 = state.r7.lock().expect("r7 state");
    let items: Vec<Value> = r7
        .approvals
        .values()
        .filter(|item| item.kind == "approval")
        .filter(|item| {
            state.r7_grant_allows(
                "tool.observe",
                &approval_scope(&item.session_ref, item.task_id.as_ref()),
            )
        })
        .filter(|item| {
            query
                .session_id
                .as_deref()
                .map(|id| item.session_ref.native_session_id == id)
                .unwrap_or(true)
        })
        .map(approval_json)
        .collect();
    Json(json!({ "items": items, "native": "NOT_VERIFIED" })).into_response()
}

async fn list_questions(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Query(query): Query<ApprovalQuery>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let r7 = state.r7.lock().expect("r7 state");
    let items: Vec<Value> = r7
        .approvals
        .values()
        .filter(|item| item.kind == "question")
        .filter(|item| {
            state.r7_grant_allows(
                "tool.observe",
                &approval_scope(&item.session_ref, item.task_id.as_ref()),
            )
        })
        .filter(|item| {
            query
                .session_id
                .as_deref()
                .map(|id| item.session_ref.native_session_id == id)
                .unwrap_or(true)
        })
        .map(approval_json)
        .collect();
    Json(json!({ "items": items, "native": "NOT_VERIFIED" })).into_response()
}

fn approval_json(item: &ApprovalRecord) -> Value {
    json!({
        "id": item.id,
        "kind": item.kind,
        "session_ref": item.session_ref,
        "task_id": item.task_id,
        "action": item.action,
        "options": item.options,
        "state": item.state,
        "decision": item.decision,
        "answer": item.answer,
        "native_applied": item.native_applied,
        "created_at": item.created_at
    })
}

#[derive(Deserialize)]
struct SeedApprovalRequest {
    kind: String,
    session_ref: SessionRef,
    action: String,
    #[serde(default)]
    options: Value,
    #[serde(default)]
    task_id: Option<String>,
}

async fn seed_approval(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Json(body): Json<SeedApprovalRequest>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    if !state.r7_fixture_approvals() {
        return fail(PortError::unsupported(
            "fixture approval/question seed выключен; native approvals NOT VERIFIED",
        ));
    }
    if body.kind != "approval" && body.kind != "question" {
        return fail(PortError::invalid_input(
            "kind должен быть approval|question",
        ));
    }
    if body.action.is_empty() || body.action.len() > 256 {
        return fail(PortError::invalid_input("action пуст или слишком длинный"));
    }
    if body.session_ref.validate().is_err() {
        return fail(PortError::new(
            ErrorCode::SessionNotFound,
            "session_ref невалиден",
        ));
    }
    if let Some(task_id) = body.task_id.as_deref() {
        let task = state
            .registry_handle()
            .lock()
            .expect("registry")
            .get_r7_task(task_id)
            .ok()
            .flatten();
        match task {
            Some(record)
                if record.task.session_ref.identity_key() == body.session_ref.identity_key() => {}
            _ => {
                return fail(PortError::new(
                    ErrorCode::NotFound,
                    "task_id не связан с этой SessionRef",
                ));
            }
        }
    }
    if body.options.is_null() {
        // no options is allowed only for questions without choices.
    } else {
        let Some(options) = body.options.as_array() else {
            return fail(PortError::invalid_input("options должен быть массивом"));
        };
        if options.len() > 32
            || options.iter().any(|option| {
                option
                    .as_str()
                    .map(|value| value.is_empty() || value.len() > 128)
                    .unwrap_or(true)
            })
        {
            return fail(PortError::invalid_input(
                "options: до 32 строк длиной 1..=128",
            ));
        }
    }
    if body.options.to_string().len() > 8 * 1024 {
        return fail(PortError::invalid_input("options слишком большие"));
    }
    if !state.r7_grant_allows(
        "tool.observe",
        &approval_scope(&body.session_ref, body.task_id.as_ref()),
    ) {
        return fail(PortError::permission_required(
            "нет scoped grant tool.observe для этой сессии/task",
        ));
    }
    let id = {
        let mut r7 = state.r7.lock().expect("r7 state");
        if r7.approvals.len() >= 64 {
            return fail(PortError::new(
                ErrorCode::Busy,
                "лимит fixture approvals (64)",
            ));
        }
        let mut hasher = Sha256::new();
        hasher.update(body.kind.as_bytes());
        hasher.update(b"\0");
        hasher.update(body.session_ref.identity_key().as_bytes());
        hasher.update(b"\0");
        hasher.update(body.action.as_bytes());
        hasher.update(b"\0");
        hasher.update(body.task_id.as_deref().unwrap_or("").as_bytes());
        hasher.update(b"\0");
        hasher.update(body.options.to_string().as_bytes());
        let id = format!("r7-{}-{}", body.kind, hex(&hasher.finalize()[..12]));
        if r7.approvals.contains_key(&id) {
            return fail(PortError::new(
                ErrorCode::Conflict,
                "identical fixture approval/question уже существует",
            ));
        }
        r7.approvals.insert(
            id.clone(),
            ApprovalRecord {
                id: id.clone(),
                kind: body.kind.clone(),
                session_ref: body.session_ref.clone(),
                task_id: body.task_id,
                action: body.action,
                options: body.options,
                state: "pending".to_string(),
                decision: None,
                answer: None,
                native_applied: false,
                created_at: now_rfc3339(),
            },
        );
        id
    };
    let item = state
        .r7
        .lock()
        .expect("r7 state")
        .approvals
        .get(&id)
        .map(approval_json)
        .unwrap_or(Value::Null);
    (
        StatusCode::CREATED,
        Json(json!({ "item": item, "native": "NOT_VERIFIED" })),
    )
        .into_response()
}

#[derive(Deserialize)]
struct ResolveRequest {
    decision: String,
    #[serde(default)]
    answer: Option<String>,
}

fn resolve_inner(state: &CoreState, id: &str, kind: &str, body: ResolveRequest) -> Response {
    if body.decision != "allow" && body.decision != "deny" && body.decision != "answer" {
        return fail(PortError::invalid_input(
            "decision должен быть allow|deny|answer",
        ));
    }
    let mut r7 = state.r7.lock().expect("r7 state");
    let Some(item) = r7.approvals.get_mut(id) else {
        return fail(PortError::new(
            ErrorCode::NotFound,
            "approval/question не найден",
        ));
    };
    if item.kind != kind {
        return fail(PortError::new(
            ErrorCode::NotFound,
            "resource kind не совпадает",
        ));
    }
    if item.state != "pending" {
        return fail(PortError::new(ErrorCode::Conflict, "уже resolved"));
    }
    if !state.r7_grant_allows(
        "tool.approve",
        &approval_scope(&item.session_ref, item.task_id.as_ref()),
    ) {
        return fail(PortError::permission_required(
            "нет scoped grant tool.approve для сессии/task",
        ));
    }
    let options = item.options.as_array().cloned().unwrap_or_default();
    if kind == "approval" {
        if body.decision == "answer" || body.answer.is_some() {
            return fail(PortError::invalid_input("approval принимает allow|deny"));
        }
        if !options.is_empty()
            && !options
                .iter()
                .any(|option| option.as_str() == Some(body.decision.as_str()))
        {
            return fail(PortError::invalid_input("decision отсутствует в options"));
        }
    } else {
        if body.decision != "answer" {
            return fail(PortError::invalid_input("question принимает только answer"));
        }
        let answer = body.answer.as_deref().unwrap_or_default();
        if answer.is_empty() || answer.len() > 4096 {
            return fail(PortError::invalid_input("answer обязателен и ограничен"));
        }
    }
    item.state = "resolved".to_string();
    item.decision = Some(body.decision.clone());
    item.answer = body.answer.clone();
    item.native_applied = false;
    let mut event = EventEnvelope::new(
        item.session_ref.installation.environment_id.clone(),
        if kind == "approval" {
            EventPayload::Approval {
                approval_id: id.to_string(),
                decision: body.decision.clone(),
            }
        } else {
            EventPayload::Question {
                question_id: id.to_string(),
            }
        },
    )
    .with_session(item.session_ref.clone());
    if let Some(task_id) = item.task_id.clone() {
        event = event.with_task(task_id);
    }
    let output = approval_json(item);
    drop(r7);
    let _ = state.append_event(event);
    Json(json!({
        "item": output,
        "recorded": true,
        "native_applied": false,
        "reason": "native approval/question reply is NOT VERIFIED; fixture records the decision only"
    }))
    .into_response()
}

async fn resolve_approval(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<ResolveRequest>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    resolve_inner(&state, &id, "approval", body)
}

async fn resolve_question(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<ResolveRequest>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    resolve_inner(&state, &id, "question", body)
}

#[derive(Deserialize)]
struct ProvisionRequest {
    session_ref: SessionRef,
    #[serde(default = "default_tool")]
    tool_id: String,
    #[serde(default = "default_ttl")]
    ttl_ms: u64,
    #[serde(default)]
    task_id: Option<String>,
}
fn default_tool() -> String {
    "echo".to_string()
}
fn default_ttl() -> u64 {
    60_000
}

fn valid_echo_tools(value: &Value) -> bool {
    let Some(items) = value.get("tools").and_then(Value::as_array) else {
        return false;
    };
    items.len() == 1
        && items[0].get("name").and_then(Value::as_str) == Some("echo")
        && items[0]
            .get("inputSchema")
            .and_then(|schema| schema.get("additionalProperties"))
            .and_then(Value::as_bool)
            == Some(false)
        && items[0]
            .get("inputSchema")
            .and_then(|schema| schema.get("properties"))
            .and_then(|properties| properties.get("text"))
            .and_then(|text| text.get("maxLength"))
            .and_then(Value::as_u64)
            == Some(MAX_TOOL_ARGUMENT as u64)
}

fn valid_echo_result(value: &Value, text: &str) -> bool {
    value.get("isError").and_then(Value::as_bool) == Some(false)
        && value
            .get("content")
            .and_then(Value::as_array)
            .map(|items| {
                items.len() == 1
                    && items[0].get("type").and_then(Value::as_str) == Some("text")
                    && items[0].get("text").and_then(Value::as_str) == Some(text)
            })
            .unwrap_or(false)
}

fn spawn_provision_reaper(state: Arc<Mutex<R7State>>, config: Arc<Mutex<R7Config>>, id: String) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(250)).await;
            let cleanup = {
                let r7 = state.lock().expect("r7 state");
                match r7.provisions.get(&id) {
                    Some(provision) => {
                        provision.deadline <= Instant::now()
                            || config.lock().expect("r7 config").generation != provision.generation
                    }
                    None => break,
                }
            };
            if cleanup {
                let removed = state.lock().expect("r7 state").provisions.remove(&id);
                if let Some(provision) = removed {
                    provision.shutdown().await;
                }
                break;
            }
        }
    });
}

async fn provision(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Json(body): Json<ProvisionRequest>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    if body.tool_id != "echo" {
        return fail(PortError::unsupported("только fixture tool echo доступен"));
    }
    if body.ttl_ms == 0 || body.ttl_ms > MAX_PROVISION_TTL_MS {
        return fail(PortError::invalid_input(format!(
            "ttl_ms должен быть 1..={MAX_PROVISION_TTL_MS}"
        )));
    }
    if body.session_ref.validate().is_err() {
        return fail(PortError::new(
            ErrorCode::SessionNotFound,
            "session_ref невалиден",
        ));
    }
    let mut requested_scope = session_scope(&body.session_ref);
    requested_scope.task_id = body.task_id.clone();
    let snapshot = match policy_snapshot(&state, "tool.provide", &requested_scope) {
        Ok(snapshot) => snapshot,
        Err(error) => return fail(error),
    };
    let binding = snapshot.binding.clone();
    // R8b не поддерживает remote MCP provisioning: после policy snapshot и до
    // discovery, резервирования слота и любого spawn MCP-сервера.
    if CoreState::r8b_binding_for_manifest(&binding.manifest).is_some() {
        return fail(PortError::new(
            ErrorCode::RemoteUnsupported,
            "remote MCP provisioning не поддержан в R8b",
        ));
    }
    let discovered = state.r7.lock().expect("r7 state").discovered.clone();
    if !discovered.iter().any(|engine| {
        engine.binding.environment_id == binding.environment_id
            && engine.binding.installation_id == binding.installation_id
            && engine.binding.engine_id == binding.engine_id
            && engine
                .sessions
                .iter()
                .any(|session| session.identity_key() == body.session_ref.identity_key())
    }) {
        return fail(PortError::new(
            ErrorCode::NotFound,
            "сессия не найдена discovery",
        ));
    }
    if let Some(task_id) = body.task_id.as_deref() {
        let task = state
            .registry_handle()
            .lock()
            .expect("registry")
            .get_r7_task(task_id)
            .ok()
            .flatten();
        match task {
            Some(record)
                if record.task.session_ref.identity_key() == body.session_ref.identity_key() => {}
            _ => {
                return fail(PortError::new(
                    ErrorCode::NotFound,
                    "task_id не связан с этой SessionRef",
                ));
            }
        }
    }
    let scope = requested_scope;
    let expires_at = snapshot.grant.expires_at;
    let Some(program) = state.r7_mcp_server() else {
        return fail(PortError::unsupported(
            "MCP server не сконфигурирован оператором; provisioning недоступен",
        ));
    };
    // Слот резервируется до spawn; permit освобождается при drop/очистке.
    let permit = match state.r7_mcp_slots.clone().try_acquire_owned() {
        Ok(permit) => permit,
        Err(_) => {
            return fail(PortError::new(
                ErrorCode::Busy,
                "лимит active provisions (16)",
            ));
        }
    };
    let generation = snapshot.generation;
    let now = SystemTime::now();
    let lease = now + Duration::from_millis(body.ttl_ms);
    let expires_at = lease.min(expires_at);
    let deadline = Instant::now() + expires_at.duration_since(now).unwrap_or(Duration::ZERO);
    let mut client = match McpSession::start(&program).await {
        Ok(client) => client,
        Err(error) => return fail_adapter(error),
    };
    let initialized = client
        .request(
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "harnessport-core", "version": "r7"}
            }),
        )
        .await;
    let initialized = match initialized {
        Ok(value) => value,
        Err(error) => {
            client.shutdown().await;
            return fail_adapter(error);
        }
    };
    if initialized.get("protocolVersion").and_then(Value::as_str) != Some("2024-11-05")
        || initialized.get("capabilities").is_none()
    {
        client.shutdown().await;
        return fail(PortError::new(
            ErrorCode::NotVerified,
            "MCP initialize protocol/capabilities не подтверждены",
        ));
    }
    let tools = match client.request("tools/list", json!({})).await {
        Ok(tools) => tools,
        Err(error) => {
            client.shutdown().await;
            return fail_adapter(error);
        }
    };
    if !valid_echo_tools(&tools) {
        client.shutdown().await;
        return fail(PortError::new(
            ErrorCode::NotVerified,
            "MCP tools/list не соответствует bounded echo schema",
        ));
    }
    if deadline <= Instant::now() || !snapshot_valid(&state, &snapshot) {
        client.shutdown().await;
        return fail(PortError::permission_required(
            "grant/binding/policy истёк во время MCP handshake",
        ));
    }
    let id = {
        let mut r7 = state.r7.lock().expect("r7 state");
        r7.next_id += 1;
        format!("prov-{}", r7.next_id)
    };
    let calls = Arc::new(tokio::sync::Semaphore::new(1));
    let client = Arc::new(tokio::sync::Mutex::new(client));
    {
        let mut r7 = state.r7.lock().expect("r7 state");
        r7.provisions.insert(
            id.clone(),
            Provision {
                id: id.clone(),
                tool_id: body.tool_id.clone(),
                session_ref: body.session_ref.clone(),
                scope: scope.clone(),
                expires_at,
                deadline,
                generation,
                tools: tools.clone(),
                client,
                calls,
                _permit: permit,
            },
        );
    }
    spawn_provision_reaper(
        Arc::clone(&state.r7),
        Arc::clone(&state.r7_config),
        id.clone(),
    );
    Json(json!({
        "id": id,
        "tool_id": body.tool_id,
        "session_ref": body.session_ref,
        "protocol": "mcp-jsonrpc-2",
        "tools": tools,
        "expires_at_unix_ms": expires_at
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0),
        "native": "NOT_VERIFIED"
    }))
    .into_response()
}

async fn list_provisions(State(state): State<CoreState>, headers: HeaderMap) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let r7 = state.r7.lock().expect("r7 state");
    let items: Vec<Value> = r7
        .provisions
        .values()
        .filter(|provision| provision_valid(&state, provision))
        .map(|provision| {
            json!({
                "id": provision.id,
                "tool_id": provision.tool_id,
                "session_ref": provision.session_ref,
                "active": true,
                "expires_at_unix_ms": provision.expires_at.duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0),
                "native": "NOT_VERIFIED"
            })
        })
        .collect();
    Json(json!({ "items": items })).into_response()
}

async fn get_provision(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let provision = {
        let r7 = state.r7.lock().expect("r7 state");
        r7.provisions.get(&id).map(|provision| {
            (
                provision.id.clone(),
                provision.tool_id.clone(),
                provision.session_ref.clone(),
                provision.scope.clone(),
                provision.tools.clone(),
                provision.expires_at,
                provision.deadline,
                provision.generation,
            )
        })
    };
    let Some((id, tool_id, session_ref, scope, tools, expires_at, deadline, generation)) =
        provision
    else {
        return fail(PortError::new(ErrorCode::NotFound, "provision не найден"));
    };
    if expires_at <= SystemTime::now()
        || deadline <= Instant::now()
        || policy_generation(&state) != generation
        || !state.r7_grant_allows("tool.provide", &scope)
        || state.r7_binding_for(&session_ref).is_none()
    {
        let _ = state.r7.lock().expect("r7 state").provisions.remove(&id);
        return fail(PortError::permission_required(
            "provision/grant/policy/binding истёк или отозван",
        ));
    }
    Json(json!({
        "id": id,
        "tool_id": tool_id,
        "session_ref": session_ref,
        "tools": tools,
        "active": true,
        "native": "NOT_VERIFIED"
    }))
    .into_response()
}

#[derive(Deserialize)]
struct CallRequest {
    arguments: Value,
}

async fn call_provision(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<CallRequest>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let (client, scope, deadline, generation, calls) = {
        let r7 = state.r7.lock().expect("r7 state");
        match r7.provisions.get(&id) {
            Some(provision) => (
                Arc::clone(&provision.client),
                provision.scope.clone(),
                provision.deadline,
                provision.generation,
                Arc::clone(&provision.calls),
            ),
            None => return fail(PortError::new(ErrorCode::NotFound, "provision не найден")),
        }
    };
    let call_permit = match calls.try_acquire_owned() {
        Ok(permit) => permit,
        Err(_) => {
            return fail(PortError::new(
                ErrorCode::Busy,
                "provision call уже выполняется",
            ));
        }
    };
    let text = match body.arguments.get("text").and_then(Value::as_str) {
        Some(text) if !text.is_empty() && text.len() <= MAX_TOOL_ARGUMENT => text,
        _ => {
            return fail(PortError::invalid_input(
                "arguments.text обязателен и ограничен",
            ));
        }
    };
    if body.arguments.as_object().map(|object| object.len()) != Some(1) {
        return fail(PortError::invalid_input(
            "arguments допускает только text (additionalProperties:false)",
        ));
    }
    if deadline <= Instant::now()
        || state.r7_config.lock().expect("r7 config").generation != generation
        || !state.r7_grant_allows("tool.provide", &scope)
    {
        let _ = state.r7.lock().expect("r7 state").provisions.remove(&id);
        return fail(PortError::permission_required(
            "provision/grant/policy истёк или отозван",
        ));
    }
    let mut client = client.lock().await;
    let still_present = state
        .r7
        .lock()
        .expect("r7 state")
        .provisions
        .get(&id)
        .map(|provision| provision.generation == generation)
        .unwrap_or(false);
    if !still_present {
        return fail(PortError::new(ErrorCode::NotFound, "provision уже удалён"));
    }
    if deadline <= Instant::now()
        || state.r7_config.lock().expect("r7 config").generation != generation
        || !state.r7_grant_allows("tool.provide", &scope)
    {
        let _ = state.r7.lock().expect("r7 state").provisions.remove(&id);
        return fail(PortError::permission_required("grant отозван до вызова"));
    }
    let result = client
        .request(
            "tools/call",
            json!({"name": "echo", "arguments": {"text": text}}),
        )
        .await;
    let still_present = state
        .r7
        .lock()
        .expect("r7 state")
        .provisions
        .contains_key(&id);
    if deadline <= Instant::now()
        || state.r7_config.lock().expect("r7 config").generation != generation
        || !state.r7_grant_allows("tool.provide", &scope)
        || !still_present
    {
        let _ = state.r7.lock().expect("r7 state").provisions.remove(&id);
        return fail(PortError::permission_required(
            "grant/policy/handle изменился во время MCP call; результат не выдан",
        ));
    }
    drop(call_permit);
    match result {
        Ok(result) => {
            if !valid_echo_result(&result, text) {
                let _ = state.r7.lock().expect("r7 state").provisions.remove(&id);
                return fail(PortError::new(
                    ErrorCode::NotVerified,
                    "MCP echo result не соответствует контракту",
                ));
            }
            Json(json!({
                "result": result,
                "protocol": "mcp-jsonrpc-2",
                "native": "NOT_VERIFIED"
            }))
            .into_response()
        }
        Err(error) => {
            let _ = state.r7.lock().expect("r7 state").provisions.remove(&id);
            fail_adapter(error)
        }
    }
}

async fn unprovide(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let provision = state.r7.lock().expect("r7 state").provisions.remove(&id);
    match provision {
        Some(provision) => {
            if !state.r7_grant_allows("tool.provide", &provision.scope) {
                // Revoke already happened; still remove the server.
            }
            provision.shutdown().await;
            Json(json!({ "removed": true, "id": id })).into_response()
        }
        None => fail(PortError::new(ErrorCode::NotFound, "provision не найден")),
    }
}

#[allow(dead_code)]
fn _task_states() -> [&'static str; 8] {
    [
        TASK_ACCEPTED,
        TASK_WORKING,
        TASK_WAITING,
        TASK_COMPLETED,
        TASK_FAILED,
        TASK_CANCELED,
        TASK_UNKNOWN,
        TASK_DISCONNECTED,
    ]
}

#[cfg(test)]
mod send_correlation_tests {
    use super::*;
    use harnessport_protocol::identity::{EngineInstallationRef, EnvironmentId};
    use serde_json::json;

    fn session(native: &str, project: &str) -> SessionRef {
        SessionRef {
            installation: EngineInstallationRef {
                environment_id: EnvironmentId::new("env-r7").expect("env"),
                engine_id: "r7-fixture".to_string(),
                installation_id: "r7-install".to_string(),
            },
            native_session_id: native.to_string(),
            project_id: Some(project.to_string()),
        }
    }

    fn response(session: Option<SessionRef>, request: &str, accepted: Value) -> Value {
        let mut value = json!({"requestId": request, "accepted": accepted, "status": "completed"});
        if let Some(session) = session {
            value["session_ref"] = serde_json::to_value(session).expect("session");
        }
        value
    }

    #[test]
    fn accepts_only_matching_full_identity_and_explicit_accepted_true() {
        let requested = session("ses_r7", "proj-r7");
        assert!(
            validate_send_correlation(
                &requested,
                "req-1",
                &response(Some(requested.clone()), "req-1", json!(true))
            )
            .is_ok()
        );
        assert!(
            validate_send_correlation(
                &requested,
                "req-1",
                &response(Some(session("ses_other", "proj-r7")), "req-1", json!(true))
            )
            .is_err()
        );
        assert!(
            validate_send_correlation(&requested, "req-1", &response(None, "req-1", json!(true)))
                .is_err()
        );
        assert!(
            validate_send_correlation(
                &requested,
                "req-1",
                &response(Some(requested.clone()), "req-1", json!(false))
            )
            .is_err()
        );
        assert!(
            validate_send_correlation(
                &requested,
                "req-1",
                &response(Some(requested.clone()), "req-1", Value::Null)
            )
            .is_err()
        );
        assert!(
            validate_send_correlation(
                &requested,
                "req-1",
                &response(Some(requested.clone()), "req-other", json!(true))
            )
            .is_err()
        );
    }
}

#[cfg(test)]
mod discovery_binding_tests {
    use super::*;
    use harnessport_protocol::identity::EnvironmentId;

    fn test_base() -> std::path::PathBuf {
        #[cfg(windows)]
        {
            if let Some(profile) = std::env::var_os("USERPROFILE") {
                return std::path::PathBuf::from(profile).join(".harnessport-r7-tests");
            }
        }
        std::env::temp_dir()
    }

    fn env_scope() -> GrantScope {
        GrantScope {
            environment_id: EnvironmentId::new("env-r7").expect("env"),
            installation_id: None,
            engine_id: None,
            session_ref: None,
            task_id: None,
        }
    }

    fn binding(dir: &std::path::Path, installation: &str, manifest: &str) -> WatchBinding {
        WatchBinding {
            manifest: dir.join(manifest),
            environment_id: EnvironmentId::new("env-r7").expect("env"),
            installation_id: installation.to_string(),
            engine_id: "r7-fixture".to_string(),
        }
    }

    #[test]
    fn exact_snapshot_rejects_replaced_binding_before_spawn() {
        let dir = test_base().join(format!(
            "harnessport-r7-binding-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map(|value| value.as_nanos())
                .unwrap_or(0)
        ));
        // Каталог создаёт CoreState с нужными правами/ACL; предварительное
        // создание на Windows даёт наследуемый DACL и отвергается.
        let state = CoreState::new(&dir).expect("state");
        let original = binding(&dir, "inst-a", "a.json");
        let replacement = binding(&dir, "inst-b", "b.json");
        state.set_r7_bindings(vec![original.clone()]);
        state.set_r7_grants(GrantStore::from(vec![Grant {
            id: "r7-session.read-env".to_string(),
            permission: "session.read".to_string(),
            scope: env_scope(),
            expires_at: SystemTime::now() + Duration::from_secs(60),
        }]));
        let snapshot = binding_snapshot(&state, &original, "session.read").expect("snapshot");
        assert!(same_binding(&snapshot.binding, &original));
        assert!(snapshot_valid(&state, &snapshot));
        state.set_r7_bindings(vec![replacement]);
        assert!(
            binding_snapshot(&state, &original, "session.read").is_err(),
            "заменённый binding не должен получать snapshot"
        );
        assert!(!snapshot_valid(&state, &snapshot));
    }

    #[test]
    fn commit_generation_check_applies_to_empty_inventory() {
        let dir = test_base().join(format!(
            "harnessport-r7-binding-empty-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map(|value| value.as_nanos())
                .unwrap_or(0)
        ));
        let state = CoreState::new(&dir).expect("state");
        let generation = {
            let config = state.r7_config.lock().expect("r7 config");
            config.generation
        };
        let now = SystemTime::now();
        {
            let config = state.r7_config.lock().expect("r7 config");
            assert!(
                discovery_commit_valid(&config, generation, &[], now),
                "пустой inventory при неизменной policy должен фиксироваться"
            );
        }
        state.set_r7_bindings(Vec::new());
        let config = state.r7_config.lock().expect("r7 config");
        assert!(
            !discovery_commit_valid(&config, generation, &[], now),
            "смена generation должна отклонять публикацию даже при пустом inventory"
        );
    }

    #[test]
    fn environment_grant_does_not_substitute_installation_identity() {
        let dir = test_base().join(format!(
            "harnessport-r7-binding-id-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map(|value| value.as_nanos())
                .unwrap_or(0)
        ));
        // Каталог создаёт CoreState с нужными правами/ACL; предварительное
        // создание на Windows даёт наследуемый DACL и отвергается.
        let state = CoreState::new(&dir).expect("state");
        let first = binding(&dir, "inst-a", "a.json");
        let second = binding(&dir, "inst-b", "b.json");
        state.set_r7_bindings(vec![first.clone(), second.clone()]);
        state.set_r7_grants(GrantStore::from(vec![Grant {
            id: "r7-session.read-env".to_string(),
            permission: "session.read".to_string(),
            scope: env_scope(),
            expires_at: SystemTime::now() + Duration::from_secs(60),
        }]));
        let second_snapshot =
            binding_snapshot(&state, &second, "session.read").expect("second snapshot");
        assert!(
            same_binding(&second_snapshot.binding, &second),
            "snapshot должен быть привязан к запрошенной установке, а не к первой в окружении"
        );
        assert!(!same_binding(&second_snapshot.binding, &first));
    }
}
