//! HarnessPort Core daemon (R1): только loopback, только headless API.
//!
//! Запуск: `harnessportd --bind 127.0.0.1:41801 --state <каталог>`.
//! Токен создаётся в каталоге состояния (0600) и не печатается.

use harnessport_core::api::{CoreState, WatchBinding, ensure_loopback};
use harnessport_core::grants::{Grant, GrantScope, GrantStore};
use harnessport_protocol::errors::PortError;
use harnessport_protocol::identity::EnvironmentId;
use harnessport_protocol::identity::{EnvironmentDescriptor, SessionRef};
use std::net::SocketAddr;
use std::path::PathBuf;
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> Result<(), PortError> {
    let mut arguments = std::env::args().skip(1);
    if let Some(first) = arguments.next() {
        if first == "doctor" {
            return run_doctor(arguments.collect()).await;
        }
        return run_daemon(first, arguments.collect()).await;
    }
    run_daemon(String::new(), Vec::new()).await
}

async fn run_doctor(arguments: Vec<String>) -> Result<(), PortError> {
    let mut read_only = false;
    let mut json = false;
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut index = 0;
    while index < arguments.len() {
        match arguments[index].as_str() {
            "--read-only" => read_only = true,
            "--json" => json = true,
            "--root" => {
                index += 1;
                let value = arguments.get(index).ok_or_else(|| {
                    PortError::new(
                        harnessport_protocol::errors::ErrorCode::EngineError,
                        "--root требует путь",
                    )
                })?;
                roots.push(PathBuf::from(value));
            }
            other => {
                return Err(PortError::new(
                    harnessport_protocol::errors::ErrorCode::EngineError,
                    format!("неизвестный аргумент doctor: {other}"),
                ));
            }
        }
        index += 1;
    }
    if !read_only {
        return Err(PortError::new(
            harnessport_protocol::errors::ErrorCode::PermissionRequired,
            "doctor требует --read-only",
        ));
    }
    let report = harnessportd::doctor_report(roots, json).await?;
    println!("{report}");
    Ok(())
}

