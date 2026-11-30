//! Супервизия plugin-процессов по versioned JSON-RPC IPC (R1.4).
//!
//! Core общается с адаптером как с отдельным процессом: строка запроса —
//! строка ответа. Битый JSON, превышение лимита кадра и завершение процесса
//! возвращают типизированную ошибку и не роняют Core.

use crate::ports::plugin::PluginPort;
use harnessport_protocol::capability::Capability;
use harnessport_protocol::errors::{ErrorCode, PortError};
use harnessport_protocol::identity::{EnvironmentId, SessionRef};
use harnessport_protocol::ipc::{
    MAX_FRAME_BYTES, PluginManifest, Request, Response, SDK_API_VERSION,
};
use serde_json::Value;
use std::path::Path;
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::time::{Duration, timeout};

/// Таймаут одного вызова плагина по умолчанию.
pub const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(10);

/// Дочерний процесс плагина, говорящий построчным JSON-RPC.
#[derive(Debug)]
pub struct PluginProcess {
    child: Child,
    stdin: tokio::process::ChildStdin,
    stdout: BufReader<tokio::process::ChildStdout>,
    next_id: u64,
    call_timeout: Duration,
}

impl PluginProcess {
    /// Запускает плагин отдельными argv (без shell).
    pub async fn spawn(entry: &[String]) -> Result<Self, PortError> {
        if entry.is_empty() {
            return Err(PortError::new(
                ErrorCode::EngineError,
                "пустой entry в манифесте плагина",
            ));
        }
        let mut command = Command::new(&entry[0]);
        command
            .args(&entry[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut child = command.spawn().map_err(|error| {
            PortError::new(
                ErrorCode::NotInstalled,
                format!("не удалось запустить плагин: {error}"),
            )
        })?;
        let stdin = child.stdin.take().ok_or_else(|| {
            PortError::new(ErrorCode::EngineError, "нет stdin у процесса плагина")
        })?;
        let stdout = child.stdout.take().ok_or_else(|| {
            PortError::new(ErrorCode::EngineError, "нет stdout у процесса плагина")
        })?;
        Ok(Self {
            child,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: 1,
            call_timeout: DEFAULT_CALL_TIMEOUT,
        })
    }

    /// Запускает бинарник по пути.
    pub async fn spawn_path(path: &Path) -> Result<Self, PortError> {
        Self::spawn(&[path.to_string_lossy().to_string()]).await
    }

    /// Устанавливает таймаут вызовов.
    pub fn with_timeout(mut self, call_timeout: Duration) -> Self {
        self.call_timeout = call_timeout;
        self
    }

    /// PID процесса (для диагностики, без приватных данных).
    pub fn pid(&self) -> Option<u32> {
        self.child.id()
    }

    /// Вызов метода плагина.
    ///
    /// Один общий deadline покрывает запись, flush и чтение ответа. Чтение
    /// ограничено 1 МиБ ДО накопления памяти: кадр без перевода строки дольше
    /// лимита отвергается, процесс-плагин убивается, Core продолжает работу.
    pub async fn call(&mut self, method: &str, params: Value) -> Result<Value, PortError> {
        let id = self.next_id;
        self.next_id += 1;
        let line = Request::new(id, method, params).to_line()?;

        let deadline = self.call_timeout;
        let result = timeout(deadline, async {
            self.stdin
                .write_all(line.as_bytes())
                .await
                .map_err(|error| PortError::new(ErrorCode::Disconnected, error.to_string()))?;
            self.stdin
                .flush()
                .await
                .map_err(|error| PortError::new(ErrorCode::Disconnected, error.to_string()))?;
            self.read_frame_line().await
        })
        .await;

        let buffer = match result {
            Err(_) => {
                // Рвём только собственный child: чужие процессы не трогаем.
                self.kill();
                return Err(PortError::new(
                    ErrorCode::EngineError,
                    format!("плагин не ответил за {deadline:?}, процесс остановлен"),
                ));
            }
            Ok(Err(error)) => return Err(error),
            Ok(Ok(buffer)) => buffer,
        };

        let response: Response = harnessport_protocol::ipc::parse_response(&buffer)?;
        if response.id != id {
            return Err(PortError::new(
                ErrorCode::EngineError,
                format!("ответ на чужой id: ожидали {id}, пришёл {}", response.id),
            ));
        }
        match (response.result, response.error) {
            (Some(value), None) => Ok(value),
            (None, Some(error)) => Err(PortError::new(error.code, error.message)),
            _ => Err(PortError::new(
                ErrorCode::EngineError,
                "ответ без result и без error",
            )),
        }
    }

    /// Читает одну строку ответа, не позволяя кадру превысить лимит.
    async fn read_frame_line(&mut self) -> Result<String, PortError> {
        let mut collected: Vec<u8> = Vec::with_capacity(8 * 1024);
        let mut chunk = [0u8; 8 * 1024];
        loop {
            let read = tokio::io::AsyncReadExt::read(&mut self.stdout, &mut chunk)
                .await
                .map_err(|error| PortError::new(ErrorCode::Disconnected, error.to_string()))?;
            if read == 0 {
                return Err(PortError::new(
                    ErrorCode::Disconnected,
                    "плагин закрыл stdout",
                ));
            }
            collected.extend_from_slice(&chunk[..read]);
            if let Some(newline) = collected.iter().position(|byte| *byte == b'\n') {
                collected.truncate(newline + 1);
                if collected.len() > MAX_FRAME_BYTES {
                    self.kill();
                    return Err(PortError::new(
                        ErrorCode::EngineError,
                        format!("кадр {} больше лимита {MAX_FRAME_BYTES}", collected.len()),
                    ));
                }
                return String::from_utf8(collected).map_err(|error| {
                    PortError::new(ErrorCode::EngineError, format!("кадр не UTF-8: {error}"))
                });
            }
            if collected.len() > MAX_FRAME_BYTES {
                // Перевод строки так и не пришёл: дальше читать нечего.
                self.kill();
                return Err(PortError::new(
                    ErrorCode::EngineError,
                    format!("кадр больше лимита {MAX_FRAME_BYTES} (нет перевода строки)"),
                ));
            }
        }
    }

    /// Останавливает собственный процесс плагина.
    fn kill(&mut self) {
        let _ = self.child.start_kill();
    }

    /// Пишет произвольную строку в stdin плагина (для контрактных тестов).
    pub async fn write_raw(&mut self, line: &str) -> Result<(), PortError> {
        self.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|error| PortError::new(ErrorCode::Disconnected, error.to_string()))?;
        self.stdin
            .flush()
            .await
            .map_err(|error| PortError::new(ErrorCode::Disconnected, error.to_string()))
    }

    /// Читает одну строку из stdout плагина (для контрактных тестов).
    pub async fn read_raw_line(&mut self) -> Result<String, PortError> {
        let mut buffer = String::new();
        let read = timeout(self.call_timeout, self.stdout.read_line(&mut buffer)).await;
        match read {
            Err(_) => Err(PortError::new(ErrorCode::EngineError, "таймаут чтения")),
            Ok(Err(error)) => Err(PortError::new(ErrorCode::Disconnected, error.to_string())),
            Ok(Ok(0)) => Err(PortError::new(
                ErrorCode::Disconnected,
                "плагин закрыл stdout",
            )),
            Ok(Ok(_)) => Ok(buffer),
        }
    }

    /// Проверяет, что процесс ещё жив.
    pub fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// Завершает процесс.
    pub async fn shutdown(mut self) {
        let _ = self.child.kill().await;
    }
}

/// Адаптер движка, исполняемый отдельным процессом.
#[derive(Debug)]
pub struct ProcessAdapter {
    process: Option<PluginProcess>,
    manifest: PluginManifest,
}

impl ProcessAdapter {
    /// Запускает адаптер по манифесту и проводит `initialize`.
    pub async fn start(manifest: PluginManifest) -> Result<Self, PortError> {
        manifest.validate()?;
        let mut process = PluginProcess::spawn(&manifest.entry).await?;
        let init = process
            .call(
                "initialize",
                serde_json::json!({
                    "sdkApi": SDK_API_VERSION,
                    "client": "harnessport-core",
                }),
            )
            .await?;
        let version = init
            .get("sdkApi")
            .and_then(|value| value.as_str())
            .unwrap_or_default();
        if version != SDK_API_VERSION {
            return Err(PortError::new(
                ErrorCode::IncompatibleVersion,
                format!("плагин ответил sdkApi={version}"),
            ));
        }
        Ok(Self {
            process: Some(process),
            manifest,
        })
    }

