//! HarnessPort Core daemon (R1): только loopback, только headless API.
//!
//! Запуск: `harnessportd --bind 127.0.0.1:41801 --state <каталог>`.
//! Токен создаётся в каталоге состояния (0600) и не печатается.

use harnessport_core::api::{CoreState, build_router, ensure_loopback};
use harnessport_protocol::errors::PortError;
use std::net::SocketAddr;
use std::path::PathBuf;
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> Result<(), PortError> {
    let mut bind: SocketAddr = "127.0.0.1:41801".parse().expect("адрес по умолчанию");
    let mut state_dir: Option<PathBuf> = None;
    let mut arguments = std::env::args().skip(1);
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
            "--help" | "-h" => {
                println!("harnessportd --bind 127.0.0.1:41801 --state <каталог>");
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
    axum::serve(listener, build_router(state))
        .await
        .map_err(|error| {
            PortError::new(
                harnessport_protocol::errors::ErrorCode::EngineError,
                error.to_string(),
            )
        })
}
