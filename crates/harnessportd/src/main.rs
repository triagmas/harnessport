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
            "--help" | "-h" => {
                println!(
                    "harnessportd --bind 127.0.0.1:41801 --state <каталог> \
                     [--watch-manifest <manifest.json> --watch-environment <env> \
                     --watch-installation <id> [--watch-engine dsh]]"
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
    let router = harnessportd::daemon_router(
        state,
        harnessportd::http::trusted_helper_roots_from_env(),
        std::env::var("HARNESSPORT_ALLOW_BOOT").is_ok_and(|value| value == "1"),
    );
    axum::serve(listener, router).await.map_err(|error| {
        PortError::new(
            harnessport_protocol::errors::ErrorCode::EngineError,
            error.to_string(),
        )
    })
}
