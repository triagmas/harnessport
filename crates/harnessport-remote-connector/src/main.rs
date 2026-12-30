use harnessport_protocol::errors::{ErrorCode, PortError};
use std::path::PathBuf;

#[tokio::main]
async fn main() -> Result<(), PortError> {
    let mut args = std::env::args().skip(1);
    let mut config: Option<PathBuf> = None;
    let mut stdio = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--config" => {
                let Some(value) = args.next() else {
                    return Err(PortError::invalid_input("--config требует путь"));
                };
                config = Some(PathBuf::from(value));
            }
            "--stdio" => stdio = true,
            "--help" | "-h" => {
                println!("harnessport-remote-connector --config <absolute.json> --stdio");
                return Ok(());
            }
            other => {
                return Err(PortError::new(
                    ErrorCode::InvalidInput,
                    format!("неизвестный аргумент: {other}"),
                ));
            }
        }
    }
    let Some(config) = config else {
        return Err(PortError::invalid_input("требуется --config"));
    };
    if !stdio {
        return Err(PortError::invalid_input("требуется --stdio"));
    }
    harnessport_remote_connector::serve_stdio(&config).await
}
