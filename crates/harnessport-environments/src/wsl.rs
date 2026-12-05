//! WSL discovery: остановленные distro перечисляются без запуска.
//!
//! Вывод `wsl.exe --list --verbose` бывает UTF-16LE с BOM и CRLF; статус
//! неизвестной локализации даёт `unknown`, а не ошибку.

use crate::{CommandRunner, DiscoveryScope, stable_environment_id};
use async_trait::async_trait;
use harnessport_protocol::errors::{ErrorCode, PortError};
use harnessport_protocol::identity::{
    EnvironmentDescriptor, EnvironmentId, EnvironmentKind, EnvironmentState, HostOs,
};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

const LIST_TIMEOUT: Duration = Duration::from_secs(10);
const LIST_LIMIT: usize = 256 * 1024;

/// Распознанный дистрибутив WSL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WslDistro {
    /// Имя дистрибутива.
    pub name: String,
    /// Состояние.
    pub state: EnvironmentState,
    /// Исходная строка состояния (может быть локализована).
    pub raw_state: String,
    /// Версия WSL, если распознана.
    pub version: Option<u32>,
}

/// Декодирует UTF-16LE/BOM/CRLF и обычный UTF-8.
pub fn decode_wsl_output(bytes: &[u8]) -> String {
    let utf16_without_bom =
        bytes.len() % 2 == 0 && !bytes.is_empty() && bytes.chunks_exact(2).any(|pair| pair[1] == 0);
    let text = if bytes.starts_with(&[0xFF, 0xFE])
        || (bytes.len() > 1 && bytes[0] == 0)
        || utf16_without_bom
    {
        let body = bytes.strip_prefix(&[0xFF, 0xFE]).unwrap_or(bytes);
        let mut units = Vec::with_capacity(body.len() / 2);
        for pair in body.chunks_exact(2) {
            units.push(u16::from_le_bytes([pair[0], pair[1]]));
        }
        String::from_utf16_lossy(&units)
    } else {
        let body = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
        String::from_utf8_lossy(body).into_owned()
    };
    text.replace("\r\n", "\n").replace('\u{feff}', "")
}

/// Разбирает вывод `--list --verbose`.
pub fn parse_wsl_verbose(text: &str) -> Result<Vec<WslDistro>, PortError> {
    let mut distros = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.to_ascii_uppercase().starts_with("NAME") {
            continue;
        }
        let mut tokens: Vec<&str> = trimmed.split_whitespace().collect();
        if tokens.is_empty() {
            continue;
        }
        let mut first = tokens.remove(0);
        if first == "*" {
            if tokens.is_empty() {
                continue;
            }
            first = tokens.remove(0);
        } else {
            first = first.trim_start_matches('*');
        }
        if first.is_empty() {
            continue;
        }
        // Локализованный заголовок не содержит числовой версии — пропуск.
        if !tokens.iter().any(|token| token.parse::<u32>().is_ok()) {
            continue;
        }
        let version = match tokens.last() {
            Some(token) if token.chars().all(|symbol| symbol.is_ascii_digit()) => {
                let parsed = token.parse::<u32>().unwrap_or_default();
                tokens.pop();
                Some(parsed)
            }
            _ => None,
        };
        let raw_state = tokens.join(" ");
        let state = match raw_state.to_ascii_lowercase().as_str() {
            "running" => EnvironmentState::Online,
            "stopped" | "installed" | "не запущено" => EnvironmentState::Offline,
            _ => EnvironmentState::Unknown,
        };
        distros.push(WslDistro {
            name: first.to_string(),
            state,
            raw_state,
            version,
        });
    }
    Ok(distros)
}

/// Живая сессия connector: только собственный child.
pub struct ConnectorSession {
    child: tokio::process::Child,
    stdin: Option<tokio::process::ChildStdin>,
    stdout: Option<tokio::io::BufReader<tokio::process::ChildStdout>>,
    /// Среда сессии.
    pub environment_id: EnvironmentId,
    next_id: u64,
}

impl std::fmt::Debug for ConnectorSession {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ConnectorSession")
            .field("environment_id", &self.environment_id)
            .finish_non_exhaustive()
    }
}

impl ConnectorSession {
    /// Создаёт сессию из child.
    pub fn new(mut child: tokio::process::Child, environment_id: EnvironmentId) -> Self {
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().map(tokio::io::BufReader::new);
        Self {
            child,
            stdin,
            stdout,
            environment_id,
            next_id: 2,
        }
    }

