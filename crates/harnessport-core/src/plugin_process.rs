//! Супервизия plugin-процессов по versioned JSON-RPC IPC (R1.4).
//!
//! Core общается с адаптером как с отдельным процессом: строка запроса —
//! строка ответа. Битый JSON, превышение лимита кадра и завершение процесса
//! возвращают типизированную ошибку и не роняют Core.

use crate::events::RequestLedger;
use crate::grants::{GrantScope, GrantStore};
use crate::ports::plugin::PluginPort;
use harnessport_protocol::capability::{Capability, CapabilitySet};
use harnessport_protocol::errors::{ErrorCode, PortError};
use harnessport_protocol::identity::{EnvironmentId, SessionRef};
use harnessport_protocol::ipc::{
    MAX_FRAME_BYTES, PluginKind, PluginManifest, Request, RequestScope, Response, SDK_API_VERSION,
};
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::Mutex as AsyncMutex;
use tokio::time::{Duration, Instant, timeout};

/// Таймаут одного вызова плагина по умолчанию.
pub const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(10);

/// Каталог манифеста, от которого разрешается относительный `entry`.
///
/// Для `adapter.json` без каталога базой становится текущий каталог: пустой
/// `Path` не должен превращаться в пустой cwd у child-процесса.
fn resolve_manifest_base(path: &Path) -> std::path::PathBuf {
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
        ] {
            if let Ok(value) = std::env::var(name) {
                command.env(name, value);
            }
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
}

/// Откат pending-брони, если вызывающего отменили до передачи отправки задаче.
///
/// Удаляет только свою строку (owner_token), поэтому не может снять чужую
/// живую бронь. После handoff guard разоружается: дальнейшая отмена относится
/// к уже начатой отправке, и строка обязана остаться dispatched.
struct ClaimRollback {
    registry: Option<Arc<std::sync::Mutex<crate::registry::Registry>>>,
    ids: Option<(String, String, String, String)>,
    token: String,
    armed: bool,
}

impl Drop for ClaimRollback {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let (Some(registry), Some((environment, installation, engine, request))) =
            (self.registry.take(), self.ids.take())
        else {
            return;
        };
        let token = std::mem::take(&mut self.token);
        let release = move || {
            let registry = registry.lock().expect("registry");
            let _ = registry.release_pending_claim(
                &environment,
                &installation,
                &engine,
                &request,
                &token,
            );
        };
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn_blocking(release);
        } else {
            release();
        }
    }
}

/// Адаптер движка, исполняемый отдельным процессом.
#[derive(Debug)]
pub struct ProcessAdapter {
    // Владелец процесса общий: фоновая отправка держит Arc, но адаптер
    // сохраняет доступ и после отмены вызывающего.
    process: Option<Arc<tokio::sync::Mutex<PluginProcess>>>,
    manifest: PluginManifest,
    capabilities: CapabilitySet,
    grants: GrantStore,
    // Общий журнал идемпотентности: переживает перезапуск адаптера, иначе
    // повтор после неопределённой IPC-ошибки уйдёт в нативную сессию снова.
    ledger: Arc<AsyncMutex<RequestLedger>>,
    /// Постоянный журнал (SQLite): переживает перезапуск всего Core.
    durable: Option<Arc<std::sync::Mutex<crate::registry::Registry>>>,
    attachments: HashMap<String, AttachmentBinding>,
}

/// Core-owned R6 observe attachment: точная сессия, режим и дедлайн grant-а.
/// Adapter attachment id нельзя использовать из чужого scope или после истечения.
#[derive(Debug, Clone)]
struct AttachmentBinding {
    session: SessionRef,
    mode: String,
    expires_at: Instant,
}

impl ProcessAdapter {
    /// Запускает адаптер по манифесту и проводит `initialize`.
    ///
    /// Журнал идемпотентности обязателен на конструкторе.
    ///
    /// Так адаптер нельзя «донастроить» после создания и потерять общий журнал:
    /// send-путь либо получает его явно, либо не собирается вовсе.
    pub async fn start(
        manifest: PluginManifest,
        ledger: Arc<AsyncMutex<RequestLedger>>,
        durable: Arc<std::sync::Mutex<crate::registry::Registry>>,
    ) -> Result<Self, PortError> {
        Self::start_resolved(manifest, None, ledger, Some(durable)).await
    }

