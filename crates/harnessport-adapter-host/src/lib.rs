//! Low-level adapter host used by Core and the remote connector.
//!
//! This crate owns only process spawn (argv, cleared environment), manifest
//! path resolution, bounded JSON-RPC line framing and timeouts. It does not
//! contain R7 grants, idempotency or engine-specific logic.

use harnessport_protocol::errors::{ErrorCode, PortError};
use harnessport_protocol::ipc::{MAX_FRAME_BYTES, Request, RequestScope, Response};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::time::{Duration, timeout};

/// Transport seam so Core can reuse its R7 policy over local or remote adapters.
#[async_trait::async_trait]
pub trait AdapterTransport: Send {
    /// Bounded JSON-RPC call with optional request scope.
    async fn call_scoped(
        &mut self,
        method: &str,
        params: Value,
        scope: Option<RequestScope>,
    ) -> Result<Value, PortError>;
    /// Stops the underlying adapter/connection.
    async fn stop(&mut self);
}

/// Таймаут одного вызова плагина по умолчанию.
pub const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(10);

/// Каталог манифеста, от которого разрешается относительный `entry`.
///
/// Для `adapter.json` без каталога базой становится текущий каталог: пустой
/// `Path` не должен превращаться в пустой cwd у child-процесса.
pub fn resolve_manifest_base(path: &Path) -> std::path::PathBuf {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => {
            // Без canonicalize (каталога может не быть) всё равно делаем путь
            // абсолютным: cwd child-процесса не должен зависеть от cwd Core.
            let absolute = if parent.is_absolute() {
                parent.to_path_buf()
            } else {
                std::env::current_dir()
                    .unwrap_or_else(|_| std::path::PathBuf::from("."))
                    .join(parent)
            };
            std::fs::canonicalize(&absolute).unwrap_or(absolute)
        }
        _ => std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")),
    }
}

/// Дочерний процесс плагина, говорящий построчным JSON-RPC.
#[derive(Debug)]
pub struct PluginProcess {
    child: Child,
    stdin: tokio::process::ChildStdin,
    stdout: BufReader<tokio::process::ChildStdout>,
    /// Байты, прочитанные сверх одного кадра: второй кадр не теряется.
    pending: Vec<u8>,
    next_id: u64,
    call_timeout: Duration,
}

impl PluginProcess {
    /// Запускает плагин отдельными argv (без shell).
    pub async fn spawn(entry: &[String]) -> Result<Self, PortError> {
        Self::spawn_in(entry, None).await
    }

    /// Запускает плагин с рабочим каталогом (обычно каталог манифеста).
    ///
    /// `entry` передаётся как есть: никакие аргументы не переписываются.
    /// Относительные пути разрешает вызывающая сторона до вызова.
    pub async fn spawn_in(entry: &[String], cwd: Option<&Path>) -> Result<Self, PortError> {
        Self::spawn_in_with_env(entry, cwd, &BTreeMap::new()).await
    }

    /// Запускает плагин с проверенным операторским env allowlist.
    ///
    /// `env` уже провалидирован конфигурацией; здесь только передача конкретным
    /// именам. Базовый системный набор минимален и не содержит токенов.
    pub async fn spawn_in_with_env(
        entry: &[String],
        cwd: Option<&Path>,
        env: &BTreeMap<String, String>,
    ) -> Result<Self, PortError> {
        if entry.is_empty() {
            return Err(PortError::new(
                ErrorCode::EngineError,
                "пустой entry в манифесте плагина",
            ));
        }
        let mut command = Command::new(&entry[0]);
        // A4: сторонний child не наследует окружение Core. Передаём только
        // минимальный набор, без токенов, профилей и путей к секретам.
        command.env_clear();
        for name in [
            "PATH",
            "HOME",
            "LANG",
            "LC_ALL",
            "TMPDIR",
            "SYSTEMROOT",
            "WINDIR",
            "APPDATA",
            "LOCALAPPDATA",
        ] {
            if let Ok(value) = std::env::var(name) {
                command.env(name, value);
            }
        }
        for (name, value) in env {
            if name.is_empty() || name.contains('=') || name.contains('\0') || value.contains('\0')
            {
                return Err(PortError::invalid_input(
                    "некорректная переменная окружения адаптера",
                ));
            }
            command.env(name, value);
        }
        if let Some(directory) = cwd {
            command.current_dir(directory);
        }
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
            pending: Vec::new(),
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
        self.call_scoped(method, params, None).await
    }

    /// Вызов с явной областью: плагин видит, к чему относится метод.
    pub async fn call_scoped(
        &mut self,
        method: &str,
        params: Value,
        scope: Option<RequestScope>,
    ) -> Result<Value, PortError> {
        let id = self.next_id;
        self.next_id += 1;
        let mut request = Request::new(id, method, params);
        if let Some(scope) = scope {
            request = request.with_scope(scope);
        }
        let line = request.to_line()?;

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
        let mut collected: Vec<u8> = std::mem::take(&mut self.pending);
        // Готовый кадр в остатке не требует чтения из stdout: иначе второй
        // кадр ждал бы следующего read(), которого может не быть.
        if let Some(newline) = collected.iter().position(|byte| *byte == b'\n') {
            let rest = collected.split_off(newline + 1);
            collected.truncate(newline + 1);
            self.pending = rest;
            return String::from_utf8(collected).map_err(|error| {
                PortError::new(ErrorCode::EngineError, format!("кадр не UTF-8: {error}"))
            });
        }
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
                // Хвост после нового кадра сохраняем: он уже прочитан из трубы.
                let rest = collected.split_off(newline + 1);
                self.pending = rest;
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

    /// Останавливает процесс по мутабельной ссылке (для `AdapterTransport`).
    pub async fn stop(&mut self) {
        let _ = self.child.kill().await;
    }
}

#[async_trait::async_trait]
impl AdapterTransport for PluginProcess {
    async fn call_scoped(
        &mut self,
        method: &str,
        params: Value,
        scope: Option<RequestScope>,
    ) -> Result<Value, PortError> {
        PluginProcess::call_scoped(self, method, params, scope).await
    }

    async fn stop(&mut self) {
        PluginProcess::stop(self).await;
    }
}
