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
use crate::ports::plugin::PluginPort;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use harnessport_protocol::capability::CapabilitySet;
use harnessport_protocol::errors::{ErrorCode, PortError};
use harnessport_protocol::events::{EventEnvelope, EventPayload};
use harnessport_protocol::identity::{
    EnvironmentDescriptor, EnvironmentKind, EnvironmentState, HostOs, SessionRef,
};
use harnessport_protocol::task::{
    TASK_ACCEPTED, TASK_CANCELED, TASK_COMPLETED, TASK_DISCONNECTED, TASK_FAILED, TASK_UNKNOWN,
    TASK_WAITING, TASK_WORKING, TaskRecord, TaskRef,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime};

/// R7 resource version, отдаётся в `/v1/health` и `/v1/r7`.
pub const R7_API_VERSION: &str = "r7/1";

const MAX_TASK_TEXT: usize = 65_536;
const MAX_TOOL_ARGUMENT: usize = 4_096;
const MAX_PROVISION_TTL_MS: u64 = 600_000;

/// Provision/approval fixture state. Task records живут в Registry.
#[derive(Debug, Default)]
pub struct R7State {
    provisions: HashMap<String, Provision>,
    approvals: HashMap<String, ApprovalRecord>,
    next_id: u64,
}

#[derive(Debug, Clone)]
struct Provision {
    id: String,
    tool_id: String,
    session_ref: SessionRef,
    expires_at: Instant,
    tools: Value,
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
    native_applied: bool,
    created_at: String,
}

/// Routes are merged into the existing authenticated loopback router.
pub fn router() -> Router<CoreState> {
    Router::new()
        .route("/v1/r7", get(meta))
        .route("/v1/engines", get(engines))
        .route("/v1/projects", get(projects))
        .route("/v1/models", get(models))
        .route("/v1/sessions/history", post(session_history))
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
            "questions","mcp.provision.fixture"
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
    let registry = state.registry_handle();
    let sessions = match registry.lock().expect("registry").list_sessions() {
        Ok(sessions) => sessions,
        Err(error) => return fail(PortError::new(ErrorCode::EngineError, error.to_string())),
    };
    let mut seen = std::collections::BTreeMap::new();
    for record in sessions {
        let installation = &record.session.installation;
        seen.entry(format!(
            "{}:{}:{}",
            installation.environment_id.as_str(),
            installation.engine_id,
            installation.installation_id
        ))
        .or_insert_with(|| {
            json!({
                "environment_id": installation.environment_id,
                "engine_id": installation.engine_id,
                "installation_id": installation.installation_id,
                "capabilities": state.capabilities,
                "native_live": "NOT_VERIFIED"
            })
        });
    }
    Json(json!({ "items": seen.into_values().collect::<Vec<_>>() })).into_response()
}

