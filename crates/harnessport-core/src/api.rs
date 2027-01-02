//! Минимальный loopback Core API (R1.7).
//!
//! Только 127.0.0.1/::1, только bearer-токен владельца, только чтение
//! метаданных и поток событий. Никаких движков, remote-доступа и секретов в
//! ответах: R1 проверяет контракт, а не интеграцию.

use crate::auth::CoreAuth;
use crate::events::{EventLog, RequestLedger, request_scope_key};
use crate::grants::{Grant, GrantScope, GrantStore};
use crate::ports::plugin::PluginPort;
use crate::r7;
use crate::r8a;
use crate::registry::Registry;
use crate::remote;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use harnessport_protocol::capability::Capability;
use harnessport_protocol::capability::CapabilitySet;
use harnessport_protocol::errors::{ErrorCode, PortError};
use harnessport_protocol::events::{EventEnvelope, EventPayload};
use harnessport_protocol::identity::{EnvironmentDescriptor, EnvironmentId, SessionRef};
use harnessport_runtimes::RuntimeInventory;
use serde::Deserialize;
use serde_json::json;
use std::collections::VecDeque;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Инвентарь, собранный Environment Layer (R2).
#[derive(Clone, Debug, Default)]
pub struct InventorySnapshot {
    /// Найденные среды.
    pub environments: Vec<EnvironmentDescriptor>,
    /// Найденные runtime и контейнеры.
    pub runtimes: RuntimeInventory,
}

/// Состояние Core для headless API.
#[derive(Clone, Debug)]
pub struct CoreState {
    /// Реестр метаданных.
    pub registry: Arc<Mutex<Registry>>,
    /// Журнал событий.
    pub events: Arc<Mutex<EventLog>>,
    /// Журнал идемпотентности для send-пути адаптеров: живёт дольше адаптера.
    adapter_ledger: Arc<tokio::sync::Mutex<RequestLedger>>,
    /// Возможности подключённых адаптеров.
    pub capabilities: Vec<Capability>,
    /// RAM-реестр принятых requestId (быстрый путь, без SQLite).
    pub requests: Arc<Mutex<RequestLedger>>,
    /// Авторизация.
    pub auth: Arc<CoreAuth>,
    /// Закреплённый дескриптор каталога состояния (anchored SQLite).
    _state_guard: Option<StateAnchor>,
    /// Read-only инвентарь R2.
    inventory: Arc<Mutex<InventorySnapshot>>,
    /// Windows: открытый handle каталога состояния (ancestor swap).
    #[cfg(windows)]
    _win_dir_guard: Option<std::sync::Arc<Vec<crate::win_acl::FileGuard>>>,
    /// Активные Connector-сессии: ровно одна на EnvironmentId.
    pub connectors: ConnectorSessions,
    /// Operator-configured binding для production watch-пути.
    watch_binding: Arc<Mutex<Option<WatchBinding>>>,
    /// R7 provision/approval state, operator bindings/grants and retained
    /// observer attachments.
    pub(crate) r7: Arc<Mutex<r7::R7State>>,
    pub(crate) r7_config: Arc<Mutex<r7::R7Config>>,
    pub(crate) r7_attachments: Arc<Mutex<std::collections::HashMap<String, r7::AttachmentHandle>>>,
    pub(crate) r7_attachment_slots: Arc<tokio::sync::Semaphore>,
    pub(crate) r7_attachment_counter: Arc<std::sync::atomic::AtomicU64>,
    pub(crate) r7_mcp_slots: Arc<tokio::sync::Semaphore>,
    /// Single-flight для R7 discovery/refresh: параллельный refresh не должен
    /// одновременно запускать адаптеры и публиковать устаревшие снимки.
    pub(crate) r7_discovery_lock: Arc<tokio::sync::Mutex<()>>,
    /// Каталог состояния (ownership-записи R8a).
    pub(crate) state_dir: Arc<std::path::PathBuf>,
    /// R8a owned sandbox / external attachments.
    pub(crate) r8a: Arc<Mutex<r8a::R8aState>>,
    /// R8a operator configuration.
    pub(crate) r8a_config: Arc<Mutex<r8a::R8aConfig>>,
    /// R8b remote host manager (config, sessions, durable metadata).
    pub(crate) r8b: Arc<remote::R8bManager>,
    /// Test-only барьер на границе create (детерминированная гонка).
    #[cfg(test)]
    pub(crate) r8a_create_barrier: Arc<Mutex<Option<Arc<tokio::sync::Barrier>>>>,
    /// Эксклюзивная OS-блокировка state dir (последний field: снимается после registry).
    _state_lock: Arc<crate::state_lock::StateLock>,
}

/// Реестр Connector-слотов: среда резервируется до spawn.
#[derive(Clone, Default)]
pub struct ConnectorSessions(
    std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, ConnectorSlot>>>,
);

enum ConnectorSlot {
    Reserved,
    Active(std::sync::Arc<tokio::sync::Mutex<harnessport_environments::wsl::ConnectorSession>>),
}

impl std::fmt::Debug for ConnectorSessions {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ConnectorSessions")
    }
}

impl ConnectorSessions {
    fn key(environment_id: &harnessport_protocol::identity::EnvironmentId) -> String {
        environment_id.as_str().to_string()
    }

    /// Занимает слот до spawn; повторный connect отклоняется сразу.
    pub fn reserve(
        &self,
        environment_id: &harnessport_protocol::identity::EnvironmentId,
    ) -> Result<(), PortError> {
        let mut sessions = self.0.lock().map_err(|_| {
            PortError::new(ErrorCode::EngineError, "реестр Connector-сессий отравлен")
        })?;
        let key = Self::key(environment_id);
        if sessions.contains_key(&key) {
            return Err(PortError::new(
                ErrorCode::EngineError,
                format!("Connector-сессия для {key} уже активна"),
            ));
        }
        sessions.insert(key, ConnectorSlot::Reserved);
        Ok(())
    }

    /// Переводит резерв в активную сессию.
    pub fn activate(
        &self,
        session: harnessport_environments::wsl::ConnectorSession,
    ) -> Result<(), PortError> {
        let mut sessions = self.0.lock().map_err(|_| {
            PortError::new(ErrorCode::EngineError, "реестр Connector-сессий отравлен")
        })?;
        let key = session.environment_id.as_str().to_string();
        match sessions.get_mut(&key) {
            Some(slot @ ConnectorSlot::Reserved) => {
                *slot =
                    ConnectorSlot::Active(std::sync::Arc::new(tokio::sync::Mutex::new(session)));
                Ok(())
            }
            _ => Err(PortError::new(
                ErrorCode::EngineError,
                format!("слот {key} не зарезервирован"),
            )),
        }
    }