async fn run_daemon(first: String, rest: Vec<String>) -> Result<(), PortError> {
    let mut bind: SocketAddr = "127.0.0.1:41801".parse().expect("адрес по умолчанию");
    let mut state_dir: Option<PathBuf> = None;
    let mut watch_manifest: Option<PathBuf> = None;
    let mut watch_environment: Option<String> = None;
    let mut watch_installation: Option<String> = None;
    let mut watch_engine: Option<String> = None;
    let mut r7_config: Option<PathBuf> = None;
    let mut r8a_config: Option<PathBuf> = None;
    let mut r8b_config: Option<PathBuf> = None;
    let mut r9_ui = false;
    let mut arguments = std::iter::once(first)
        .chain(rest)
        .filter(|item| !item.is_empty());
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--bind" => {
                let value = arguments.next().ok_or_else(|| {
                    PortError::new(
                        harnessport_protocol::errors::ErrorCode::EngineError,
                        "--bind требует адрес",
                    )
                })?;
                bind = value.parse().map_err(|error| {
                    PortError::new(
                        harnessport_protocol::errors::ErrorCode::EngineError,
                        format!("--bind {value}: {error}"),
                    )
                })?;
            }
            "--state" => {
                let value = arguments.next().ok_or_else(|| {
                    PortError::new(
                        harnessport_protocol::errors::ErrorCode::EngineError,
                        "--state требует каталог",
                    )
                })?;
                state_dir = Some(PathBuf::from(value));
            }
            "--r7-config" => {
                let value = arguments.next().ok_or_else(|| {
                    PortError::new(
                        harnessport_protocol::errors::ErrorCode::EngineError,
                        "--r7-config требует путь",
                    )
                })?;
                r7_config = Some(PathBuf::from(value));
            }
            "--r8a-config" => {
                let value = arguments.next().ok_or_else(|| {
                    PortError::new(
                        harnessport_protocol::errors::ErrorCode::EngineError,
                        "--r8a-config требует путь",
                    )
                })?;
                r8a_config = Some(PathBuf::from(value));
            }
            "--r8b-config" => {
                let value = arguments.next().ok_or_else(|| {
                    PortError::new(
                        harnessport_protocol::errors::ErrorCode::EngineError,
                        "--r8b-config требует путь",
                    )
                })?;
                r8b_config = Some(PathBuf::from(value));
            }
            "--watch-manifest" => {
                let value = arguments.next().ok_or_else(|| {
                    PortError::new(
                        harnessport_protocol::errors::ErrorCode::EngineError,
                        "--watch-manifest требует путь",
                    )
                })?;
                watch_manifest = Some(PathBuf::from(value));
            }
            "--watch-environment" => {
                let value = arguments.next().ok_or_else(|| {
                    PortError::new(
                        harnessport_protocol::errors::ErrorCode::EngineError,
                        "--watch-environment требует id",
                    )
                })?;
                watch_environment = Some(value);
            }
            "--watch-installation" => {
                let value = arguments.next().ok_or_else(|| {
                    PortError::new(
                        harnessport_protocol::errors::ErrorCode::EngineError,
                        "--watch-installation требует id",
                    )
                })?;
                watch_installation = Some(value);
            }
            "--watch-engine" => {
                let value = arguments.next().ok_or_else(|| {
                    PortError::new(
                        harnessport_protocol::errors::ErrorCode::EngineError,
                        "--watch-engine требует id",
                    )
                })?;
                watch_engine = Some(value);
            }
            "--r9-ui" => {
                r9_ui = true;
            }
            "--help" | "-h" => {
                println!(
                    "harnessportd --bind 127.0.0.1:41801 --state <каталог> \
                     [--r9-ui] [--watch-manifest <manifest.json> --watch-environment <env> \
                     --watch-installation <id> [--watch-engine dsh]] \
                     [--r7-config <operator.json>] [--r8b-config <operator.json>]"
                );
                return Ok(());
            }
            other => {
                return Err(PortError::new(
                    harnessport_protocol::errors::ErrorCode::EngineError,
                    format!("неизвестный аргумент {other}"),
                ));
            }
        }
    }

    let bind = ensure_loopback(bind)?;
    let state_dir = match state_dir {
        Some(value) => value,
        // Не cwd: относительный каталог легко попадает в git или в чужой проект.
        None => harnessport_core::auth::CoreAuth::default_state_dir()?,
    };
    let state = CoreState::new(&state_dir)?;
    let has_r7 = r7_config.is_some();
    let has_r8b = r8b_config.is_some();
    if let Some(path) = r7_config {
        load_r7_config(&state, &path).await?;
        state.recover_r7_tasks_at_startup()?;
    }
    if let Some(path) = r8b_config {
        // Strict validation happens before any SSH spawn. Empty config means
        // all R8b operations are denied.
        let config = harnessport_core::remote::load_r8b_config(&path)?;
        state.set_r8b_config(config);
    }
    if has_r7 || has_r8b {
        // Explicit auto_connect hosts only; offline hosts are simply skipped
        // by R7 discovery.
        state.start_r8b_auto_connect().await;
        state.discover_r7().await?;
    }
    match (watch_manifest, watch_environment, watch_installation) {
        (Some(manifest), Some(environment), Some(installation)) => {
            let environment_id = EnvironmentId::new(environment).map_err(|error| {
                PortError::new(
                    harnessport_protocol::errors::ErrorCode::EngineError,
                    format!("--watch-environment: {error}"),
                )
            })?;
            state.set_watch_binding(Some(WatchBinding {
                manifest,
                environment_id,
                installation_id: installation,
                engine_id: watch_engine.unwrap_or_else(|| "dsh".to_string()),
            }));
        }
        (None, None, None) => {
            if watch_engine.is_some() {
                return Err(PortError::new(
                    harnessport_protocol::errors::ErrorCode::EngineError,
                    "--watch-engine задан без --watch-manifest/--watch-environment/--watch-installation",
                ));
            }
        }
        _ => {
            return Err(PortError::new(
                harnessport_protocol::errors::ErrorCode::EngineError,
                "watch-конфигурация неполная: нужны --watch-manifest, --watch-environment, --watch-installation",
            ));
        }
    }
    if let Some(path) = r8a_config {
        let config = harnessportd::load_r8a_config(&path)?;
        let test_mode = config.runtime_test_mode.is_some();
        state.set_r8a_config(config);
        if test_mode {
            eprintln!(
                "r8a: включён ограниченный runtime_test_mode для disposable-тестов \
                 (НЕ production certification; production default-deny сохранён); \
                 перед каждой мутацией проверяются immutable plan/identity; каждая мутация \
                 исполняется только через approve с точным plan_digest"
            );
        }
    }
    if let Err(error) = harnessportd::refresh_inventory(&state).await {
        eprintln!("discovery при старте: {error}");
    }
    let listener = TcpListener::bind(bind).await.map_err(|error| {
        PortError::new(
            harnessport_protocol::errors::ErrorCode::EngineError,
            format!("bind {bind}: {error}"),
        )
    })?;
    let address = listener.local_addr().map_err(|error| {
        PortError::new(
            harnessport_protocol::errors::ErrorCode::EngineError,
            error.to_string(),
        )
    })?;
    println!(
        "harnessportd listening http://{address}/v1 (state={})",
        state_dir.display()
    );
    let router = harnessportd::daemon_router_with_ui(
        state,
        harnessportd::http::trusted_helper_roots_from_env(),
        std::env::var("HARNESSPORT_ALLOW_BOOT").is_ok_and(|value| value == "1"),
        r9_ui,
    );
    axum::serve(listener, router).await.map_err(|error| {
        PortError::new(
            harnessport_protocol::errors::ErrorCode::EngineError,
            error.to_string(),
        )
    })
}