async fn projects(State(state): State<CoreState>, headers: HeaderMap) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let registry = state.registry_handle();
    let sessions = match registry.lock().expect("registry").list_sessions() {
        Ok(sessions) => sessions,
        Err(error) => return fail(PortError::new(ErrorCode::EngineError, error.to_string())),
    };
    let mut projects: Vec<Value> = Vec::new();
    for record in sessions {
        if let Some(project) = record.session.project_id {
            if !projects.iter().any(|item| item["id"] == project) {
                projects.push(json!({ "id": project, "source": "native-session" }));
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
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in format!(
        "{}|{}|{}|{}",
        session.identity_key(),
        request_id,
        R7_API_VERSION,
        "task"
    )
    .as_bytes()
    {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    format!("t7-{hash:016x}")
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
    let _ = state.events_handle().lock().expect("events").append(event);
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
        return fail(error);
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
    let Some(binding) = state.watch_binding_clone() else {
        return fail(PortError::unsupported(
            "R7 task binding не сконфигурирован оператором",
        ));
    };
    if !session_matches_binding(&body.session_ref, &binding) {
        return fail(PortError::permission_required(
            "session_ref не соответствует operator binding",
        ));
    }
    if !state.r7_grant_allows("session.send", &session_scope(&body.session_ref)) {
        return fail(PortError::permission_required(
            "нет scoped grant session.send для этой сессии",
        ));
    }

    let task_id = task_id_for(&body.session_ref, &body.request_id);
    let registry = state.registry_handle();
    {
        let registry = registry.lock().expect("registry");
        if let Some(existing) = registry
            .task_by_request(
                body.session_ref.installation.environment_id.as_str(),
                &body.session_ref.installation.installation_id,
                &body.session_ref.installation.engine_id,
                &body.request_id,
            )
            .ok()
            .flatten()
        {
            if let Some(record) = registry.get_r7_task(&existing).ok().flatten() {
                return (StatusCode::OK, Json(record)).into_response();
            }
            return fail(PortError::new(
                ErrorCode::Conflict,
                "request_id уже связан с задачей без R7-записи",
            ));
        }
        let environment_id = body.session_ref.installation.environment_id.clone();
        let known = registry
            .list_environments()
            .map(|items| items.iter().any(|item| item.id == environment_id))
            .unwrap_or(false);
        if !known {
            let descriptor = EnvironmentDescriptor {
                id: environment_id,
                host_os: if cfg!(windows) {
                    HostOs::Windows
                } else if cfg!(target_os = "macos") {
                    HostOs::MacOs
                } else {
                    HostOs::Linux
                },
                kind: EnvironmentKind::Host,
                locator: "operator-binding://r7".to_string(),
                state: EnvironmentState::Online,
            };
            if let Err(error) = registry.upsert_environment(&descriptor) {
                return fail(PortError::new(ErrorCode::EngineError, error.to_string()));
            }
        }
        if let Err(error) = registry.upsert_session(&body.session_ref, "discovered") {
            return fail(PortError::new(ErrorCode::EngineError, error.to_string()));
        }
    }

    let now = now_rfc3339();
    let record = TaskRecord {
        task: TaskRef::new(
            task_id.clone(),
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
    {
        let registry = registry.lock().expect("registry");
        if let Err(error) = registry.upsert_task(&record.task, TASK_ACCEPTED) {
            return fail(PortError::new(ErrorCode::EngineError, error.to_string()));
        }
        if let Err(error) = registry.create_r7_task(&record) {
            // Гонка двух одинаковых requestId: победитель уже создал Task.
            if let Ok(Some(existing)) = registry.get_r7_task(&record.task.task_id) {
                return (StatusCode::OK, Json(existing)).into_response();
            }
            return fail(PortError::new(ErrorCode::EngineError, error.to_string()));
        }
    }
    append_task_event(&state, &record);

    let mut adapter = match state
        .start_adapter_from_manifest_path(&binding.manifest)
        .await
    {
        Ok(adapter) => adapter,
        Err(error) => {
            let failure = finish_task(&state, &record.task, TASK_FAILED, None, Some(&error));
            return (StatusCode::BAD_GATEWAY, Json(failure)).into_response();
        }
    };
    let capabilities = match adapter.detect(binding.environment_id.clone()).await {
        Ok(capabilities) => capabilities,
        Err(error) => {
            adapter.shutdown().await;
            let failure = finish_task(&state, &record.task, TASK_FAILED, None, Some(&error));
            return (StatusCode::BAD_GATEWAY, Json(failure)).into_response();
        }
    };
    if !capabilities
        .iter()
        .any(|capability| capability.name == "session.send" && capability.supported)
    {
        adapter.shutdown().await;
        let error = PortError::unsupported("адаптер не заявил session.send");
        let failure = finish_task(&state, &record.task, TASK_FAILED, None, Some(&error));
        return (StatusCode::NOT_IMPLEMENTED, Json(failure)).into_response();
    }
    let grant = Grant {
        id: format!("r7-send-{}", record.task.task_id),
        permission: "session.send".to_string(),
        scope: session_scope(&body.session_ref),
        expires_at: SystemTime::now() + Duration::from_secs(120),
    };
    adapter = adapter.with_policy(
        CapabilitySet::from([harnessport_protocol::capability::Capability::supported(
            "session.send",
        )]),
        GrantStore::from([grant]),
    );
    let _ = registry.lock().expect("registry").update_r7_task(
        &record.task.task_id,
        TASK_WORKING,
        None,
        None,
        None,
        false,
    );
    append_task_event(
        &state,
        &TaskRecord {
            state: TASK_WORKING.to_string(),
            ..record.clone()
        },
    );
    let sent = adapter
        .send_message(
            body.session_ref.clone(),
            body.text.clone(),
            body.request_id.clone(),
        )
        .await;
    adapter.shutdown().await;
    match sent {
        Ok(value) => {
            let safe = sanitize_send_result(&value);
            let record = finish_task(&state, &record.task, TASK_COMPLETED, Some(&safe), None);
            (StatusCode::ACCEPTED, Json(record)).into_response()
        }
        Err(error) => {
            let state_name = match error.code {
                ErrorCode::Timeout => TASK_UNKNOWN,
                ErrorCode::Disconnected => TASK_DISCONNECTED,
                _ => TASK_FAILED,
            };
            let record = finish_task(&state, &record.task, state_name, None, Some(&error));
            (status_for(error.code), Json(record)).into_response()
        }
    }
}

fn sanitize_send_result(value: &Value) -> Value {
    let mut result = serde_json::Map::new();
    for key in [
        "accepted",
        "requestId",
        "request_id",
        "sendCount",
        "status",
        "deduplicated",
    ] {
        if let Some(item) = value.get(key) {
            result.insert(key.to_string(), item.clone());
        }
    }
    Value::Object(result)
}

fn finish_task(
    state: &CoreState,
    task: &TaskRef,
    state_name: &str,
    result: Option<&Value>,
    error: Option<&PortError>,
) -> TaskRecord {
    let code = error.map(|error| {
        serde_json::to_value(error.code)
            .ok()
            .and_then(|value| value.as_str().map(ToString::to_string))
            .unwrap_or_else(|| "ENGINE_ERROR".to_string())
    });
    let message = error.map(|error| error.message.clone());
    let registry = state.registry_handle();
    {
        let registry = registry.lock().expect("registry");
        let _ = registry.update_r7_task(
            &task.task_id,
            state_name,
            result,
            code.as_deref(),
            message.as_deref(),
            false,
        );
    }
    let mut record = registry
        .lock()
        .expect("registry")
        .get_r7_task(&task.task_id)
        .ok()
        .flatten()
        .unwrap_or_else(|| TaskRecord {
            task: task.clone(),
            state: state_name.to_string(),
            result: result.cloned(),
            error_code: code,
            error_message: message,
            cancel_requested: false,
            created_at: now_rfc3339(),
            updated_at: now_rfc3339(),
        });
    record.state = state_name.to_string();
    append_task_event(state, &record);
    record
}

#[derive(Deserialize)]
struct HistoryRequest {
    session_ref: SessionRef,
}

/// Метаданные нативной истории по явному scoped `session.read`. Текст
/// сообщений не переносится в API: только роли/ids/count, чтобы не дублировать
/// приватную историю в Core.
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
    let Some(binding) = state.watch_binding_clone() else {
        return fail(PortError::unsupported("history binding не сконфигурирован"));
    };
    if !session_matches_binding(&body.session_ref, &binding) {
        return fail(PortError::permission_required(
            "session_ref не соответствует operator binding",
        ));
    }
    if !state.r7_grant_allows("session.read", &session_scope(&body.session_ref)) {
        return fail(PortError::permission_required(
            "нет scoped grant session.read для этой сессии",
        ));
    }
    let mut adapter = match state
        .start_adapter_from_manifest_path(&binding.manifest)
        .await
    {
        Ok(adapter) => adapter,
        Err(error) => return fail(error),
    };
    let capabilities = match adapter.detect(binding.environment_id.clone()).await {
        Ok(capabilities) => capabilities,
        Err(error) => {
            adapter.shutdown().await;
            return fail(error);
        }
    };
    if !capabilities
        .iter()
        .any(|capability| capability.name == "session.read" && capability.supported)
    {
        adapter.shutdown().await;
        return fail(PortError::unsupported("адаптер не заявил session.read"));
    }
    let grant = Grant {
        id: format!("r7-history-{}", body.session_ref.native_session_id),
        permission: "session.read".to_string(),
        scope: session_scope(&body.session_ref),
        expires_at: SystemTime::now() + Duration::from_secs(60),
    };
    adapter = adapter.with_policy(
        CapabilitySet::from([harnessport_protocol::capability::Capability::supported(
            "session.read",
        )]),
        GrantStore::from([grant]),
    );
    let result = adapter.get_history(body.session_ref.clone()).await;
    adapter.shutdown().await;
    match result {
        Ok(value) => {
            let messages = value
                .get("messages")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| {
                            let role = item.get("role")?.as_str()?;
                            if role != "user" && role != "assistant" {
                                return None;
                            }
                            Some(json!({
                                "message_id": item.get("id").and_then(Value::as_str).unwrap_or(""),
                                "role": role
                            }))
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            Json(json!({
                "session_ref": body.session_ref,
                "source": value.get("source").and_then(Value::as_str).unwrap_or("adapter"),
                "messages": messages,
                "message_count": messages.len(),
                "content": "NOT_FORWARDED",
                "native": "NOT_VERIFIED"
            }))
            .into_response()
        }
        Err(error) => fail(error),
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
    Json(json!({ "items": items })).into_response()
}

async fn get_task(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Path(task_id): Path<String>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    match state
        .registry_handle()
        .lock()
        .expect("registry")
        .get_r7_task(&task_id)
    {
        Ok(Some(record)) => Json(record).into_response(),
        Ok(None) => fail(PortError::new(ErrorCode::NotFound, "task не найден")),
        Err(error) => fail(PortError::new(ErrorCode::EngineError, error.to_string())),
    }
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
    let approvals = state.r7.lock().expect("r7 state");
    let items: Vec<Value> = approvals
        .approvals
        .values()
        .filter(|item| item.kind == "approval")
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
    let state = state.r7.lock().expect("r7 state");
    let items: Vec<Value> = state
        .approvals
        .values()
        .filter(|item| item.kind == "question")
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
    if !state.r7_grant_allows("tool.observe", &session_scope(&body.session_ref)) {
        return fail(PortError::permission_required(
            "нет scoped grant tool.observe для этой сессии",
        ));
    }
    let id = {
        let mut r7 = state.r7.lock().expect("r7 state");
        r7.next_id += 1;
        let id = format!("r7-{}-{}", body.kind, r7.next_id);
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
    if let Some(answer) = &body.answer {
        if answer.len() > 4096 {
            return fail(PortError::invalid_input("answer слишком длинный"));
        }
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
    item.state = "resolved".to_string();
    item.decision = Some(body.decision.clone());
    item.native_applied = false;
    let event = EventEnvelope::new(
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
    let output = approval_json(item);
    drop(r7);
    let _ = state.events_handle().lock().expect("events").append(event);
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
}
fn default_tool() -> String {
    "echo".to_string()
}
fn default_ttl() -> u64 {
    60_000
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
    if !state.r7_grant_allows("tool.provide", &session_scope(&body.session_ref)) {
        return fail(PortError::permission_required(
            "нет scoped grant tool.provide для этой сессии",
        ));
    }
    let tools = mcp_tools_list();
    let (id, expires_at) = {
        let mut r7 = state.r7.lock().expect("r7 state");
        r7.next_id += 1;
        let id = format!("prov-{}", r7.next_id);
        let expires_at = Instant::now() + Duration::from_millis(body.ttl_ms);
        r7.provisions.insert(
            id.clone(),
            Provision {
                id: id.clone(),
                tool_id: body.tool_id.clone(),
                session_ref: body.session_ref.clone(),
                expires_at,
                tools: tools.clone(),
            },
        );
        (id, expires_at)
    };
    Json(json!({
        "id": id,
        "tool_id": body.tool_id,
        "session_ref": body.session_ref,
        "protocol": "mcp-jsonrpc-2",
        "tools": tools,
        "expires_at_unix_ms": SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64 + (expires_at - Instant::now()).as_millis() as u64)
            .unwrap_or(0),
        "native": "NOT_VERIFIED"
    }))
    .into_response()
}

fn mcp_tools_list() -> Value {
    json!({ "tools": [echo_tool_descriptor()] })
}

async fn list_provisions(State(state): State<CoreState>, headers: HeaderMap) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let r7 = state.r7.lock().expect("r7 state");
    let items: Vec<Value> = r7
        .provisions
        .values()
        .map(|provision| {
            json!({
                "id": provision.id,
                "tool_id": provision.tool_id,
                "session_ref": provision.session_ref,
                "active": Instant::now() < provision.expires_at,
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
    let r7 = state.r7.lock().expect("r7 state");
    let Some(provision) = r7.provisions.get(&id) else {
        return fail(PortError::new(ErrorCode::NotFound, "provision не найден"));
    };
    Json(json!({
        "id": provision.id,
        "tool_id": provision.tool_id,
        "session_ref": provision.session_ref,
        "tools": provision.tools,
        "active": Instant::now() < provision.expires_at,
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
    let provision = {
        let r7 = state.r7.lock().expect("r7 state");
        match r7.provisions.get(&id) {
            Some(provision) if Instant::now() < provision.expires_at => provision.clone(),
            Some(_) => return fail(PortError::permission_required("provision истёк")),
            None => return fail(PortError::new(ErrorCode::NotFound, "provision не найден")),
        }
    };
    if !state.r7_grant_allows("tool.provide", &session_scope(&provision.session_ref)) {
        return fail(PortError::permission_required(
            "grant tool.provide отозван; вызов отклонён",
        ));
    }
    let text = match body.arguments.get("text").and_then(Value::as_str) {
        Some(text) if !text.is_empty() && text.len() <= MAX_TOOL_ARGUMENT => text,
        _ => {
            return fail(PortError::invalid_input(
                "arguments.text обязателен и ограничен",
            ));
        }
    };
    match mcp_tools_call(&id, text) {
        Ok(result) => Json(json!({
            "result": result,
            "protocol": "mcp-jsonrpc-2",
            "native": "NOT_VERIFIED"
        }))
        .into_response(),
        Err(error) => fail(error),
    }
}

fn mcp_tools_call(call_id: &str, text: &str) -> Result<Value, PortError> {
    let request = json!({
        "jsonrpc": "2.0",
        "id": call_id,
        "method": "tools/call",
        "params": { "name": "echo", "arguments": { "text": text } }
    });
    let wire = serde_json::to_string(&request)
        .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?;
    let parsed: Value = serde_json::from_str(&wire)
        .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?;
    let name = parsed
        .pointer("/params/name")
        .and_then(Value::as_str)
        .ok_or_else(|| PortError::new(ErrorCode::EngineError, "MCP request без tool name"))?;
    let argument = parsed
        .pointer("/params/arguments/text")
        .and_then(Value::as_str)
        .ok_or_else(|| PortError::invalid_input("MCP arguments.text отсутствует"))?;
    if name != "echo" || argument.len() > MAX_TOOL_ARGUMENT {
        return Err(PortError::unsupported("MCP tool не поддержан"));
    }
    Ok(json!({
        "content": [{ "type": "text", "text": argument }],
        "isError": false
    }))
}

async fn unprovide(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let removed = state.r7.lock().expect("r7 state").provisions.remove(&id);
    match removed {
        Some(_) => Json(json!({ "removed": true, "id": id })).into_response(),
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