    /// Снимает резерв при ошибке spawn/handshake.
    pub fn release(&self, environment_id: &harnessport_protocol::identity::EnvironmentId) {
        if let Ok(mut sessions) = self.0.lock() {
            let key = Self::key(environment_id);
            if matches!(sessions.get(&key), Some(ConnectorSlot::Reserved)) {
                sessions.remove(&key);
            }
        }
    }

    /// Забирает активную сессию; резерв при этом снимается.
    pub fn take(
        &self,
        environment_id: &harnessport_protocol::identity::EnvironmentId,
    ) -> Option<std::sync::Arc<tokio::sync::Mutex<harnessport_environments::wsl::ConnectorSession>>>
    {
        let mut sessions = self.0.lock().ok()?;
        let key = Self::key(environment_id);
        // Pending reserve снимает только его владелец через release.
        if matches!(sessions.get(&key), Some(ConnectorSlot::Reserved)) {
            return None;
        }
        match sessions.remove(&key) {
            Some(ConnectorSlot::Active(session)) => Some(session),
            _ => None,
        }
    }

    /// Удаляет слот, только если там всё ещё та же сессия (crash cleanup).
    pub fn remove_if_same(
        &self,
        environment_id: &harnessport_protocol::identity::EnvironmentId,
        expected: &std::sync::Arc<
            tokio::sync::Mutex<harnessport_environments::wsl::ConnectorSession>,
        >,
    ) -> bool {
        let Ok(mut sessions) = self.0.lock() else {
            return false;
        };
        let key = Self::key(environment_id);
        let same = matches!(
            sessions.get(&key),
            Some(ConnectorSlot::Active(current)) if std::sync::Arc::ptr_eq(current, expected)
        );
        if same {
            sessions.remove(&key);
        }
        same
    }

    /// Активная сессия без изъятия слота (для scoped request).
    pub fn session(
        &self,
        environment_id: &harnessport_protocol::identity::EnvironmentId,
    ) -> Option<std::sync::Arc<tokio::sync::Mutex<harnessport_environments::wsl::ConnectorSession>>>
    {
        let sessions = self.0.lock().ok()?;
        match sessions.get(&Self::key(environment_id)) {
            Some(ConnectorSlot::Active(session)) => Some(session.clone()),
            _ => None,
        }
    }