/// Operator-owned default-deny R7 config. Никаких grant/executable от клиента.
async fn load_r7_config(state: &CoreState, path: &std::path::Path) -> Result<(), PortError> {
    let text = std::fs::read_to_string(path).map_err(|error| {
        PortError::new(
            harnessport_protocol::errors::ErrorCode::EngineError,
            format!("--r7-config чтение: {error}"),
        )
    })?;
    let value: serde_json::Value = serde_json::from_str(&text).map_err(|error| {
        PortError::new(
            harnessport_protocol::errors::ErrorCode::EngineError,
            format!("--r7-config JSON: {error}"),
        )
    })?;
    let mut bindings = Vec::new();
    for item in value
        .get("bindings")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        let manifest = item
            .get("manifest")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| PortError::permission_required("binding.manifest обязателен"))?;
        let environment = item
            .get("environment_id")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| PortError::permission_required("binding.environment_id обязателен"))?;
        let installation = item
            .get("installation_id")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| PortError::permission_required("binding.installation_id обязателен"))?;
        let engine = item
            .get("engine_id")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| PortError::permission_required("binding.engine_id обязателен"))?;
        if !std::path::Path::new(manifest).is_file() {
            return Err(PortError::permission_required(format!(
                "binding.manifest не файл: {manifest}"
            )));
        }
        bindings.push(WatchBinding {
            manifest: PathBuf::from(manifest),
            environment_id: EnvironmentId::new(environment).map_err(|error| {
                PortError::permission_required(format!("binding.environment_id: {error}"))
            })?,
            installation_id: installation.to_string(),
            engine_id: engine.to_string(),
        });
    }
    let mut environments = Vec::new();
    for item in value
        .get("environments")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        let environment: EnvironmentDescriptor = serde_json::from_value(item)
            .map_err(|error| PortError::permission_required(format!("environment: {error}")))?;
        environments.push(environment);
    }
    let mut grants = Vec::new();
    let now = std::time::SystemTime::now();
    for item in value
        .get("grants")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        let id = item
            .get("id")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| PortError::permission_required("grant.id обязателен"))?;
        let permission = item
            .get("permission")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| PortError::permission_required("grant.permission обязателен"))?;
        let scope_value = item
            .get("scope")
            .cloned()
            .ok_or_else(|| PortError::permission_required("grant.scope обязателен"))?;
        let environment = scope_value
            .get("environment_id")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| {
                PortError::permission_required("grant.scope.environment_id обязателен")
            })?;
        let session_ref: Option<SessionRef> = scope_value
            .get("session_ref")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|error| {
                PortError::permission_required(format!("grant.session_ref: {error}"))
            })?;
        let scope = GrantScope {
            environment_id: EnvironmentId::new(environment).map_err(|error| {
                PortError::permission_required(format!("grant.environment_id: {error}"))
            })?,
            installation_id: scope_value
                .get("installation_id")
                .and_then(serde_json::Value::as_str)
                .map(ToString::to_string),
            engine_id: scope_value
                .get("engine_id")
                .and_then(serde_json::Value::as_str)
                .map(ToString::to_string),
            session_ref,
            task_id: scope_value
                .get("task_id")
                .and_then(serde_json::Value::as_str)
                .map(ToString::to_string),
        };
        scope.validate()?;
        if !bindings.iter().any(|binding| {
            binding.environment_id == scope.environment_id
                && scope
                    .installation_id
                    .as_deref()
                    .map(|value| value == binding.installation_id)
                    .unwrap_or(true)
                && scope
                    .engine_id
                    .as_deref()
                    .map(|value| value == binding.engine_id)
                    .unwrap_or(true)
        }) {
            return Err(PortError::permission_required(
                "grant scope не соответствует ни одному operator binding",
            ));
        }
        let expires_ms = item
            .get("expires_at_unix_ms")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| PortError::permission_required("grant.expires_at_unix_ms обязателен"))?;
        let expires_at = std::time::UNIX_EPOCH + std::time::Duration::from_millis(expires_ms);
        if expires_at <= now {
            return Err(PortError::permission_required(format!(
                "grant {id} уже истёк"
            )));
        }
        grants.push(Grant {
            id: id.to_string(),
            permission: permission.to_string(),
            scope,
            expires_at,
        });
    }
    if let Some(server) = value.get("mcp_server").and_then(serde_json::Value::as_str) {
        if !std::path::Path::new(server).is_file() {
            return Err(PortError::permission_required(format!(
                "mcp_server не файл: {server}"
            )));
        }
        state.set_r7_mcp_server(PathBuf::from(server));
    }
    if value
        .get("fixture_approvals")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
    {
        state.enable_r7_fixture_approvals();
    }
    state.set_r7_bindings(bindings);
    state.set_r7_environments(environments);
    state.set_r7_grants(GrantStore::from(grants));
    Ok(())
}