    /// Память-только: без durable-брони. Только для тестов/read-only адаптеров.
    ///
    /// Публичный конструктор требует durable-хранилище: адаптер с `session.send`
    /// иначе терял бы идемпотентность после полного перезапуска Core.
    #[cfg(any(test, feature = "testing"))]
    pub async fn start_memory_only(
        manifest: PluginManifest,
        ledger: Arc<AsyncMutex<RequestLedger>>,
    ) -> Result<Self, PortError> {
        Self::start_resolved(manifest, None, ledger, None).await
    }

    /// Запускает адаптер из файла манифеста.
    ///
    /// Относительные пути в `entry` разрешаются от каталога манифеста: манифест
    /// должен работать из любого cwd, а не только из корня репозитория.
    pub async fn from_manifest_path(
        path: &Path,
        ledger: Arc<AsyncMutex<RequestLedger>>,
        durable: Arc<std::sync::Mutex<crate::registry::Registry>>,
    ) -> Result<Self, PortError> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?;
        let manifest: PluginManifest = serde_json::from_str(&text)
            .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?;
        // Абсолютный каталог манифеста: относительный путь манифеста иначе
        // разрешался бы дважды — от cwd и от своей родительской папки.
        let base = Some(resolve_manifest_base(path));
        Self::start_resolved(manifest, base, ledger, Some(durable)).await
    }

    /// Память-только вариант `from_manifest_path` (тесты/read-only).
    #[cfg(any(test, feature = "testing"))]
    pub async fn from_manifest_path_memory_only(
        path: &Path,
        ledger: Arc<AsyncMutex<RequestLedger>>,
    ) -> Result<Self, PortError> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?;
        let manifest: PluginManifest = serde_json::from_str(&text)
            .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?;
        Self::start_resolved(manifest, Some(resolve_manifest_base(path)), ledger, None).await
    }

    async fn start_resolved(
        manifest: PluginManifest,
        base: Option<std::path::PathBuf>,
        ledger: Arc<AsyncMutex<RequestLedger>>,
        durable: Option<Arc<std::sync::Mutex<crate::registry::Registry>>>,
    ) -> Result<Self, PortError> {
        manifest.validate()?;
        // ProcessAdapter обслуживает только EngineAdapter: RuntimeProvider с
        // engine=None иначе обходил бы fence по движку.
        if !matches!(manifest.kind, PluginKind::EngineAdapter) {
            return Err(PortError::new(
                ErrorCode::Unsupported,
                "ProcessAdapter принимает только EngineAdapter",
            ));
        }
        // Никаких переписываний argv: литералы и флаги остаются как в манифесте.
        // Разрешается только относительный путь самого исполняемого файла:
        // "node" — через PATH, "./bin/adapter" или "bin/adapter" — от каталога
        // манифеста. Рабочий каталог child — тоже каталог манифеста.
        let mut entry = manifest.entry.clone();
        if let Some(base) = &base {
            let program = entry[0].clone();
            let looks_like_path = program.contains('/') || program.contains('\\');
            if looks_like_path && std::path::Path::new(&program).is_relative() {
                entry[0] = base.join(&program).display().to_string();
            }
        }
        let mut process = PluginProcess::spawn_in(&entry, base.as_deref()).await?;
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
            process: Some(Arc::new(tokio::sync::Mutex::new(process))),
            manifest,
            capabilities: CapabilitySet::new(),
            grants: GrantStore::new(),
            ledger,
            durable,
            attachments: HashMap::new(),
        })
    }

    /// Задаёт возможности и выданные разрешения адаптера.
    ///
    /// По умолчанию и возможностей, и grant-ов нет: adapter ообязан явно
    /// объявить capability, а пользователь — выдать scoped grant.
    pub fn with_policy(mut self, capabilities: CapabilitySet, grants: GrantStore) -> Self {
        assert!(
            self.attachments.is_empty(),
            "policy replacement с активными attachments требует async replace_policy"
        );
        self.capabilities = capabilities;
        self.grants = grants;
        self
    }

    /// Атомарно заменяет policy: активные attachment сначала отзываются и
    /// останавливаются, затем применяются новые capabilities/grants.
    pub async fn replace_policy(mut self, capabilities: CapabilitySet, grants: GrantStore) -> Self {
        let ids: Vec<String> = self.attachments.keys().cloned().collect();
        for id in ids {
            self.discard_attachment(&id).await;
        }
        self.capabilities = capabilities;
        self.grants = grants;
        self
    }

    /// Манифест запущенного адаптера.
    pub fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }

    /// Диагностический вызов без прав: только методы без нативных данных.
    ///
    /// `getHistory`/`listSessions` требуют `session.read` и scoped grant,
    /// поэтому доступны только через типизированный API порта. Иначе публичный
    /// `call` был бы обходом permission policy.
    pub async fn call(&mut self, method: &str, params: Value) -> Result<Value, PortError> {
        const READ_ONLY: [&str; 4] = ["detect", "getCapabilities", "sendCount", "env"];
        const SCOPED_READS: [&str; 2] = ["getHistory", "listSessions"];
        if SCOPED_READS.contains(&method) {
            return Err(PortError::permission_required(format!(
                "метод {method} требует session.read: используйте типизированный API порта"
            )));
        }
        if !READ_ONLY.contains(&method) {
            return Err(PortError::unsupported(format!(
                "метод {method} недоступен напрямую: используйте типизированный API порта"
            )));
        }
        self.call_raw(method, params, None).await
    }

    /// Сырой IPC-вызов: только для путей, прошедших проверки прав.
    async fn call_raw(
        &mut self,
        method: &str,
        params: Value,
        scope: Option<RequestScope>,
    ) -> Result<Value, PortError> {
        let Some(slot) = self.process.clone() else {
            return Err(PortError::new(
                ErrorCode::Disconnected,
                "адаптер остановлен",
            ));
        };
        let mut process = slot.lock().await;
        process.call_scoped(method, params, scope).await
    }

    /// Bounded watch через `watchSession`: capability + scoped grant, затем
    /// нормализованные события транспорта. Только чтение; session.send не трогает.
    pub async fn watch_events(
        &mut self,
        session: SessionRef,
        max_events: u32,
    ) -> Result<Vec<Value>, PortError> {
        session
            .validate()
            .map_err(|error| PortError::new(ErrorCode::SessionNotFound, error.to_string()))?;
        if let Some(engine) = &self.manifest.engine {
            if &session.installation.engine_id != engine {
                return Err(PortError::new(
                    ErrorCode::EngineError,
                    format!(
                        "сессия принадлежит движку {}, адаптер обслуживает {engine}",
                        session.installation.engine_id
                    ),
                ));
            }
        }
        self.capabilities.require("session.watch")?;
        let scope = GrantScope {
            environment_id: session.installation.environment_id.clone(),
            installation_id: Some(session.installation.installation_id.clone()),
            engine_id: Some(session.installation.engine_id.clone()),
            session_ref: Some(session.clone()),
            task_id: None,
        };
        if !self
            .grants
            .allows("session.watch", &scope, std::time::SystemTime::now())
        {
            return Err(PortError::permission_required(
                "нет grant session.watch для этой среды/установки/сессии",
            ));
        }
        let request_scope = RequestScope {
            environment_id: session.installation.environment_id.clone(),
            installation_id: Some(session.installation.installation_id.clone()),
            session_ref: Some(session.clone()),
            task_id: None,
            request_id: None,
        };
        let value = self
            .call_raw(
                "watchSession",
                serde_json::json!({ "sessionRef": session, "maxEvents": max_events }),
                Some(request_scope),
            )
            .await?;
        value
            .get("events")
            .and_then(|events| events.as_array())
            .cloned()
            .ok_or_else(|| {
                PortError::new(
                    ErrorCode::EngineError,
                    "watchSession не вернул массив events",
                )
            })
    }

    fn attach_allowed(&self, session: &SessionRef, mode: &str) -> Result<(), PortError> {
        if mode == "control" {
            return Err(PortError::unsupported(
                "controller UNSUPPORTED: native fencing не доказан",
            ));
        }
        self.capabilities.require("session.attach")?;
        let scope = GrantScope {
            environment_id: session.installation.environment_id.clone(),
            installation_id: Some(session.installation.installation_id.clone()),
            engine_id: Some(session.installation.engine_id.clone()),
            session_ref: Some(session.clone()),
            task_id: None,
        };
        if !self
            .grants
            .allows("session.watch", &scope, std::time::SystemTime::now())
        {
            return Err(PortError::permission_required(
                "нет действующего grant session.watch для attach",
            ));
        }
        Ok(())
    }

    async fn discard_attachment(&mut self, attachment_id: &str) {
        if let Some(binding) = self.attachments.remove(attachment_id) {
            let scope = RequestScope::for_session(&binding.session);
            let _ = self
                .call_raw(
                    "detachAttachment",
                    serde_json::json!({ "attachmentId": attachment_id }),
                    Some(scope),
                )
                .await;
        }
    }

    fn bound_attachment(&self, attachment_id: &str) -> Result<&AttachmentBinding, PortError> {
        let binding = self.attachments.get(attachment_id).ok_or_else(|| {
            PortError::permission_required("attachment не принадлежит этому Core-процессу")
        })?;
        if Instant::now() >= binding.expires_at {
            return Err(PortError::permission_required("attach истёк"));
        }
        Ok(binding)
    }

    /// R6 observe attach: native live stream, session.watch grant + session.attach
    /// capability. Controller только при явной capability session.control и
    /// доказанной native fencing; адаптер вправе ответить typed UNSUPPORTED.
    pub async fn attach_session(
        &mut self,
        session: SessionRef,
        mode: &str,
    ) -> Result<Value, PortError> {
        session
            .validate()
            .map_err(|error| PortError::new(ErrorCode::SessionNotFound, error.to_string()))?;
        if mode != "observe" && mode != "control" {
            return Err(PortError::unsupported(
                "attach mode должен быть observe|control",
            ));
        }
        if mode == "control" {
            return Err(PortError::unsupported(
                "controller UNSUPPORTED: native fencing не доказан",
            ));
        }
        if let Some(engine) = &self.manifest.engine {
            if &session.installation.engine_id != engine {
                return Err(PortError::new(
                    ErrorCode::EngineError,
                    format!(
                        "сессия движка {} обслуживается адаптером {engine}",
                        session.installation.engine_id
                    ),
                ));
            }
        }
        self.attach_allowed(&session, mode)?;
        let grant_scope = GrantScope {
            environment_id: session.installation.environment_id.clone(),
            installation_id: Some(session.installation.installation_id.clone()),
            engine_id: Some(session.installation.engine_id.clone()),
            session_ref: Some(session.clone()),
            task_id: None,
        };
        let now = std::time::SystemTime::now();
        let grant_expiry = self
            .grants
            .expiry_for("session.watch", &grant_scope, now)
            .ok_or_else(|| {
                PortError::permission_required("нет действующего grant session.watch")
            })?;
        let ttl = Duration::from_secs(600);
        let expiry = std::time::SystemTime::now() + ttl;
        let expires_at = Instant::now()
            + expiry
                .duration_since(now)
                .unwrap_or(ttl)
                .min(grant_expiry.duration_since(now).unwrap_or_default());
        let lease_ms = expires_at
            .saturating_duration_since(Instant::now())
            .as_millis() as u64;
        if lease_ms == 0 {
            return Err(PortError::permission_required(
                "attach lease истёк до IPC: нужен действующий grant",
            ));
        }
        let request_scope = RequestScope::for_session(&session);
        let value = self
            .call_raw(
                "attachSession",
                serde_json::json!({ "sessionRef": session, "mode": mode, "leaseMs": lease_ms }),
                Some(request_scope),
            )
            .await?;
        let id = value
            .get("attachment_id")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        if id.is_empty() || id.len() > 200 {
            return Err(PortError::new(
                ErrorCode::EngineError,
                "attachSession вернул некорректный attachment_id",
            ));
        }
        if self.attachments.contains_key(id) {
            return Err(PortError::new(
                ErrorCode::EngineError,
                "attachSession вернул duplicate attachment_id",
            ));
        }
        if value.get("mode").and_then(|v| v.as_str()) != Some("observe") {
            return Err(PortError::new(
                ErrorCode::EngineError,
                "attachSession вернул неверный mode",
            ));
        }
        let returned = value.get("session_ref");
        let identity_ok = returned
            .and_then(|v| serde_json::from_value::<SessionRef>(v.clone()).ok())
            .map(|returned| returned.identity_key() == session.identity_key())
            .unwrap_or(false);
        if !identity_ok {
            return Err(PortError::new(
                ErrorCode::EngineError,
                "attachSession вернул чужой session_ref",
            ));
        }
        if Instant::now() >= expires_at {
            let scope = RequestScope::for_session(&session);
            let _ = self
                .call_raw(
                    "detachAttachment",
                    serde_json::json!({ "attachmentId": id }),
                    Some(scope),
                )
                .await;
            return Err(PortError::permission_required(
                "attach lease истёк во время IPC",
            ));
        }
        self.attachments.insert(
            id.to_string(),
            AttachmentBinding {
                session,
                mode: mode.to_string(),
                expires_at,
            },
        );
        Ok(value)
    }

    /// Читает следующую порцию attach-событий. Core заново проверяет
    /// capability, ownership, срок и действующий grant до каждого poll.
    pub async fn next_attach_events(
        &mut self,
        attachment_id: &str,
        max_events: u32,
    ) -> Result<Value, PortError> {
        if attachment_id.is_empty() {
            return Err(PortError::new(ErrorCode::EngineError, "attachment_id пуст"));
        }
        let binding = match self.bound_attachment(attachment_id) {
            Ok(binding) => binding.clone(),
            Err(error) => {
                self.discard_attachment(attachment_id).await;
                return Err(error);
            }
        };
        if let Err(error) = self.capabilities.require("session.attach") {
            self.discard_attachment(attachment_id).await;
            return Err(error);
        }
        if let Err(error) = self.attach_allowed(&binding.session, &binding.mode) {
            self.discard_attachment(attachment_id).await;
            return Err(error);
        }
        let scope = RequestScope::for_session(&binding.session);
        let value = match self
            .call_raw(
                "nextAttachEvents",
                serde_json::json!({ "attachmentId": attachment_id, "maxEvents": max_events }),
                Some(scope),
            )
            .await
        {
            Ok(value) => value,
            Err(error) => {
                self.discard_attachment(attachment_id).await;
                return Err(error);
            }
        };
        // Авторизация могла истечь, пока IPC-ответ шёл обратно: не выдаём
        // ни одного буферизованного события после фактического deadline/grant.
        if Instant::now() >= binding.expires_at {
            self.discard_attachment(attachment_id).await;
            return Err(PortError::permission_required(
                "attach lease истёк во время IPC; события не выданы",
            ));
        }
        if let Err(error) = self.attach_allowed(&binding.session, &binding.mode) {
            self.discard_attachment(attachment_id).await;
            return Err(error);
        }
        let Some(events) = value.get("events").and_then(|v| v.as_array()) else {
            self.discard_attachment(attachment_id).await;
            return Err(PortError::new(
                ErrorCode::EngineError,
                "attach batch без events[]",
            ));
        };
        for event in events {
            let session_ok = event
                .get("session_ref")
                .and_then(|v| serde_json::from_value::<SessionRef>(v.clone()).ok())
                .map(|event_ref| event_ref.identity_key() == binding.session.identity_key())
                .unwrap_or(false);
            if !session_ok {
                self.discard_attachment(attachment_id).await;
                return Err(PortError::new(
                    ErrorCode::EngineError,
                    "attach-событие чужой/неполной identity",
                ));
            }
        }
        let closed = value.get("closed").and_then(|v| v.as_bool()) == Some(true);
        if closed {
            self.attachments.remove(attachment_id);
        }
        Ok(value)
    }

    /// Закрывает собственный attach; cleanup разрешён даже при отозванном grant,
    /// но события при этом не выдаются.
    pub async fn detach_attachment(&mut self, attachment_id: &str) -> Result<Value, PortError> {
        if attachment_id.is_empty() {
            return Err(PortError::new(ErrorCode::EngineError, "attachment_id пуст"));
        }
        let binding = self.attachments.remove(attachment_id).ok_or_else(|| {
            PortError::permission_required("attachment не принадлежит этому Core-процессу")
        })?;
        let scope = RequestScope::for_session(&binding.session);
        self.call_raw(
            "detachAttachment",
            serde_json::json!({ "attachmentId": attachment_id }),
            Some(scope),
        )
        .await
    }
}