    pub fn len(&self) -> usize {
        self.0.lock().map(|sessions| sessions.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Unix держит каталог открытым; Windows — без fd, путь обычный.
#[cfg(unix)]
type StateAnchor = Arc<crate::state_dir::StateDir>;
#[cfg(not(unix))]
type StateAnchor = ();

/// Бронь в RAM + SQLite с откатом RAM при ошибке БД.
///
/// Вся работа — в одном блокирующем вызове: если async-future отменят, задача
/// в blocking pool всё равно доиграет до конца и снимет RAM-бронь при ошибке,
/// а не оставит её «висеть» без записи в SQLite.
pub(crate) fn claim_durably(
    requests: &std::sync::Mutex<RequestLedger>,
    registry: &std::sync::Mutex<Registry>,
    key: &str,
    environment_id: &str,
    installation_id: &str,
    engine_id: &str,
    request_id: &str,
) -> Result<bool, PortError> {
    {
        let mut ledger = requests.lock().expect("requests");
        if !ledger.claim(key) {
            return Ok(false);
        }
    }
    let outcome = {
        let registry = registry.lock().expect("registry");
        registry.claim_request_scoped(environment_id, installation_id, engine_id, request_id)
    };
    match outcome {
        Ok(true) => Ok(true),
        Ok(false) => {
            // Бронь БД не приняла: RAM-резерв нельзя оставлять навсегда, иначе
            // этот Core будет отвечать deduplicated и после снятия строки.
            let mut ledger = requests.lock().expect("requests");
            let _ = ledger.release(key);
            Ok(false)
        }
        Err(error) => {
            let mut ledger = requests.lock().expect("requests");
            let _ = ledger.release(key);
            Err(PortError::new(ErrorCode::EngineError, error.to_string()))
        }
    }
}

impl CoreState {
    /// Создаёт состояние: реестр в файле каталога состояния, авторизация рядом.
    ///
    /// Файл, а не память: scoped requestId, задачи и курсоры должны переживать
    /// перезапуск Core (B2).
    pub fn new(state_dir: &std::path::Path) -> Result<Self, PortError> {
        // Сначала удерживаем доверенную цепочку предков: handle-ы живут в
        // CoreState, проверка DACL идёт на handle. Затем token на одном handle.
        #[cfg(windows)]
        let win_dir_guard = {
            // Каталог должен существовать с owner-only DACL до удержания chain.
            crate::win_acl::ensure_secure_dir(state_dir).map_err(|error| {
                PortError::new(ErrorCode::EngineError, format!("state dir ACL: {error}"))
            })?;
            crate::win_acl::reject_reparse_ancestors(state_dir).map_err(|error| {
                PortError::new(ErrorCode::EngineError, format!("state ancestors: {error}"))
            })?;
            std::sync::Arc::new(crate::win_acl::hold_ancestor_chain(state_dir).map_err(
                |error| PortError::new(ErrorCode::EngineError, format!("state chain: {error}")),
            )?)
        };
        // Preflight существующих чувствительных файлов ДО записи token/DB.
        #[cfg(windows)]
        for name in [
            "api-token",
            "registry.sqlite",
            "registry.sqlite-wal",
            "registry.sqlite-shm",
            "registry.sqlite-journal",
        ] {
            let path = state_dir.join(name);
            if path.exists() {
                crate::win_acl::verify_path_handle(&path).map_err(|error| {
                    PortError::new(ErrorCode::EngineError, format!("{name} preflight: {error}"))
                })?;
            }
        }
        // Эксклюзивная OS-блокировка каталога состояния до любых записей
        // (token/registry/r8a/r8b): второй Core с тем же --state отклоняется
        // до мутации. Guard живёт в CoreState; выход процесса снимает flock.
        #[cfg(unix)]
        let state_guard = Arc::new(crate::state_dir::StateDir::open(state_dir)?);
        #[cfg(not(unix))]
        let state_guard: StateAnchor = ();
        #[cfg(unix)]
        let state_lock = Arc::new(crate::state_lock::lock_unix(&state_guard)?);
        #[cfg(windows)]
        let state_lock = {
            let lock_path = state_dir.join("core.lock");
            crate::win_acl::create_secure_empty_file(&lock_path).map_err(|error| {
                PortError::new(
                    ErrorCode::EngineError,
                    format!("core.lock создание: {error}"),
                )
            })?;
            crate::win_acl::verify_path_handle(&lock_path).map_err(|error| {
                PortError::new(ErrorCode::EngineError, format!("core.lock ACL: {error}"))
            })?;
            Arc::new(crate::state_lock::lock_windows(&lock_path)?)
        };
        #[cfg(not(any(unix, windows)))]
        let state_lock = Arc::new(crate::state_lock::lock_unsupported()?);
        // Закреплённый дескриптор каталога: SQLite открывается через
        // `/proc/self/fd/<fd>/registry.sqlite`, а не по строковому пути, поэтому
        // подмена entry в родителе между проверкой и open не срабатывает.
        // Остаётся: symlink самого файла проверяется lstat-ом ниже, а предки
        // должны быть доверенными (см. threat model в state_dir.rs).
        #[cfg(unix)]
        let registry_path = state_guard.anchored_path("registry.sqlite");
        #[cfg(not(unix))]
        let registry_path = state_dir.join("registry.sqlite");
        let auth = CoreAuth::load_or_create(state_dir)?;
        // Листовая подмена файла симлинком: отказ до открытия SQLite.
        if let Ok(metadata) = std::fs::symlink_metadata(&registry_path) {
            if metadata.file_type().is_symlink() {
                return Err(PortError::new(
                    ErrorCode::EngineError,
                    "registry.sqlite не должен быть симлинком",
                ));
            }
        }
        // На не-Linux путь резолвится заново. Создаём файл через проверенный
        // dirfd, открываем SQLite по пути и сверяем inode: подмена предка до
        // открытия SQLite обнаруживается. Окно после сверки остаётся — SQLite
        // не принимает fd, поэтому это сужение, а не полная привязка.
        #[cfg(all(unix, not(target_os = "linux")))]
        let anchored_file = {
            state_guard.verify_same_inode()?;
            state_guard.open_file_anchored("registry.sqlite")?
        };
        #[cfg(windows)]
        {
            crate::win_acl::create_secure_empty_file(&state_dir.join("registry.sqlite")).map_err(
                |error| {
                    PortError::new(
                        ErrorCode::EngineError,
                        format!("registry.sqlite до open: {error}"),
                    )
                },
            )?;
            for name in [
                "registry.sqlite-wal",
                "registry.sqlite-shm",
                "registry.sqlite-journal",
            ] {
                let candidate = state_dir.join(name);
                if candidate.exists() {
                    crate::win_acl::verify_path_handle(&candidate).map_err(|error| {
                        PortError::new(
                            ErrorCode::EngineError,
                            format!("{name} ACL до open: {error}"),
                        )
                    })?;
                }
            }
        }
        let registry = Registry::open(&registry_path).map_err(|error| {
            let code = match error {
                crate::registry::RegistryError::Incompatible { .. } => {
                    ErrorCode::IncompatibleVersion
                }
                _ => ErrorCode::EngineError,
            };
            PortError::new(code, error.to_string())
        })?;
        let persisted_event_cursor = registry
            .load_cursor(crate::events::DEFAULT_STREAM_ID)
            .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?;
        let event_log = EventLog::resume(
            crate::events::DEFAULT_STREAM_ID,
            1_000,
            persisted_event_cursor,
        )?;
        #[cfg(all(unix, not(target_os = "linux")))]
        state_guard.verify_file_same_inode(&anchored_file, "registry.sqlite")?;
        #[cfg(windows)]
        for name in [
            "registry.sqlite",
            "registry.sqlite-wal",
            "registry.sqlite-shm",
            "registry.sqlite-journal",
        ] {
            let path = state_dir.join(name);
            if path.exists() {
                crate::win_acl::verify_secure_inherited(&path).map_err(|error| {
                    PortError::new(ErrorCode::EngineError, format!("{name} ACL: {error}"))
                })?;
            }
        }
        Ok(Self {
            registry: Arc::new(Mutex::new(registry)),
            events: Arc::new(Mutex::new(event_log)),
            capabilities: Vec::new(),
            requests: Arc::new(Mutex::new(RequestLedger::new())),
            adapter_ledger: Arc::new(tokio::sync::Mutex::new(RequestLedger::new())),
            auth: Arc::new(auth),
            _state_guard: Some(state_guard),
            inventory: Arc::new(Mutex::new(InventorySnapshot::default())),
            #[cfg(windows)]
            _win_dir_guard: Some(win_dir_guard),
            connectors: ConnectorSessions::default(),
            watch_binding: Arc::new(Mutex::new(None)),
            r7: Arc::new(Mutex::new(r7::R7State::default())),
            r7_config: Arc::new(Mutex::new(r7::R7Config::default())),
            r7_attachments: Arc::new(Mutex::new(std::collections::HashMap::new())),
            r7_attachment_slots: Arc::new(tokio::sync::Semaphore::new(8)),
            r7_attachment_counter: Arc::new(std::sync::atomic::AtomicU64::new(1)),
            r7_mcp_slots: Arc::new(tokio::sync::Semaphore::new(16)),
            r7_discovery_lock: Arc::new(tokio::sync::Mutex::new(())),
            state_dir: Arc::new(state_dir.to_path_buf()),
            r8a: Arc::new(Mutex::new(r8a::R8aState::load(state_dir)?)),
            r8a_config: Arc::new(Mutex::new(r8a::R8aConfig::default())),
            r8b: Arc::new(remote::R8bManager::new(state_dir)?),
            #[cfg(test)]
            r8a_create_barrier: Arc::new(Mutex::new(None)),
            _state_lock: state_lock,
        })
    }

    /// Заменяет инвентарь сред и runtime.
    pub fn set_inventory(&self, snapshot: InventorySnapshot) {
        if let Ok(mut inventory) = self.inventory.lock() {
            *inventory = snapshot;
        }
    }

    /// Текущий инвентарь.
    pub fn inventory_snapshot(&self) -> InventorySnapshot {
        self.inventory
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// Пытается «забронировать» requestId в области environment+installation.
    ///
    /// Два уровня: сначала RAM-реестр (быстро, без диска), затем SQLite
    /// (переживает перезапуск). Повтор в том же процессе отсекается RAM-ом и до
    /// диска не доходит; повтор после рестарта отсекает SQLite.
    pub fn claim_request(
        &self,
        environment_id: &str,
        installation_id: &str,
        request_id: &str,
    ) -> Result<bool, PortError> {
        let key = request_scope_key(environment_id, installation_id, request_id);
        claim_durably(
            &self.requests,
            &self.registry,
            &key,
            environment_id,
            installation_id,
            "",
            request_id,
        )
    }

    /// Асинхронная бронь для HTTP: синхронный SQLite не держит async-воркер.
    pub async fn claim_request_async(
        &self,
        environment_id: &str,
        installation_id: &str,
        request_id: &str,
    ) -> Result<bool, PortError> {
        let requests = Arc::clone(&self.requests);
        let registry = Arc::clone(&self.registry);
        let (environment, installation, request) = (
            environment_id.to_string(),
            installation_id.to_string(),
            request_id.to_string(),
        );
        let key = request_scope_key(&environment, &installation, &request);
        // Вся бронь — в blocking pool: отмена future не оставит RAM-бронь без
        // записи в SQLite, closure доиграет и сама снимет её при ошибке БД.
        tokio::task::spawn_blocking(move || {
            claim_durably(
                &requests,
                &registry,
                &key,
                &environment,
                &installation,
                "",
                &request,
            )
        })
        .await
        .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?
    }

    /// Общий журнал идемпотентности для `ProcessAdapter::send_message`.
    ///
    /// Адаптер пересоздаётся при разрыве транспорта, но бронь requestId должна
    /// пережить перезапуск: повтор после неопределённой ошибки недопустим.
    pub fn idempotency_ledger(&self) -> Arc<tokio::sync::Mutex<RequestLedger>> {
        Arc::clone(&self.adapter_ledger)
    }

    /// Запускает адаптер из манифеста с общим журналом идемпотентности.
    ///
    /// Журнал передаётся прямо в конструктор (он обязателен), поэтому адаптер
    /// не «донастраивается» после создания. Фабрика использует журнал Core;
    /// вызывающий код вне Core может собрать адаптер только с явным журналом.
    /// Политику (capabilities/grants) задаёт тот, кто знает установку.
    pub async fn start_adapter(
        &self,
        manifest: harnessport_protocol::ipc::PluginManifest,
    ) -> Result<crate::plugin_process::ProcessAdapter, PortError> {
        crate::plugin_process::ProcessAdapter::start(
            manifest,
            self.idempotency_ledger(),
            Arc::clone(&self.registry),
        )
        .await
    }

    /// То же, но из файла манифеста.
    pub async fn start_adapter_from_manifest_path(
        &self,
        path: &std::path::Path,
    ) -> Result<crate::plugin_process::ProcessAdapter, PortError> {
        self.start_adapter_from_manifest_path_with_env(path, std::collections::BTreeMap::new())
            .await
    }

    /// То же, но с проверенным операторским env allowlist для binding.
    pub async fn start_adapter_from_manifest_path_with_env(
        &self,
        path: &std::path::Path,
        env: std::collections::BTreeMap<String, String>,
    ) -> Result<crate::plugin_process::ProcessAdapter, PortError> {
        crate::plugin_process::ProcessAdapter::from_manifest_path_with_env(
            path,
            self.idempotency_ledger(),
            Arc::clone(&self.registry),
            env,
        )
        .await
    }

    /// Запуск адаптера по манифесту с обязательной сверкой engine binding до
    /// spawn (strict manifest + revalidation того же разобранного файла).
    pub async fn start_adapter_from_manifest_path_for_engine(
        &self,
        path: &std::path::Path,
        expected_engine: &str,
    ) -> Result<crate::plugin_process::ProcessAdapter, PortError> {
        crate::plugin_process::ProcessAdapter::from_manifest_path_for_engine(
            path,
            self.idempotency_ledger(),
            Arc::clone(&self.registry),
            expected_engine,
        )
        .await
    }

    /// То же, но с allowlisted env и обязательной сверкой engine binding.
    pub async fn start_adapter_from_manifest_path_with_env_for_engine(
        &self,
        path: &std::path::Path,
        env: std::collections::BTreeMap<String, String>,
        expected_engine: &str,
    ) -> Result<crate::plugin_process::ProcessAdapter, PortError> {
        crate::plugin_process::ProcessAdapter::from_manifest_path_with_env_for_engine(
            path,
            self.idempotency_ledger(),
            Arc::clone(&self.registry),
            env,
            expected_engine,
        )
        .await
    }

    /// Production ingestion watchSession: adapter events → типизированные
    /// EventEnvelope → EventLog. Текст истории в payload не попадает.
    pub async fn ingest_watch_events(
        &self,
        adapter: &mut crate::plugin_process::ProcessAdapter,
        session: &SessionRef,
        max_events: u32,
    ) -> Result<Vec<EventEnvelope>, PortError> {
        let events = adapter.watch_events(session.clone(), max_events).await?;
        // Сначала полная проверка identity всех событий, потом запись: чужой
        // scope не должен ни попасть в EventLog, ни вызвать частичную запись.
        let mut envelopes = Vec::new();
        for (index, event) in events.iter().enumerate() {
            let returned: SessionRef =
                serde_json::from_value(event.get("session_ref").cloned().ok_or_else(|| {
                    PortError::new(ErrorCode::EngineError, "watch-событие без session_ref")
                })?)
                .map_err(|error| {
                    PortError::new(
                        ErrorCode::EngineError,
                        format!("watch-событие: некорректный session_ref: {error}"),
                    )
                })?;
            if returned.installation.environment_id != session.installation.environment_id
                || returned.installation.engine_id != session.installation.engine_id
                || returned.installation.installation_id != session.installation.installation_id
                || returned.native_session_id != session.native_session_id
            {
                return Err(PortError::permission_required(
                    "адаптер вернул событие чужого scope: запись отклонена",
                ));
            }
            let payload = match event.get("type").and_then(|value| value.as_str()) {
                Some("message") => EventPayload::Message {
                    session_ref: session.clone(),
                    message_id: format!("{}:{index}", session.native_session_id),
                    role: event
                        .get("role")
                        .and_then(|value| value.as_str())
                        .unwrap_or("assistant")
                        .to_string(),
                },
                Some("turn") => EventPayload::Session {
                    session_ref: session.clone(),
                    state: if event.get("state").and_then(|value| value.as_str()) == Some("started")
                    {
                        "running".to_string()
                    } else {
                        "idle".to_string()
                    },
                },
                _ => continue,
            };
            envelopes.push(
                EventEnvelope::new(session.installation.environment_id.clone(), payload)
                    .with_session(session.clone()),
            );
        }
        for envelope in &envelopes {
            self.append_event(envelope.clone())?;
        }
        Ok(envelopes)
    }

    /// Operator-configured watch binding: манифест + конкретная среда/установка.
    pub fn set_watch_binding(&self, binding: Option<WatchBinding>) {
        *self.watch_binding.lock().expect("watch binding") = binding;
    }

    /// Operator grants для R7 tasks/tools. Клиент не может их выдать через API.
    pub fn set_r7_grants(&self, grants: GrantStore) {
        let mut config = self.r7_config.lock().expect("r7 config");
        config.grants = grants;
        config.generation = config.generation.wrapping_add(1);
    }

    /// Operator-configured independent adapter installations for R7 discovery.
    pub fn set_r7_bindings(&self, bindings: Vec<WatchBinding>) {
        let mut config = self.r7_config.lock().expect("r7 config");
        config.bindings = bindings;
        config.generation = config.generation.wrapping_add(1);
    }

    /// Allowlisted env для operator bindings (ключ — точная identity binding).
    pub fn set_r7_binding_envs(&self, envs: Vec<crate::r7_config::BindingEnv>) {
        let mut config = self.r7_config.lock().expect("r7 config");
        config.binding_envs = envs;
        config.generation = config.generation.wrapping_add(1);
    }

    /// Trusted local MCP fixture executable; no client-supplied path.
    pub fn set_r7_environments(
        &self,
        environments: Vec<harnessport_protocol::identity::EnvironmentDescriptor>,
    ) {
        self.r7_config.lock().expect("r7 config").environments = environments;
    }

    pub fn set_r7_mcp_server(&self, path: std::path::PathBuf) {
        self.r7_config.lock().expect("r7 config").mcp_server = Some(path);
    }

    /// Fixture-only approval/question creation; disabled in shipped default.
    pub fn enable_r7_fixture_approvals(&self) {
        self.r7_config.lock().expect("r7 config").fixture_approvals = true;
    }

    pub(crate) fn r7_grant_allows(&self, permission: &str, scope: &GrantScope) -> bool {
        let now = std::time::SystemTime::now();
        let config = self.r7_config.lock().expect("r7 config");
        config.grants.allows(permission, scope, now)
            || config.remote_grants.allows(permission, scope, now)
    }

    pub(crate) fn r7_binding_for(&self, session: &SessionRef) -> Option<WatchBinding> {
        let config = self.r7_config.lock().expect("r7 config");
        config
            .bindings
            .iter()
            .chain(config.remote_bindings.iter())
            .find(|binding| {
                binding.environment_id == session.installation.environment_id
                    && binding.installation_id == session.installation.installation_id
                    && binding.engine_id == session.installation.engine_id
            })
            .cloned()
    }

    pub(crate) fn r7_mcp_server(&self) -> Option<std::path::PathBuf> {
        self.r7_config.lock().expect("r7 config").mcp_server.clone()
    }

    pub(crate) fn r7_fixture_approvals(&self) -> bool {
        self.r7_config.lock().expect("r7 config").fixture_approvals
    }

    pub(crate) fn registry_handle(&self) -> Arc<Mutex<Registry>> {
        Arc::clone(&self.registry)
    }

    pub(crate) fn auth_accepts(&self, headers: &HeaderMap) -> bool {
        authorized(self, headers)
    }

    /// Задаёт ёмкость журнала событий (для проверки вытеснения).
    pub fn with_event_capacity(self, capacity: usize) -> Self {
        self.events.lock().expect("events").set_capacity(capacity);
        self
    }

    /// Единая durable точка записи события в общий журнал: sequence
    /// фиксируется в Registry до появления события в памяти, поэтому рестарт
    /// продолжает монотонную нумерацию и не переиспользует старые cursor.
    pub fn append_event(&self, envelope: EventEnvelope) -> Result<bool, PortError> {
        let mut log = self.events.lock().expect("events");
        let stream_id = log.stream_id().to_string();
        let registry = self.registry.lock().expect("registry");
        log.append_durable(envelope, |sequence| {
            registry
                .save_cursor(&stream_id, sequence)
                .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))
        })
    }

    /// Добавляет возможность адаптера.
    pub fn with_capabilities(mut self, capabilities: Vec<Capability>) -> Self {
        self.capabilities = capabilities;
        self
    }
}

/// Отклоняет привязку не к loopback.
pub fn ensure_loopback(bind: SocketAddr) -> Result<SocketAddr, PortError> {
    match bind.ip() {
        IpAddr::V4(address) if address.is_loopback() => Ok(bind),
        IpAddr::V6(address) if address.is_loopback() => Ok(bind),
        other => Err(PortError::new(
            ErrorCode::PermissionRequired,
            format!("bind {other} запрещён: Core API слушает только loopback"),
        )),
    }
}

/// Строит router локального API.
pub fn build_router(state: CoreState) -> Router {
    Router::new()
        .route("/v1/health", get(health))
        .route("/v1/environments", get(environments))
        .route("/v1/runtimes", get(runtimes))
        .route("/v1/capabilities", get(capabilities))
        .route("/v1/events", get(events))
        .route("/v1/watch", post(watch))
        .route("/v1/sessions", get(sessions))
        .route("/v1/requests", post(claim_request_endpoint))
        .route(
            "/v1/requests/{environment_id}/{installation_id}/{request_id}",
            get(request_status),
        )
        .merge(r7::router())
        .merge(r8a::routes())
        .merge(remote::routes())
        .with_state(state)
}

/// Operator-configured watch target: манифест адаптера жёстко привязан к
/// одной среде/установке/движку. Caller-supplied SessionRef не может их подменить.
#[derive(Clone, Debug)]
pub struct WatchBinding {
    /// Путь к манифесту адаптера.
    pub manifest: std::path::PathBuf,
    /// Среда, к которой относится установка.
    pub environment_id: EnvironmentId,
    /// Идентификатор установки.
    pub installation_id: String,
    /// Движок адаптера.
    pub engine_id: String,
}

#[derive(Deserialize)]
struct CursorQuery {
    #[serde(default)]
    cursor: u64,
    #[serde(default)]
    environment_id: Option<String>,
    #[serde(default)]
    installation_id: Option<String>,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    stream_id: Option<String>,
    #[serde(default)]
    task_id: Option<String>,
}

async fn health() -> Json<serde_json::Value> {
    Json(json!({ "status": "ok", "protocolVersion": "1" }))
}

fn authorized(state: &CoreState, headers: &HeaderMap) -> bool {
    let header = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let token = header.strip_prefix("Bearer ").unwrap_or_default();
    state.auth.accepts(token)
}

fn unauthorized() -> Response {
    let error = PortError::new(ErrorCode::NotAuthenticated, "нужен bearer-токен");
    (StatusCode::UNAUTHORIZED, Json(error)).into_response()
}

fn bad_request(message: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(PortError::new(ErrorCode::EngineError, message)),
    )
        .into_response()
}

async fn environments(State(state): State<CoreState>, headers: HeaderMap) -> Response {
    if !authorized(&state, &headers) {
        return unauthorized();
    }
    let discovered = state.inventory_snapshot().environments;
    let registry = state.registry.lock().expect("registry");
    match registry.list_environments() {
        Ok(mut items) => {
            let mut seen: std::collections::BTreeSet<String> = items
                .iter()
                .map(|item| item.id.as_str().to_string())
                .collect();
            for environment in discovered {
                if seen.insert(environment.id.as_str().to_string()) {
                    items.push(environment);
                }
            }
            Json(json!({ "items": items })).into_response()
        }
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(PortError::new(ErrorCode::EngineError, error.to_string())),
        )
            .into_response(),
    }
}