    /// Bounded handshake: initialize с лимитом кадра и таймаутом.
    pub async fn initialize(&mut self) -> Result<serde_json::Value, PortError> {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let request = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"protocolVersion": "1"}
        });
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| PortError::new(ErrorCode::Disconnected, "helper stdin недоступен"))?;
        let stdout = self
            .stdout
            .as_mut()
            .ok_or_else(|| PortError::new(ErrorCode::Disconnected, "helper stdout недоступен"))?;
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let mut frame = serde_json::to_vec(&request)
                .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?;
            frame.push(b'\n');
            stdin
                .write_all(&frame)
                .await
                .map_err(|error| PortError::new(ErrorCode::Disconnected, error.to_string()))?;
            stdin
                .flush()
                .await
                .map_err(|error| PortError::new(ErrorCode::Disconnected, error.to_string()))?;
            // Ограничение кадра проверяется до накопления: не более 64 KiB.
            const MAX_FRAME: usize = 64 * 1024;
            let mut line: Vec<u8> = Vec::new();
            loop {
                let chunk = stdout
                    .fill_buf()
                    .await
                    .map_err(|error| PortError::new(ErrorCode::Disconnected, error.to_string()))?;
                if chunk.is_empty() {
                    return Err(PortError::new(
                        ErrorCode::Disconnected,
                        "helper закрыл канал",
                    ));
                }
                let newline = chunk.iter().position(|byte| *byte == b'\n');
                let take = newline.map(|position| position + 1).unwrap_or(chunk.len());
                if line.len() + take > MAX_FRAME + 1 {
                    return Err(PortError::new(
                        ErrorCode::EngineError,
                        "helper превысил лимит кадра",
                    ));
                }
                line.extend_from_slice(&chunk[..take]);
                stdout.consume(take);
                if newline.is_some() {
                    break;
                }
            }
            let text = String::from_utf8_lossy(&line);
            let value: serde_json::Value = serde_json::from_str(text.trim()).map_err(|error| {
                PortError::new(ErrorCode::EngineError, format!("handshake JSON: {error}"))
            })?;
            if value.get("jsonrpc").and_then(|item| item.as_str()) != Some("2.0")
                || value.get("id").and_then(|item| item.as_i64()) != Some(1)
            {
                return Err(PortError::new(
                    ErrorCode::EngineError,
                    "handshake: неверный jsonrpc/id",
                ));
            }
            Ok(value)
        })
        .await;
        let result = match outcome {
            Ok(Ok(value)) => value,
            Ok(Err(error)) => {
                let _ = self.child.kill().await;
                return Err(error);
            }
            Err(_) => {
                let _ = self.child.kill().await;
                return Err(PortError::new(ErrorCode::Disconnected, "таймаут handshake"));
            }
        };
        let version = result
            .get("result")
            .and_then(|value| value.get("protocolVersion"))
            .and_then(|value| value.as_str())
            .unwrap_or_default();
        if version != "1" {
            return Err(PortError::new(
                ErrorCode::IncompatibleVersion,
                format!("connector protocolVersion={version}"),
            ));
        }
        Ok(result)
    }

    /// Scoped request после initialize: тот же stdio, bounded frame.
    pub async fn request(
        &mut self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, PortError> {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let id = self.next_id;
        self.next_id += 1;
        let request = serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| PortError::new(ErrorCode::Disconnected, "helper stdin недоступен"))?;
        let stdout = self
            .stdout
            .as_mut()
            .ok_or_else(|| PortError::new(ErrorCode::Disconnected, "helper stdout недоступен"))?;
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let mut frame = serde_json::to_vec(&request)
                .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?;
            frame.push(b'\n');
            stdin
                .write_all(&frame)
                .await
                .map_err(|error| PortError::new(ErrorCode::Disconnected, error.to_string()))?;
            stdin
                .flush()
                .await
                .map_err(|error| PortError::new(ErrorCode::Disconnected, error.to_string()))?;
            const MAX_FRAME: usize = 64 * 1024;
            let mut line: Vec<u8> = Vec::new();
            loop {
                let chunk = stdout
                    .fill_buf()
                    .await
                    .map_err(|error| PortError::new(ErrorCode::Disconnected, error.to_string()))?;
                if chunk.is_empty() {
                    return Err(PortError::new(
                        ErrorCode::Disconnected,
                        "helper закрыл канал",
                    ));
                }
                let newline = chunk.iter().position(|byte| *byte == b'\n');
                let take = newline.map(|position| position + 1).unwrap_or(chunk.len());
                if line.len() + take > MAX_FRAME + 1 {
                    return Err(PortError::new(
                        ErrorCode::EngineError,
                        "helper превысил лимит кадра",
                    ));
                }
                line.extend_from_slice(&chunk[..take]);
                stdout.consume(take);
                if newline.is_some() {
                    break;
                }
            }
            let text = String::from_utf8_lossy(&line);
            let value: serde_json::Value = serde_json::from_str(text.trim()).map_err(|error| {
                PortError::new(ErrorCode::EngineError, format!("response JSON: {error}"))
            })?;
            if value.get("jsonrpc").and_then(|item| item.as_str()) != Some("2.0")
                || value.get("id").and_then(|item| item.as_i64()) != Some(id as i64)
            {
                return Err(PortError::new(
                    ErrorCode::EngineError,
                    "response: неверный jsonrpc/id",
                ));
            }
            Ok(value)
        })
        .await;
        match outcome {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(error)) => Err(error),
            Err(_) => Err(PortError::new(ErrorCode::Disconnected, "таймаут request")),
        }
    }

    /// Завершает только этот child.
    pub async fn disconnect(&mut self) -> Result<(), PortError> {
        let _ = self.child.kill().await;
        self.child
            .wait()
            .await
            .map(|_| ())
            .map_err(|error| PortError::new(ErrorCode::Disconnected, error.to_string()))
    }

    /// Жив ли child.
    pub fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