impl PluginPort for ProcessAdapter {
    async fn detect(
        &mut self,
        environment_id: EnvironmentId,
    ) -> Result<Vec<Capability>, PortError> {
        let scope = RequestScope {
            environment_id: environment_id.clone(),
            installation_id: None,
            session_ref: None,
            task_id: None,
            request_id: None,
        };
        let value = self
            .call_raw(
                "detect",
                serde_json::json!({ "environmentId": environment_id.to_string() }),
                Some(scope),
            )
            .await?;
        serde_json::from_value(value)
            .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))
    }

    async fn list_sessions(&mut self, environment_id: EnvironmentId) -> Result<Value, PortError> {
        self.capabilities.require("session.read")?;
        let scope = GrantScope {
            environment_id: environment_id.clone(),
            installation_id: None,
            engine_id: None,
            session_ref: None,
            task_id: None,
        };
        if !self
            .grants
            .allows("session.read", &scope, std::time::SystemTime::now())
        {
            return Err(PortError::permission_required(
                "нет grant session.read для этого окружения",
            ));
        }
        self.call_raw(
            "listSessions",
            serde_json::json!({ "environmentId": environment_id.to_string() }),
            Some(RequestScope {
                environment_id: environment_id.clone(),
                installation_id: None,
                session_ref: None,
                task_id: None,
                request_id: None,
            }),
        )
        .await
    }

    async fn get_history(&mut self, session: SessionRef) -> Result<Value, PortError> {
        session
            .validate()
            .map_err(|error| PortError::new(ErrorCode::SessionNotFound, error.to_string()))?;
        // Адаптер не читает историю чужого движка, даже при env-wide grant.
        if let Some(engine) = &self.manifest.engine {
            if &session.installation.engine_id != engine {
                return Err(PortError::new(
                    ErrorCode::EngineError,
                    format!(
                        "сессия принадлежит движку {}, адаптер обслуживает {engine}",
                        session.installation.engine_id
                    ),
                ));
            }
        }
        self.capabilities.require("session.read")?;
        let scope = GrantScope {
            environment_id: session.installation.environment_id.clone(),
            installation_id: Some(session.installation.installation_id.clone()),
            engine_id: Some(session.installation.engine_id.clone()),
            session_ref: Some(session.clone()),
            task_id: None,
        };
        if !self
            .grants
            .allows("session.read", &scope, std::time::SystemTime::now())
        {
            return Err(PortError::permission_required(
                "нет grant session.read для этой сессии",
            ));
        }
        let request_scope = RequestScope::for_session(&session);
        self.call_raw(
            "getHistory",
            serde_json::json!({ "sessionRef": session }),
            Some(request_scope),
        )
        .await
    }

    async fn send_message(
        &mut self,
        session: SessionRef,
        text: String,
        request_id: String,
    ) -> Result<Value, PortError> {
        // 1. Ссылка на сессию согласована и принадлежит этой установке движка.
        session
            .validate()
            .map_err(|error| PortError::new(ErrorCode::SessionNotFound, error.to_string()))?;
        if let Some(engine) = &self.manifest.engine {
            if &session.installation.engine_id != engine {
                return Err(PortError::new(
                    ErrorCode::EngineError,
                    format!(
                        "сессия принадлежит движку {}, адаптер обслуживает {engine}",
                        session.installation.engine_id
                    ),
                ));
            }
        }

        // 2. Capability: адаптер должен объявить session.send.
        self.capabilities.require("session.send")?;

        // 3. Scoped grant: только на эту среду/установку/сессию.
        let scope = GrantScope {
            environment_id: session.installation.environment_id.clone(),
            installation_id: Some(session.installation.installation_id.clone()),
            engine_id: Some(session.installation.engine_id.clone()),
            session_ref: Some(session.clone()),
            task_id: None,
        };
        if !self
            .grants
            .allows("session.send", &scope, std::time::SystemTime::now())
        {
            return Err(PortError::permission_required(
                "нет grant session.send для этой среды/установки/сессии",
            ));
        }

        // 4. Идемпотентность: (environment, installation, engine, requestId) не
        // повторяется. engine обязателен: dsh и pi могут иметь один
        // installation_id, и один requestId у них — разные запросы.
        let request_key = crate::events::request_scope_key_scoped(
            session.installation.environment_id.as_str(),
            session.installation.installation_id.as_str(),
            session.installation.engine_id.as_str(),
            request_id.as_str(),
        );
        // Уникальный токен попытки: только его владелец может пометить
        // dispatched. Другой Core не отнимет живую бронь, а после истечения
        // lease — отнимет и запретит отправку старому владельцу (fencing).
        static ATTEMPT_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let attempt_token = format!(
            "{}-{}",
            std::process::id(),
            ATTEMPT_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let lease_seconds: i64 = 2;

        // Бронь-допуск (pending): отправка ещё не началась. Если вызывающего
        // отменят здесь, строка останется pending и повтор безопасен.
        if let Some(durable) = &self.durable {
            let (environment, installation, engine, request) = (
                session.installation.environment_id.as_str().to_string(),
                session.installation.installation_id.clone(),
                session.installation.engine_id.clone(),
                request_id.clone(),
            );
            let registry = Arc::clone(durable);
            let claim_token = attempt_token.clone();
            let claimed = tokio::task::spawn_blocking(move || {
                let registry = registry.lock().expect("registry");
                registry.claim_send_scoped(
                    &environment,
                    &installation,
                    &engine,
                    &request,
                    &claim_token,
                    lease_seconds,
                )
            })
            .await;
            match claimed {
                Ok(Ok(true)) => {}
                Ok(Ok(false)) => {
                    return Ok(serde_json::json!({
                        "deduplicated": true,
                        "status": "outcome_unknown",
                        "requestId": request_id,
                    }));
                }
                Ok(Err(error)) => {
                    return Err(PortError::new(ErrorCode::EngineError, error.to_string()));
                }
                Err(error) => {
                    return Err(PortError::new(ErrorCode::EngineError, error.to_string()));
                }
            }
        }

        let mut rollback = ClaimRollback {
            registry: self.durable.clone(),
            ids: self.durable.as_ref().map(|_| {
                (
                    session.installation.environment_id.as_str().to_string(),
                    session.installation.installation_id.clone(),
                    session.installation.engine_id.clone(),
                    request_id.clone(),
                )
            }),
            token: attempt_token.clone(),
            armed: self.durable.is_some(),
        };

        // Отправку владеет отдельная задача: mark dispatched, RAM-бронь и IPC
        // не зависят от того, дождётся ли вызывающий. Отмена вызывающего после
        // этой точки не оставляет dispatched без реальной отправки — задача
        // доиграет sendMessage сама.
        let Some(process) = self.process.clone() else {
            return Err(PortError::new(
                ErrorCode::Disconnected,
                "адаптер остановлен",
            ));
        };
        let ledger = Arc::clone(&self.ledger);
        let durable = self.durable.clone();
        let params = serde_json::json!({
            "sessionRef": session,
            "text": text,
            "requestId": request_id,
        });
        let request_scope = RequestScope::for_session(&session).with_request_id(request_id.clone());
        let key = request_key;
        let ids = (
            session.installation.environment_id.as_str().to_string(),
            session.installation.installation_id.clone(),
            session.installation.engine_id.clone(),
            request_id,
        );
        let token = attempt_token;
        let (sender, receiver) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let (environment, installation, engine, request) = ids;
            if let Some(durable) = &durable {
                let registry = Arc::clone(durable);
                let mark_token = token.clone();
                let (mark_env, mark_install, mark_engine, mark_request) = (
                    environment.clone(),
                    installation.clone(),
                    engine.clone(),
                    request.clone(),
                );
                let marked = tokio::task::spawn_blocking(move || {
                    let registry = registry.lock().expect("registry");
                    registry.mark_dispatched_scoped(
                        &mark_env,
                        &mark_install,
                        &mark_engine,
                        &mark_request,
                        &mark_token,
                    )
                })
                .await;
                match marked {
                    Ok(Ok(true)) => {}
                    Ok(Ok(false)) => {
                        // Владелец сменился (lease/fencing) — отправлять нельзя.
                        let _ = sender.send(Ok(serde_json::json!({
                            "deduplicated": true,
                            "status": "outcome_unknown",
                            "requestId": request,
                        })));
                        return;
                    }
                    Ok(Err(error)) => {
                        let _ = sender.send(Err(PortError::new(
                            ErrorCode::EngineError,
                            error.to_string(),
                        )));
                        return;
                    }
                    Err(error) => {
                        let _ = sender.send(Err(PortError::new(
                            ErrorCode::EngineError,
                            error.to_string(),
                        )));
                        return;
                    }
                }
            }
            let mut ledger = ledger.lock().await;
            let memory_known = !ledger.claim(&key);
            drop(ledger);
            if memory_known {
                let _ = sender.send(Ok(serde_json::json!({
                    "deduplicated": true,
                    "status": "outcome_unknown",
                    "requestId": request,
                })));
                return;
            }
            let mut process = process.lock().await;
            let result = process
                .call_scoped("sendMessage", params, Some(request_scope))
                .await;
            let _ = sender.send(result);
        });
        // Отправка передана задаче: отмена вызывающего больше не откатывает
        // бронь — dispatched обязан пережить её (at-most-once).
        rollback.armed = false;
        drop(rollback);

        // Бронь НЕ снимается: при неопределённой ошибке IPC неизвестно, дошло ли
        // сообщение до движка. Повтор с тем же requestId вернёт deduplicated,
        // а не отправит второй prompt в нативную сессию.
        match receiver.await {
            Ok(result) => result,
            Err(_) => Err(PortError::new(
                ErrorCode::Disconnected,
                "отправка не завершилась: задача адаптера остановлена",
            )),
        }
    }

    async fn shutdown(&mut self) {
        self.attachments.clear();
        if let Some(slot) = self.process.take() {
            let mut process = slot.lock().await;
            let _ = process.child.kill().await;
        }
    }
}

#[cfg(test)]
mod manifest_path_tests {
    use super::*;

    #[test]
    fn bare_manifest_filename_resolves_to_current_directory() {
        let base = resolve_manifest_base(Path::new("adapter.json"));
        assert_eq!(
            base,
            std::env::current_dir().expect("cwd"),
            "bare-имя манифеста должно давать текущий каталог"
        );
        assert!(!base.as_os_str().is_empty(), "cwd не должен быть пустым");
    }

    #[test]
    fn manifest_in_directory_resolves_to_that_directory() {
        let base = resolve_manifest_base(Path::new("adapters/node-mock/manifest.json"));
        assert!(base.is_absolute(), "база должна быть абсолютной: {base:?}");
        assert!(base.ends_with("adapters/node-mock"), "{base:?}");
    }
}
