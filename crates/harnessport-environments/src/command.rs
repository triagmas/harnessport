//! Bounded CommandRunner: argv без shell, таймаут, лимит вывода, безопасное env.

use async_trait::async_trait;
use harnessport_protocol::errors::{ErrorCode, PortError};
use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::Path;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};

/// Результат выполнения команды.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    /// Код завершения.
    pub status: i32,
    /// stdout, не больше лимита.
    pub stdout: Vec<u8>,
    /// stdout достиг лимита.
    pub truncated: bool,
}

/// Fakeable запуск внешних команд. Реализации не используют shell.
#[async_trait]
pub trait CommandRunner: Send + Sync {
    /// Запускает `executable` с `argv`.
    async fn run(
        &self,
        executable: &Path,
        argv: &[OsString],
        timeout: Duration,
        max_bytes: usize,
    ) -> Result<CommandOutput, PortError>;
}

/// Системный runner.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemCommandRunner;

impl SystemCommandRunner {
    fn prepare(executable: &Path, argv: &[OsString]) -> Command {
        let mut command = Command::new(executable);
        command
            .args(argv)
            .env_clear()
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        for name in ["PATH", "SystemRoot", "SystemDrive", "WINDIR", "PATHEXT"] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        #[cfg(not(windows))]
        for name in ["PATH", "HOME", "LANG", "LC_ALL"] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        command
    }
}

async fn read_bounded<R: tokio::io::AsyncRead + Unpin>(
    reader: R,
    limit: usize,
) -> std::io::Result<(Vec<u8>, bool)> {
    let mut buffer = Vec::new();
    // +1 байт: ровно лимит — валидный вывод, больше — усечение.
    let mut limited = reader.take(limit as u64 + 1);
    limited.read_to_end(&mut buffer).await?;
    let truncated = buffer.len() > limit;
    buffer.truncate(limit);
    Ok((buffer, truncated))
}

async fn collect(child: &mut Child, max_bytes: usize) -> std::io::Result<(CommandOutput, bool)> {
    let stdout = child.stdout.take().expect("stdout piped");
    let stderr = child.stderr.take().expect("stderr piped");
    // stdout и stderr читаются параллельно: полный stderr не блокирует child.
    let (out, err) = tokio::join!(
        read_bounded(stdout, max_bytes),
        read_bounded(stderr, max_bytes)
    );
    let (stdout, stdout_truncated) = out?;
    let (_stderr, stderr_truncated) = err?;
    let truncated = stdout_truncated || stderr_truncated;
    let status = child.wait().await?;
    Ok((
        CommandOutput {
            status: status.code().unwrap_or(-1),
            stdout,
            truncated,
        },
        truncated,
    ))
}

#[async_trait]
impl CommandRunner for SystemCommandRunner {
    async fn run(
        &self,
        executable: &Path,
        argv: &[OsString],
        timeout: Duration,
        max_bytes: usize,
    ) -> Result<CommandOutput, PortError> {
        let mut child = Self::prepare(executable, argv).spawn().map_err(|error| {
            let code = match error.kind() {
                ErrorKind::NotFound => ErrorCode::NotInstalled,
                ErrorKind::PermissionDenied => ErrorCode::PermissionRequired,
                _ => ErrorCode::EngineError,
            };
            PortError::new(code, format!("не удалось запустить helper: {error}"))
        })?;
        match tokio::time::timeout(timeout, collect(&mut child, max_bytes)).await {
            Ok(Ok((_, true))) => Err(PortError::new(
                ErrorCode::EngineError,
                format!("helper превысил лимит вывода {max_bytes} байт"),
            )),
            Ok(Ok((output, false))) => Ok(output),
            Ok(Err(error)) => Err(PortError::new(
                ErrorCode::EngineError,
                format!("ошибка чтения вывода helper: {error}"),
            )),
            Err(_) => {
                // Reaping: kill и wait, чтобы не оставлять zombie.
                let _ = child.kill().await;
                let _ = child.wait().await;
                Err(PortError::new(
                    ErrorCode::EngineError,
                    format!("helper превысил таймаут {} мс", timeout.as_millis()),
                ))
            }
        }
    }
}
