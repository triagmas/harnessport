//! HTTP-маршруты Connector lifecycle: connect привязан к выбранной среде.

use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::post,
};
use harnessport_protocol::identity::EnvironmentId;

use crate::{connect_environment, disconnect_environment};

/// Маршруты, которые daemon добавляет к Core API.
pub fn connector_router(state: harnessport_core::api::CoreState) -> Router {
    Router::new()
        .route("/v1/environments/{id}/connect", post(connect_request))
        .route("/v1/environments/{id}/disconnect", post(disconnect_request))
        .with_state(state)
}

fn bearer(headers: &HeaderMap) -> &str {
    headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or_default()
}

/// Доверенные корни helper-путей задаёт оператор daemon, не клиент.
fn trusted_helper_roots() -> Vec<std::path::PathBuf> {
    std::env::var_os("HARNESSPORT_TRUSTED_HELPER_ROOTS")
        .map(|value| std::env::split_paths(&value).collect())
        .unwrap_or_default()
}

#[derive(serde::Deserialize)]
pub struct ConnectBody {
    pub helper: std::path::PathBuf,
    #[serde(default, rename = "allowBoot")]
    pub allow_boot: bool,
}

fn internal(error: harnessport_protocol::errors::PortError) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
}

pub async fn connect_request(
    State(state): State<harnessport_core::api::CoreState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<ConnectBody>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    if !state.auth.accepts(bearer(&headers)) {
        return Err((StatusCode::UNAUTHORIZED, "unauthorized".to_string()));
    }
    let environment_id =
        EnvironmentId::new(id).map_err(|error| (StatusCode::BAD_REQUEST, error.to_string()))?;
    let grant = harnessport_environments::wsl::ConnectorGrant {
        environment_id,
        allow_connect: true,
        allow_boot: body.allow_boot,
        trusted_helper_roots: trusted_helper_roots(),
    };
    let info = connect_environment(&state, &grant, &body.helper)
        .await
        .map_err(internal)?;
    Ok(Json(info))
}

pub async fn disconnect_request(
    State(state): State<harnessport_core::api::CoreState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<StatusCode, (StatusCode, String)> {
    if !state.auth.accepts(bearer(&headers)) {
        return Err((StatusCode::UNAUTHORIZED, "unauthorized".to_string()));
    }
    let environment_id =
        EnvironmentId::new(id).map_err(|error| (StatusCode::BAD_REQUEST, error.to_string()))?;
    disconnect_environment(&state, &environment_id)
        .await
        .map_err(internal)?;
    Ok(StatusCode::NO_CONTENT)
}