    /// Манифест запущенного адаптера.
    pub fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }

    /// Прямой вызов метода IPC (для тестов контракта).
    pub async fn call(&mut self, method: &str, params: Value) -> Result<Value, PortError> {
        match self.process.as_mut() {
            Some(process) => process.call(method, params).await,
            None => Err(PortError::new(
                ErrorCode::Disconnected,
                "адаптер остановлен",
            )),
        }
    }
}

impl PluginPort for ProcessAdapter {
    async fn detect(
        &mut self,
        environment_id: EnvironmentId,
    ) -> Result<Vec<Capability>, PortError> {
        let value = self
            .call(
                "detect",
                serde_json::json!({ "environmentId": environment_id.to_string() }),
            )
            .await?;
        serde_json::from_value(value)
            .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))
    }

    async fn list_sessions(&mut self, environment_id: EnvironmentId) -> Result<Value, PortError> {
        self.call(
            "listSessions",
            serde_json::json!({ "environmentId": environment_id.to_string() }),
        )
        .await
    }

    async fn get_history(&mut self, session: SessionRef) -> Result<Value, PortError> {
        self.call("getHistory", serde_json::json!({ "sessionRef": session }))
            .await
    }

    async fn send_message(
        &mut self,
        session: SessionRef,
        text: String,
        request_id: String,
    ) -> Result<Value, PortError> {
        self.call(
            "sendMessage",
            serde_json::json!({
                "sessionRef": session,
                "text": text,
                "requestId": request_id,
            }),
        )
        .await
    }

    async fn shutdown(&mut self) {
        if let Some(process) = self.process.take() {
            process.shutdown().await;
        }
    }
}