async fn runtimes(State(state): State<CoreState>, headers: HeaderMap) -> Response {
    if !authorized(&state, &headers) {
        return unauthorized();
    }
    let inventory = state.inventory_snapshot();
    Json(json!({
        "runtimes": inventory.runtimes.runtimes,
        "containers": inventory.runtimes.containers,
        "origin": "external",
        "control": "observe",
    }))
    .into_response()
}

async fn capabilities(State(state): State<CoreState>, headers: HeaderMap) -> Response {
    if !authorized(&state, &headers) {
        return unauthorized();
    }
    Json(json!({
        "items": state.capabilities,
        "r8b": harnessport_protocol::remote::RemoteCapabilities::default()
    }))
    .into_response()
}

async fn sessions(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Query(query): Query<CursorQuery>,
) -> Response {
    if !authorized(&state, &headers) {
        return unauthorized();
    }
    let Some(environment_id) = query.environment_id else {
        return bad_request("нужен environment_id");
    };
    let requested = match EnvironmentId::new(environment_id) {
        Ok(value) => value,
        Err(error) => return bad_request(&error.to_string()),
    };
    let registry = state.registry.lock().expect("registry");
    let known = match registry.list_environments() {
        Ok(items) => items,
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(PortError::new(ErrorCode::EngineError, error.to_string())),
            )
                .into_response();
        }
    };
    if !known.iter().any(|item| item.id == requested) {
        // Чужой/неизвестный scope не раскрывает даже список сессий.
        return (
            StatusCode::FORBIDDEN,
            Json(PortError::permission_required(
                "окружение не зарегистрировано в этом Core",
            )),
        )
            .into_response();
    }
    match registry.list_sessions() {
        Ok(items) => {
            let filtered: Vec<_> = items
                .into_iter()
                .filter(|item| item.session.installation.environment_id == requested)
                .collect();
            Json(json!({ "items": filtered })).into_response()
        }
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(PortError::new(ErrorCode::EngineError, error.to_string())),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct RequestClaim {
    environment_id: String,
    installation_id: String,
    request_id: String,
}

/// Приём запроса: это именно бронь requestId, а не создание задачи.
///
/// Возвращает 201 на новую область, 409 `BUSY` на повтор. Забронированный
/// requestId можно прочитать через `GET /v1/requests/...` (в том числе после
/// перезапуска Core) — 201 не выдаёт себя за созданную задачу.
/// Проверяет идентификатор области: он должен однозначно читаться из URL.
fn validate_scope_id(field: &str, value: &str) -> Result<(), String> {
    if value.trim().is_empty() {
        return Err(format!("{field} не может быть пустым"));
    }
    if value != value.trim() {
        return Err(format!("{field} не должен содержать пробелы по краям"));
    }
    if value == "." || value == ".." {
        return Err(format!(
            "{field} не может быть '.' или '..' (нормализуется URL)"
        ));
    }
    if value
        .chars()
        .any(|ch| ch == '/' || ch == '\\' || ch.is_control())
    {
        return Err(format!(
            "{field} не должен содержать '/', '\\' или управляющие символы"
        ));
    }
    if value.chars().count() > 128 {
        return Err(format!("{field} длиннее 128 символов"));
    }
    Ok(())
}

async fn claim_request_endpoint(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Json(body): Json<RequestClaim>,
) -> Response {
    if !authorized(&state, &headers) {
        return unauthorized();
    }
    // Идентификаторы должны переживать путь URL: клиенты нормализуют сегменты
    // "." и "..", поэтому такие значения нельзя даже принимать в бронь.
    for (field, value) in [
        ("environment_id", body.environment_id.as_str()),
        ("installation_id", body.installation_id.as_str()),
        ("request_id", body.request_id.as_str()),
    ] {
        if let Err(message) = validate_scope_id(field, value) {
            return bad_request(&message);
        }
    }
    // Синхронный SQLite не должен держать async-воркер: только async-обёртка.
    match state
        .claim_request_async(
            &body.environment_id,
            &body.installation_id,
            &body.request_id,
        )
        .await
    {
        Ok(true) => (
            StatusCode::CREATED,
            Json(json!({
                "accepted": true,
                "requestId": body.request_id,
                "environmentId": body.environment_id,
                "installationId": body.installation_id,
            })),
        )
            .into_response(),
        Ok(false) => (
            StatusCode::CONFLICT,
            Json(json!({
                "code": "BUSY",
                "message": "requestId уже принят в этой области",
                "requestId": body.request_id,
            })),
        )
            .into_response(),
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, Json(error)).into_response(),
    }
}

