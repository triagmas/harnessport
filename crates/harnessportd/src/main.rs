//! HarnessPort Core daemon (R1): только loopback, только headless API.
//!
//! Запуск: `harnessportd --bind 127.0.0.1:41801 --state <каталог>`.
//! Токен создаётся в каталоге состояния (0600) и не печатается.

use harnessport_core::api::{CoreState, WatchBinding, ensure_loopback};
use harnessport_protocol::errors::PortError;
use harnessport_protocol::identity::EnvironmentId;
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
    // Занимаем loopback-порт до любых побочных эффектов (state/token/DB,
    // config load, SSH/adapter spawn): занятый порт не должен оставлять
    // мутации или запущенные дочерние процессы.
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
    // Watch-аргументы и все operator-конфиги валидируются ДО создания CoreState:
    // строгий отказ не должен оставлять state-каталог, token, DB или дочерние
    // процессы. Binding применяется к state только после успешной проверки.
    let watch_binding = match (watch_manifest, watch_environment, watch_installation) {
        (Some(manifest), Some(environment), Some(installation)) => {
            let environment_id = EnvironmentId::new(environment).map_err(|error| {
                PortError::new(
                    harnessport_protocol::errors::ErrorCode::EngineError,
                    format!("--watch-environment: {error}"),
                )
            })?;
            Some(WatchBinding {
                manifest,
                environment_id,
                installation_id: installation,
                engine_id: watch_engine.unwrap_or_else(|| "dsh".to_string()),
            })
        }
        (None, None, None) => {
            if watch_engine.is_some() {
                return Err(PortError::new(
                    harnessport_protocol::errors::ErrorCode::EngineError,
                    "--watch-engine задан без --watch-manifest/--watch-environment/--watch-installation",
                ));
            }
            None
        }
        _ => {
            return Err(PortError::new(
                harnessport_protocol::errors::ErrorCode::EngineError,
                "watch-конфигурация неполная: нужны --watch-manifest, --watch-environment, --watch-installation",
            ));
        }
    };
    let loaded_r7 = match r7_config {
        Some(path) => Some(harnessport_core::r7_config::load_r7_config_file(&path)?),
        None => None,
    };
    let loaded_r8b = match r8b_config {
        Some(path) => {
            // Strict validation happens before any SSH spawn. Empty config means
            // all R8b operations are denied.
            Some(harnessport_core::remote::load_r8b_config(&path)?)
        }
        None => None,
    };
    let loaded_r8a = match r8a_config {
        Some(path) => Some(harnessportd::load_r8a_config(&path)?),
        None => None,
    };
    let has_r7 = loaded_r7.is_some();
    let has_r8b = loaded_r8b.is_some();
    let state = CoreState::new(&state_dir)?;
    if let Some(loaded) = loaded_r7 {
        apply_r7_config(&state, loaded);
    }
    if let Some(config) = loaded_r8b {
        state.set_r8b_config(config)?;
    }
    if has_r7 || has_r8b {
        // Durable recovery выполняется для всех поддерживаемых конфигураций
        // до discovery/auto-connect и до новых операций.
        state.recover_r7_tasks_at_startup()?;
        // Explicit auto_connect hosts only; offline hosts are simply skipped
        // by R7 discovery.
        state.start_r8b_auto_connect().await;
        state.discover_r7().await?;
    }
    if watch_binding.is_some() {
        state.set_watch_binding(watch_binding);
    }
    if let Some(config) = loaded_r8a {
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
fn apply_r7_config(state: &CoreState, loaded: harnessport_core::r7_config::LoadedR7Config) {
    if let Some(server) = loaded.mcp_server {
        state.set_r7_mcp_server(server);
    }
    if loaded.fixture_approvals {
        state.enable_r7_fixture_approvals();
    }
    // Apply bindings/grants/environments under one logical config; setters
    // bump generation, so set all fields before any discovery starts.
    state.set_r7_binding_envs(loaded.binding_envs);
    state.set_r7_bindings(loaded.bindings);
    state.set_r7_environments(loaded.environments);
    state.set_r7_grants(loaded.grants);
}
