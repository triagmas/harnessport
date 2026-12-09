//! HTTP-маршруты Connector lifecycle: connect привязан к выбранной среде.

use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::post,
};
use harnessport_protocol::identity::EnvironmentId;

use crate::{connect_environment, disconnect_environment};

/// Состояние HTTP-слоя: Core + доверенные корни, заданные оператором.
#[derive(Clone)]
struct ConnectorState {
    core: harnessport_core::api::CoreState,
    trusted_roots: Vec<std::path::PathBuf>,
    allow_boot: bool,
}

/// Маршруты, которые daemon добавляет к Core API.
pub fn connector_router(
    state: harnessport_core::api::CoreState,
    trusted_roots: Vec<std::path::PathBuf>,
    allow_boot: bool,
) -> Router {
    Router::new()
        .route("/v1/environments/{id}/connect", post(connect_request))
        .route("/v1/environments/{id}/disconnect", post(disconnect_request))
        .route("/v1/environments/{id}/request", post(request_route))
        .with_state(ConnectorState {
            core: state,
            trusted_roots,
            allow_boot,
        })
}

fn bearer(headers: &HeaderMap) -> &str {
    headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or_default()
}

/// Доверенные пути задаёт оператор daemon, не клиент: для host — корни,
/// для WSL — точные approved helper-пути.
pub fn trusted_helper_roots_from_env() -> Vec<std::path::PathBuf> {
    std::env::var_os("HARNESSPORT_TRUSTED_HELPER_ROOTS")
        .map(|value| std::env::split_paths(&value).collect())
        .unwrap_or_default()
}

#[derive(serde::Deserialize)]
pub struct ConnectBody {
    pub helper: std::path::PathBuf,
}

#[derive(serde::Deserialize)]
pub struct RequestBody {
    pub method: String,
    #[serde(default)]
    pub params: serde_json::Value,
}

fn internal(error: harnessport_protocol::errors::PortError) -> (StatusCode, String) {
    let status = match error.code {
        harnessport_protocol::errors::ErrorCode::SessionNotFound
        | harnessport_protocol::errors::ErrorCode::NotFound => StatusCode::NOT_FOUND,
        harnessport_protocol::errors::ErrorCode::PermissionRequired => StatusCode::FORBIDDEN,
        harnessport_protocol::errors::ErrorCode::InvalidInput => StatusCode::BAD_REQUEST,
        harnessport_protocol::errors::ErrorCode::Conflict => StatusCode::CONFLICT,
        harnessport_protocol::errors::ErrorCode::Timeout => StatusCode::GATEWAY_TIMEOUT,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (status, error.to_string())
}

async fn connect_request(
    State(state): State<ConnectorState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<ConnectBody>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    if !state.core.auth.accepts(bearer(&headers)) {
        return Err((StatusCode::UNAUTHORIZED, "unauthorized".to_string()));
    }
    let environment_id =
        EnvironmentId::new(id).map_err(|error| (StatusCode::BAD_REQUEST, error.to_string()))?;
    let grant = harnessport_environments::wsl::ConnectorGrant {
        environment_id,
        allow_connect: true,
        allow_boot: state.allow_boot,
        trusted_helper_roots: state.trusted_roots.clone(),
    };
    let info = connect_environment(&state.core, &grant, &body.helper)
        .await
        .map_err(internal)?;
    Ok(Json(info))
}

async fn disconnect_request(
    State(state): State<ConnectorState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<StatusCode, (StatusCode, String)> {
    if !state.core.auth.accepts(bearer(&headers)) {
        return Err((StatusCode::UNAUTHORIZED, "unauthorized".to_string()));
    }
    let environment_id =
        EnvironmentId::new(id).map_err(|error| (StatusCode::BAD_REQUEST, error.to_string()))?;
    disconnect_environment(&state.core, &environment_id)
        .await
        .map_err(internal)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Scoped request/response в активную сессию среды.
async fn request_route(
    State(state): State<ConnectorState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<RequestBody>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    if !state.core.auth.accepts(bearer(&headers)) {
        return Err((StatusCode::UNAUTHORIZED, "unauthorized".to_string()));
    }
    let environment_id =
        EnvironmentId::new(id).map_err(|error| (StatusCode::BAD_REQUEST, error.to_string()))?;
    if !matches!(
        body.method.as_str(),
        "environment.info" | "environment.probe"
    ) {
        return Err((
            StatusCode::BAD_REQUEST,
            "method вне scoped allowlist environment.info|environment.probe".to_string(),
        ));
    }
    let session = state
        .core
        .connectors
        .session(&environment_id)
        .ok_or_else(|| (StatusCode::NOT_FOUND, "активной сессии нет".to_string()))?;
    let outcome = {
        let mut guard = session.lock().await;
        guard.request(&body.method, body.params).await
    };
    match outcome {
        Ok(value) => Ok(Json(value)),
        Err(error) => {
            let disconnected = error.code == harnessport_protocol::errors::ErrorCode::Disconnected;
            if disconnected {
                // Crash/EOF: удаляем слот, только если это та же сессия.
                state
                    .core
                    .connectors
                    .remove_if_same(&environment_id, &session);
            }
            let status = if disconnected {
                StatusCode::SERVICE_UNAVAILABLE
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            };
            Err((status, error.to_string()))
        }
    }
}