/// Запуск connector. Отдельный trait нужен для проверки, что отказ не спавнит.
#[async_trait]
pub trait ConnectorSpawner: Send + Sync {
    /// Запускает argv без shell.
    async fn spawn(
        &self,
        executable: &std::path::Path,
        argv: &[OsString],
        environment_id: EnvironmentId,
    ) -> Result<ConnectorSession, PortError>;
}

/// Разрешение на connect к конкретной среде.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectorGrant {
    /// Среда, к которой разрешено подключаться.
    pub environment_id: EnvironmentId,
    /// Подключение разрешено явно.
    pub allow_connect: bool,
    /// Явно разрешён запуск остановленной среды (в остальных случаях отказ).
    pub allow_boot: bool,
    /// Корни, из которых разрешён helper.
    pub trusted_helper_roots: Vec<PathBuf>,
}

/// Провайдер WSL.
pub struct WslProvider<C: CommandRunner, S: ConnectorSpawner> {
    runner: C,
    spawner: S,
    wsl_executable: PathBuf,
    host_os: HostOs,
    known: Mutex<Vec<WslDistro>>,
    scope: Mutex<Option<DiscoveryScope>>,
}

impl<C: CommandRunner, S: ConnectorSpawner> WslProvider<C, S> {
    /// Создаёт провайдер. На не-Windows discovery возвращает Unsupported.
    pub fn new(runner: C, spawner: S, wsl_executable: PathBuf, host_os: HostOs) -> Self {
        Self {
            runner,
            spawner,
            wsl_executable,
            host_os,
            known: Mutex::new(Vec::new()),
            scope: Mutex::new(None),
        }
    }