/// Читает забронированный requestId (persisted, переживает рестарт).
async fn request_status(
    State(state): State<CoreState>,
    headers: HeaderMap,
    axum::extract::Path((environment_id, installation_id, request_id)): axum::extract::Path<(
        String,
        String,
        String,
    )>,
) -> Response {
    if !authorized(&state, &headers) {
        return unauthorized();
    }
    let registry_handle = Arc::clone(&state.registry);
    let lookup = (
        environment_id.clone(),
        installation_id.clone(),
        request_id.clone(),
    );
    let found = tokio::task::spawn_blocking(move || {
        let registry = registry_handle.lock().expect("registry");
        registry.has_request(&lookup.0, &lookup.1, &lookup.2)
    })
    .await;
    match found {
        Ok(inner) => match inner {
            Ok(true) => Json(json!({
                "accepted": true,
                "requestId": request_id,
                "environmentId": environment_id,
                "installationId": installation_id,
            }))
            .into_response(),
            Ok(false) => (
                StatusCode::NOT_FOUND,
                Json(json!({ "accepted": false, "requestId": request_id })),
            )
                .into_response(),
            Err(error) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(PortError::new(ErrorCode::EngineError, error.to_string())),
            )
                .into_response(),
        },
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(PortError::new(ErrorCode::EngineError, error.to_string())),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct WatchRequest {
    session_ref: SessionRef,
    #[serde(default)]
    max_events: Option<u32>,
}

/// Production watch-путь: Core сам запускает operator-configured адаптер,
/// проверяет capability negotiation и scope, затем пишет события в EventLog.
async fn watch(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Json(request): Json<WatchRequest>,
) -> Response {
    if !authorized(&state, &headers) {
        return unauthorized();
    }
    let Some(binding) = state.watch_binding.lock().expect("watch binding").clone() else {
        return bad_request("watch adapter не сконфигурирован");
    };
    let session = request.session_ref;
    if session.installation.engine_id != binding.engine_id
        || session.installation.environment_id != binding.environment_id
        || session.installation.installation_id != binding.installation_id
    {
        return (
            StatusCode::FORBIDDEN,
            Json(PortError::permission_required(
                "session_ref не соответствует watch binding (environment/installation/engine)",
            )),
        )
            .into_response();
    }
    let mut adapter = match state
        .start_adapter_from_manifest_path_for_engine(&binding.manifest, &binding.engine_id)
        .await
    {
        Ok(adapter) => adapter,
        Err(error) => return (StatusCode::BAD_GATEWAY, Json(error)).into_response(),
    };
    let capabilities = match adapter.detect(binding.environment_id.clone()).await {
        Ok(capabilities) => capabilities,
        Err(error) => {
            adapter.shutdown().await;
            return (StatusCode::BAD_GATEWAY, Json(error)).into_response();
        }
    };
    if !capabilities
        .iter()
        .any(|capability| capability.name == "session.watch" && capability.supported)
    {
        adapter.shutdown().await;
        return (
            StatusCode::BAD_GATEWAY,
            Json(PortError::unsupported("адаптер не заявил session.watch")),
        )
            .into_response();
    }
    let grant = Grant {
        id: format!("watch-{}", session.native_session_id),
        permission: "session.watch".to_string(),
        scope: GrantScope {
            environment_id: binding.environment_id.clone(),
            installation_id: Some(binding.installation_id.clone()),
            engine_id: Some(binding.engine_id.clone()),
            session_ref: Some(session.clone()),
            task_id: None,
        },
        expires_at: std::time::SystemTime::now() + Duration::from_secs(300),
    };
    adapter = adapter.with_policy(
        CapabilitySet::from([Capability::supported("session.watch")]),
        GrantStore::from([grant]),
    );
    let result = state
        .ingest_watch_events(&mut adapter, &session, request.max_events.unwrap_or(100))
        .await;
    adapter.shutdown().await;
    match result {
        Ok(events) => Json(json!({
            "ingested": events.len(),
            "session_ref": session,
        }))
        .into_response(),
        Err(error) => (StatusCode::BAD_GATEWAY, Json(error)).into_response(),
    }
}

async fn events(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Query(query): Query<CursorQuery>,
) -> Response {
    if !authorized(&state, &headers) {
        return unauthorized();
    }
    if let Some(stream) = &query.stream_id {
        if stream != state.events.lock().expect("events").stream_id() {
            return bad_request("неизвестный stream_id");
        }
    }
    let log = state.events.lock().expect("events");
    // При фильтре по окружению курсор относится к подмножеству событий, поэтому
    // вытеснение в общем журнале не должно давать 409: отдаём доступное окно и
    // явный маркер gap, чтобы подписчик решил сам. Без фильтра gap — ошибка.
    let replay = match log.replay_after(query.cursor) {
        Ok(events) => (events, false),
        // Отдаём уцелевшее окно, а не пустой список: scoped-клиент терял
        // доступные события, хотя они ещё в журнале.
        Err(_) if query.environment_id.is_some() => (log.retained(), true),
        Err(error) => {
            // Дыра в истории: подписчик обязан пересинхронизироваться.
            return (StatusCode::CONFLICT, Json(error)).into_response();
        }
    };
    let (replay, gap) = replay;
    // High-water курсор считаем по окну ДО фильтра: иначе при уцелевших чужих
    // событиях клиент навсегда застревал на старом курсоре и вечном gap.
    // High-water — durable watermark журнала (он же последний выданный
    // sequence), а не только последний уцелевший event: после restart/вытеснения
    // клиент получает явный gap и двигается на актуальный watermark.
    let window_cursor = log.latest_sequence();
    // Область: запрошенное окружение не должно получать события других сред.
    let mut replay: Vec<_> = match query.environment_id.as_deref() {
        Some(requested) => replay
            .into_iter()
            .filter(|event| event.environment_id.as_str() == requested)
            .collect(),
        None => replay,
    };
    if let Some(installation) = query.installation_id.as_deref() {
        replay.retain(|event| event.installation_id.as_deref() == Some(installation));
    }
    if let Some(session) = query.session_id.as_deref() {
        replay.retain(|event| {
            event
                .session_ref
                .as_ref()
                .map(|reference| reference.native_session_id == session)
                .unwrap_or(false)
        });
    }
    if let Some(task) = query.task_id.as_deref() {
        replay.retain(|event| event.task_id.as_deref() == Some(task));
        if !replay.iter().all(|event| r7_event_allowed(&state, event)) {
            return (
                StatusCode::FORBIDDEN,
                Json(PortError::permission_required(
                    "нет scoped grant task.read для task events",
                )),
            )
                .into_response();
        }
    } else {
        // Legacy-события остаются owner-level; R7 Task events защищены scope.
        replay.retain(|event| r7_event_allowed(&state, event));
    }
    let cursor = window_cursor;
    let last_delivered = query.cursor;
    let generation = state.r7_config.lock().expect("r7 config").generation;
    drop(log);

    let queued: VecDeque<EventEnvelope> = replay.into_iter().collect();
    let stream_state = state.clone();
    let frames = futures_util::stream::unfold(
        (queued, false, last_delivered),
        move |(mut queued, finished, mut last_delivered)| {
            let state = stream_state.clone();
            async move {
                if finished {
                    return None;
                }
                if let Some(event) = queued.pop_front() {
                    let protected = r7_event_requires_auth(&state, &event);
                    if protected
                        && (state.r7_config.lock().expect("r7 config").generation != generation
                            || !r7_event_allowed(&state, &event))
                    {
                        let denial = SseEvent::default().event("gap").data(
                            json!({
                                "cursor": last_delivered,
                                "gap": true,
                                "denied": true,
                                "reason": "authorization/policy changed before frame delivery"
                            })
                            .to_string(),
                        );
                        return Some((
                            Ok::<_, std::convert::Infallible>(denial),
                            (queued, true, last_delivered),
                        ));
                    }
                    last_delivered = event.sequence;
                    let frame = event_frame(event);
                    return Some((
                        Ok::<_, std::convert::Infallible>(frame),
                        (queued, false, last_delivered),
                    ));
                }
                let cursor_frame = SseEvent::default().event("cursor").data(
                    json!({ "cursor": cursor, "gap": gap, "cursor_after_denied": false })
                        .to_string(),
                );
                Some((
                    Ok::<_, std::convert::Infallible>(cursor_frame),
                    (queued, true, last_delivered),
                ))
            }
        },
    );
    Sse::new(frames)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response()
}

fn r7_event_requires_auth(state: &CoreState, event: &EventEnvelope) -> bool {
    match &event.payload {
        EventPayload::Approval { .. } | EventPayload::Question { .. } => true,
        EventPayload::Task { .. } => event
            .task_id
            .as_deref()
            .map(|task| {
                state
                    .registry
                    .lock()
                    .expect("registry")
                    .is_r7_task(task)
                    .unwrap_or(true)
            })
            .unwrap_or(false),
        _ => false,
    }
}

fn r7_event_allowed(state: &CoreState, event: &EventEnvelope) -> bool {
    use harnessport_protocol::events::EventPayload;
    match &event.payload {
        EventPayload::Approval { .. } | EventPayload::Question { .. } => {
            let Some(session) = event.session_ref.as_ref() else {
                return false;
            };
            let scope = GrantScope {
                environment_id: session.installation.environment_id.clone(),
                installation_id: Some(session.installation.installation_id.clone()),
                engine_id: Some(session.installation.engine_id.clone()),
                session_ref: Some(session.clone()),
                task_id: event.task_id.clone(),
            };
            return state.r7_grant_allows("tool.observe", &scope);
        }
        EventPayload::Task { .. } => {}
        _ => return true,
    }
    let protected = event
        .task_id
        .as_deref()
        .map(|task| {
            state
                .registry
                .lock()
                .expect("registry")
                .is_r7_task(task)
                .unwrap_or(true)
        })
        .unwrap_or(false);
    if !protected {
        // Legacy owner-level metadata compatibility; R7 records protect below.
        return true;
    }
    let Some(session) = event.session_ref.as_ref() else {
        return false;
    };
    let scope = GrantScope {
        environment_id: session.installation.environment_id.clone(),
        installation_id: Some(session.installation.installation_id.clone()),
        engine_id: Some(session.installation.engine_id.clone()),
        session_ref: Some(session.clone()),
        task_id: event.task_id.clone(),
    };
    state.r7_grant_allows("task.read", &scope)
}
fn event_frame(event: EventEnvelope) -> SseEvent {
    SseEvent::default()
        .id(event.event_id.clone())
        .event("core")
        .data(serde_json::to_string(&event).unwrap_or_default())
}

#[cfg(test)]
mod connector_slot_tests {
    use super::ConnectorSessions;
    use harnessport_protocol::identity::EnvironmentId;

    #[test]
    fn foreign_disconnect_does_not_steal_pending_reservation() {
        let sessions = ConnectorSessions::default();
        let id = EnvironmentId::new("env-race").expect("id");
        sessions.reserve(&id).expect("A reserve");
        assert!(sessions.take(&id).is_none(), "disconnect не снимает резерв");
        assert!(sessions.reserve(&id).is_err(), "B не может занять слот A");
        sessions.release(&id);
        sessions.reserve(&id).expect("после release слот свободен");
        sessions.release(&id);
    }
}

#[cfg(all(test, unix))]
mod connector_crash_tests {
    use super::ConnectorSessions;
    use harnessport_environments::wsl::ConnectorSession;
    use harnessport_protocol::identity::EnvironmentId;

    fn spawn_session(id: &EnvironmentId) -> ConnectorSession {
        let child = tokio::process::Command::new("/bin/sleep")
            .arg("5")
            .kill_on_drop(true)
            .spawn()
            .expect("sleep");
        ConnectorSession::new(child, id.clone())
    }

    #[tokio::test]
    async fn stale_request_does_not_remove_replacement_session() {
        let sessions = ConnectorSessions::default();
        let id = EnvironmentId::new("env-race-crash").expect("id");
        sessions.reserve(&id).expect("reserve A");
        sessions.activate(spawn_session(&id)).expect("activate A");
        let stale = sessions.session(&id).expect("A");
        sessions.take(&id).expect("disconnect A");

        sessions.reserve(&id).expect("reserve B");
        sessions.activate(spawn_session(&id)).expect("activate B");
        assert!(
            !sessions.remove_if_same(&id, &stale),
            "stale request не должен удалять B"
        );
        assert_eq!(sessions.len(), 1);

        let current = sessions.session(&id).expect("B");
        assert!(sessions.remove_if_same(&id, &current));
        assert!(sessions.is_empty());
    }
}