    /// Список известных дистрибутивов из последнего discovery.
    pub fn known(&self) -> Vec<WslDistro> {
        self.known
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// Перечисляет дистрибутивы без запуска.
    pub async fn discover(
        &self,
        scope: &DiscoveryScope,
    ) -> Result<Vec<EnvironmentDescriptor>, PortError> {
        let result = self.refresh(scope).await;
        if result.is_err() {
            if let Ok(mut known) = self.known.lock() {
                known.clear();
            }
        }
        result
    }

    async fn refresh(
        &self,
        scope: &DiscoveryScope,
    ) -> Result<Vec<EnvironmentDescriptor>, PortError> {
        scope.validate()?;
        if self.host_os != HostOs::Windows {
            return Err(PortError::new(
                ErrorCode::Unsupported,
                "WSL discovery доступен только на Windows",
            ));
        }
        if !scope.allows_host(HostOs::Linux) {
            return Ok(Vec::new());
        }
        let argv = vec![OsString::from("--list"), OsString::from("--verbose")];
        let mut distros = match self
            .runner
            .run(&self.wsl_executable, &argv, LIST_TIMEOUT, LIST_LIMIT)
            .await
        {
            Ok(output) if output.status == 0 && !output.truncated => {
                let text = decode_wsl_output(&output.stdout);
                parse_wsl_verbose(&text)?
            }
            Ok(output) => {
                // Неуспешный/неполный verbose: имена без состояния, state = unknown.
                let _ = output;
                self.quiet_distros().await?
            }
            Err(_) => self.quiet_distros().await?,
        };
        {
            let mut seen = std::collections::HashSet::new();
            distros.retain(|distro| seen.insert(distro.name.clone()));
        }
        let mut descriptors: Vec<EnvironmentDescriptor> = distros
            .iter()
            .map(|distro| {
                let locator = format!("wsl://{}", distro.name);
                Ok(EnvironmentDescriptor {
                    id: stable_environment_id(HostOs::Linux, EnvironmentKind::WslDistro, &locator)?,
                    host_os: HostOs::Linux,
                    kind: EnvironmentKind::WslDistro,
                    locator,
                    state: distro.state,
                })
            })
            .collect::<Result<Vec<_>, PortError>>()?;
        {
            let mut seen = std::collections::HashSet::new();
            descriptors.retain(|descriptor| seen.insert(descriptor.id.clone()));
        }
        if let Ok(mut known) = self.known.lock() {
            *known = distros;
        }
        if let Ok(mut saved) = self.scope.lock() {
            *saved = Some(scope.clone());
        }
        Ok(descriptors)
    }

    /// Fallback: `--list --quiet` (имена, состояние неизвестно).
    async fn quiet_distros(&self) -> Result<Vec<WslDistro>, PortError> {
        let argv = vec![OsString::from("--list"), OsString::from("--quiet")];
        let output = self
            .runner
            .run(&self.wsl_executable, &argv, LIST_TIMEOUT, LIST_LIMIT)
            .await?;
        if output.status != 0 || output.truncated {
            return Err(PortError::new(
                ErrorCode::EngineError,
                format!("wsl --list --quiet неполон (код {})", output.status),
            ));
        }
        let text = decode_wsl_output(&output.stdout);
        let distros: Vec<WslDistro> = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.eq_ignore_ascii_case("name"))
            .map(|name| WslDistro {
                name: name.to_string(),
                state: EnvironmentState::Unknown,
                raw_state: "quiet".to_string(),
                version: None,
            })
            .collect();
        if distros.is_empty() {
            return Err(PortError::new(
                ErrorCode::EngineError,
                "wsl --list --quiet пуст",
            ));
        }
        Ok(distros)
    }

    /// Opt-in connect: проверяет grant, известность среды и путь helper.
    pub async fn connect(
        &self,
        grant: &ConnectorGrant,
        connector: &Path,
    ) -> Result<ConnectorSession, PortError> {
        if !grant.allow_connect {
            return Err(PortError::new(
                ErrorCode::PermissionRequired,
                "нет явного разрешения на connect",
            ));
        }
        let scope = self
            .scope
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or(None)
            .ok_or_else(|| {
                PortError::new(
                    ErrorCode::PermissionRequired,
                    "connect требует успешного discovery в этой сессии",
                )
            })?;
        // Свежая проверка вместо кэша: остановленный distro не должен проскочить.
        let fresh = self.discover(&scope).await?;
        let wanted = fresh
            .iter()
            .find(|descriptor| descriptor.id == grant.environment_id)
            .ok_or_else(|| {
                PortError::new(ErrorCode::SessionNotFound, "среда не найдена (fresh)")
            })?;
        if wanted.state != EnvironmentState::Online && !grant.allow_boot {
            return Err(PortError::new(
                ErrorCode::PermissionRequired,
                "среда offline/unknown; нужен явный allow_boot",
            ));
        }
        let distro = self
            .known()
            .into_iter()
            .find(|distro| {
                stable_environment_id(
                    HostOs::Linux,
                    EnvironmentKind::WslDistro,
                    &format!("wsl://{}", distro.name),
                )
                .map(|id| id == grant.environment_id)
                .unwrap_or(false)
            })
            .ok_or_else(|| {
                PortError::new(
                    ErrorCode::SessionNotFound,
                    "среда не найдена; сначала выполните discovery",
                )
            })?;
        if !grant.allow_boot {
            // wsl -d может загрузить дистрибутив: consent обязателен и для Online.
            return Err(PortError::new(
                ErrorCode::PermissionRequired,
                "WSL может загрузить дистрибутив: нужен allow_boot",
            ));
        }
        if !connector.to_string_lossy().starts_with('/')
            || connector.to_string_lossy().contains('\\')
        {
            return Err(PortError::new(
                ErrorCode::EngineError,
                "helper: нужен absolute Linux-путь (/...)",
            ));
        }
        if !grant
            .trusted_helper_roots
            .iter()
            .any(|approved| connector == approved)
        {
            return Err(PortError::new(
                ErrorCode::PermissionRequired,
                "helper не входит в approved список",
            ));
        }
        let argv: Vec<OsString> = [
            "-d".to_string(),
            distro.name,
            "--exec".to_string(),
            connector.to_string_lossy().into_owned(),
            "--stdio".to_string(),
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        self.spawner
            .spawn(&self.wsl_executable, &argv, grant.environment_id.clone())
            .await
    }
}
