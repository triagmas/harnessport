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
use harnessport_protocol::ipc::{PluginKind, PluginManifest, RequestScope, SDK_API_VERSION};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;
use tokio::sync::Mutex as AsyncMutex;
use tokio::time::{Duration, Instant};

pub use harnessport_adapter_host::PluginProcess;
use harnessport_adapter_host::{AdapterTransport, resolve_manifest_base};

/// Строгий формат файла манифеста: неизвестные поля отклоняются на границе
/// чтения, до `CoreState`/spawn. Сам протокольный `PluginManifest` остаётся
/// совместимым по wire-схеме, а строгость файла обеспечивается здесь.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StrictManifestFile {
    id: String,
    kind: PluginKind,
    version: String,
    sdk_api: String,
    #[serde(default)]
    engine: Option<String>,
    #[serde(default)]
    entry: Vec<String>,
    #[serde(default)]
    permissions: Vec<String>,
}

/// Читает манифест с диска строго: обычный файл, известные поля, валидный JSON.
/// `NotFound` и прочие ошибки чтения остаются `ENGINE_ERROR` — R7 discovery
/// использует этот код для честного `unavailable` без запуска процесса.
pub(crate) fn read_strict_manifest_file(path: &Path) -> Result<PluginManifest, PortError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => {}
        Ok(_) => {
            return Err(PortError::permission_required(format!(
                "binding.manifest не обычный файл: {}",
                path.display()
            )));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(PortError::new(
                ErrorCode::EngineError,
                format!("манифест {}: {error}", path.display()),
            ));
        }
        Err(error) => {
            return Err(PortError::permission_required(format!(
                "binding.manifest недоступен: {} ({error})",
                path.display()
            )));
        }
    }
    let text = std::fs::read_to_string(path)
        .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?;
    let strict: StrictManifestFile = serde_json::from_str(&text).map_err(|error| {
        PortError::invalid_input(format!("манифест JSON ({}): {error}", path.display()))
    })?;
    Ok(PluginManifest {
        id: strict.id,
        kind: strict.kind,
        version: strict.version,
        sdk_api: strict.sdk_api,
        engine: strict.engine,
        entry: strict.entry,
        permissions: strict.permissions,
    })
}

/// Проверяет манифест как EngineAdapter: SDK/поля/permissions и kind.
pub(crate) fn validate_manifest_common(manifest: &PluginManifest) -> Result<(), PortError> {
    manifest.validate()?;
    // ProcessAdapter обслуживает только EngineAdapter: RuntimeProvider с
    // engine=None иначе обходил бы fence по движку.
    if !matches!(manifest.kind, PluginKind::EngineAdapter) {
        return Err(PortError::new(
            ErrorCode::Unsupported,
            "ProcessAdapter принимает только EngineAdapter",
        ));
    }
    Ok(())
}

/// Проверяет точное совпадение `manifest.engine` с engine_id binding.
pub(crate) fn validate_manifest_engine(
    manifest: &PluginManifest,
    expected_engine: &str,
) -> Result<(), PortError> {
    if manifest.engine.as_deref() != Some(expected_engine) {
        return Err(PortError::permission_required(format!(
            "manifest.engine {} не совпадает с engine_id binding {expected_engine}",
            manifest.engine.as_deref().unwrap_or("<none>")
        )));
    }
    Ok(())
}

/// Проверяет манифест как EngineAdapter для конкретного ожидаемого движка.
pub(crate) fn validate_manifest_for_engine(
    manifest: &PluginManifest,
    expected_engine: &str,
) -> Result<(), PortError> {
    validate_manifest_common(manifest)?;
    validate_manifest_engine(manifest, expected_engine)
}

/// Sentinel-сообщение dispatch gate: R7 различает доказанный pre-dispatch
/// отказ gate (задача ещё не начинала отправку) от ошибок после IPC.
pub(crate) const DISPATCH_GATE_DENIED_MESSAGE: &str = "policy revoked before dispatch";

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
pub struct ProcessAdapter {
    // Владелец процесса общий: фоновая отправка держит Arc, но адаптер
    // сохраняет доступ и после отмены вызывающего.
    process: Option<Arc<tokio::sync::Mutex<Box<dyn AdapterTransport>>>>,
    manifest: PluginManifest,
    capabilities: CapabilitySet,
    grants: GrantStore,
    // Общий журнал идемпотентности: переживает перезапуск адаптера, иначе
    // повтор после неопределённой IPC-ошибки уйдёт в нативную сессию снова.
    ledger: Arc<AsyncMutex<RequestLedger>>,
    /// Постоянный журнал (SQLite): переживает перезапуск всего Core.
    durable: Option<Arc<std::sync::Mutex<crate::registry::Registry>>>,
    attachments: HashMap<String, AttachmentBinding>,
    /// Installation identity operator-binding, передаётся в scoped detect/list.
    installation_id: Option<String>,
    /// Core-owned fence, вызываемый внутри owned send-задачи до
    /// mark_dispatched/IPC. Отказ освобождает pending и запрещает отправку.
    dispatch_gate: Option<Arc<dyn Fn() -> Result<(), PortError> + Send + Sync>>,
}

/// Core-owned R6 observe attachment: точная сессия, режим и дедлайн grant-а.
/// Adapter attachment id нельзя использовать из чужого scope или после истечения.
#[derive(Debug, Clone)]
struct AttachmentBinding {
    session: SessionRef,
    mode: String,
    expires_at: Instant,
}

impl std::fmt::Debug for ProcessAdapter {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProcessAdapter")
            .field("manifest_id", &self.manifest.id)
            .field("running", &self.process.is_some())
            .finish()
    }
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
        Self::start_resolved(manifest, None, ledger, Some(durable), BTreeMap::new(), None).await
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
        Self::start_resolved(manifest, None, ledger, None, BTreeMap::new(), None).await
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
        Self::from_manifest_path_with_env(path, ledger, durable, BTreeMap::new()).await
    }

    /// Запуск из манифеста с обязательной сверкой с binding engine.
    pub async fn from_manifest_path_for_engine(
        path: &Path,
        ledger: Arc<AsyncMutex<RequestLedger>>,
        durable: Arc<std::sync::Mutex<crate::registry::Registry>>,
        expected_engine: &str,
    ) -> Result<Self, PortError> {
        Self::from_manifest_path_with_env_for_engine(
            path,
            ledger,
            durable,
            BTreeMap::new(),
            expected_engine,
        )
        .await
    }

    /// Запуск из манифеста с операторским allowlisted env.
    pub async fn from_manifest_path_with_env(
        path: &Path,
        ledger: Arc<AsyncMutex<RequestLedger>>,
        durable: Arc<std::sync::Mutex<crate::registry::Registry>>,
        env: BTreeMap<String, String>,
    ) -> Result<Self, PortError> {
        let manifest = read_strict_manifest_file(path)?;
        // Абсолютный каталог манифеста: относительный путь манифеста иначе
        // разрешался бы дважды — от cwd и от своей родительской папки.
        let base = Some(resolve_manifest_base(path));
        Self::start_resolved(manifest, base, ledger, Some(durable), env, None).await
    }

    /// Запуск из манифеста с обязательной сверкой `manifest.engine` с
    /// engine_id binding до spawn. Один и тот же разобранный манифест
    /// перепроверяется непосредственно перед `PluginProcess::spawn_in_with_env`.
    pub async fn from_manifest_path_with_env_for_engine(
        path: &Path,
        ledger: Arc<AsyncMutex<RequestLedger>>,
        durable: Arc<std::sync::Mutex<crate::registry::Registry>>,
        env: BTreeMap<String, String>,
        expected_engine: &str,
    ) -> Result<Self, PortError> {
        let manifest = read_strict_manifest_file(path)?;
        validate_manifest_for_engine(&manifest, expected_engine)?;
        let base = Some(resolve_manifest_base(path));
        Self::start_resolved(
            manifest,
            base,
            ledger,
            Some(durable),
            env,
            Some(expected_engine.to_string()),
        )
        .await
    }

    /// Память-только вариант `from_manifest_path` (тесты/read-only).
    #[cfg(any(test, feature = "testing"))]
    pub async fn from_manifest_path_memory_only(
        path: &Path,
        ledger: Arc<AsyncMutex<RequestLedger>>,
    ) -> Result<Self, PortError> {
        let manifest = read_strict_manifest_file(path)?;
        Self::start_resolved(
            manifest,
            Some(resolve_manifest_base(path)),
            ledger,
            None,
            BTreeMap::new(),
            None,
        )
        .await
    }

    async fn start_resolved(
        manifest: PluginManifest,
        base: Option<std::path::PathBuf>,
        ledger: Arc<AsyncMutex<RequestLedger>>,
        durable: Option<Arc<std::sync::Mutex<crate::registry::Registry>>>,
        env: BTreeMap<String, String>,
        expected_engine: Option<String>,
    ) -> Result<Self, PortError> {
        validate_manifest_common(&manifest)?;
        if let Some(expected) = expected_engine.as_deref() {
            validate_manifest_engine(&manifest, expected)?;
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
        // Финальная перепроверка того же разобранного манифеста прямо перед
        // spawn: между чтением файла для config и запуском процесса больше
        // нет отдельного чтения, а kind/engine/SDK проверяются здесь.
        validate_manifest_common(&manifest)?;
        if let Some(expected) = expected_engine.as_deref() {
            validate_manifest_engine(&manifest, expected)?;
        }
        let mut process = PluginProcess::spawn_in_with_env(&entry, base.as_deref(), &env).await?;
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
            process: Some(Arc::new(tokio::sync::Mutex::new(
                Box::new(process) as Box<dyn AdapterTransport>
            ))),
            manifest,
            capabilities: CapabilitySet::new(),
            grants: GrantStore::new(),
            ledger,
            durable,
            attachments: HashMap::new(),
            installation_id: None,
            dispatch_gate: None,
        })
    }

    /// Запускает адаптер поверх готового транспорта (например remote relay).
    ///
    /// R7 policy/ledger/attachment semantics remain identical to local adapters;
    /// `initialize` is the only handshake done here.
    pub async fn from_transport(
        manifest: PluginManifest,
        mut transport: Box<dyn AdapterTransport>,
        ledger: Arc<AsyncMutex<RequestLedger>>,
        durable: Option<Arc<std::sync::Mutex<crate::registry::Registry>>>,
    ) -> Result<Self, PortError> {
        manifest.validate()?;
        if !matches!(manifest.kind, PluginKind::EngineAdapter) {
            return Err(PortError::new(
                ErrorCode::Unsupported,
                "ProcessAdapter принимает только EngineAdapter",
            ));
        }
        let init = transport
            .call_scoped(
                "initialize",
                serde_json::json!({
                    "sdkApi": SDK_API_VERSION,
                    "client": "harnessport-core-remote",
                }),
                None,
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
            process: Some(Arc::new(tokio::sync::Mutex::new(transport))),
            manifest,
            capabilities: CapabilitySet::new(),
            grants: GrantStore::new(),
            ledger,
            durable,
            attachments: HashMap::new(),
            installation_id: None,
            dispatch_gate: None,
        })
    }

    /// Задаёт installation identity, которая уходит в scoped detect/list.
    pub fn with_installation_id(mut self, installation_id: impl Into<String>) -> Self {
        self.installation_id = Some(installation_id.into());
        self
    }

    /// Устанавливает Core-owned dispatch gate. Gate вызывается внутри
    /// собственной send-задачи до mark_dispatched/IPC; отказ = pre-dispatch,
    /// pending durable бронь освобождается владельцем.
    pub fn with_dispatch_gate<F>(mut self, gate: F) -> Self
    where
        F: Fn() -> Result<(), PortError> + Send + Sync + 'static,
    {
        self.dispatch_gate = Some(Arc::new(gate));
        self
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
            installation_id: self.installation_id.clone(),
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
        // Точная identity установки, если ProcessAdapter запущен Core для
        // operator-binding: у двух установок одного окружения одна не может
        // использовать grant другой. Standalone/legacy без installation_id
        // сохраняет env-scoped проверку.
        let (installation_id, engine_id) = match &self.installation_id {
            Some(installation) => {
                let Some(engine) = self.manifest.engine.clone() else {
                    return Err(PortError::permission_required(
                        "binding installation без engine не может запросить session.read",
                    ));
                };
                (Some(installation.clone()), Some(engine))
            }
            None => (None, None),
        };
        let scope = GrantScope {
            environment_id: environment_id.clone(),
            installation_id,
            engine_id,
            session_ref: None,
            task_id: None,
        };
        if !self
            .grants
            .allows("session.read", &scope, std::time::SystemTime::now())
        {
            return Err(PortError::permission_required(
                "нет grant session.read для этой установки/окружения",
            ));
        }
        self.call_raw(
            "listSessions",
            serde_json::json!({ "environmentId": environment_id.to_string() }),
            Some(RequestScope {
                environment_id: environment_id.clone(),
                installation_id: self.installation_id.clone(),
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
        // История — отдельная capability адаптера: list/history не смешиваются.
        self.capabilities.require("history.read")?;
        let scope = GrantScope {
            environment_id: session.installation.environment_id.clone(),
            installation_id: Some(session.installation.installation_id.clone()),
            engine_id: Some(session.installation.engine_id.clone()),
            session_ref: Some(session.clone()),
            task_id: None,
        };
        if !self
            .grants
            .allows("history.read", &scope, std::time::SystemTime::now())
        {
            return Err(PortError::permission_required(
                "нет grant history.read для этой сессии",
            ));
        }
        let request_scope = RequestScope::for_session(&session);
        let value = self
            .call_raw(
                "getHistory",
                serde_json::json!({ "sessionRef": &session }),
                Some(request_scope),
            )
            .await?;
        harnessport_protocol::history::validate_history_document(&value, &session)?;
        Ok(value)
    }

    async fn send_message(
        &mut self,
        session: SessionRef,
        text: String,
        request_id: String,
    ) -> Result<Value, PortError> {
        self.send_message_with_transport(session, text, request_id, None)
            .await
    }

    async fn shutdown(&mut self) {
        self.shutdown().await;
    }
}

impl ProcessAdapter {
    /// Send с доверенной transport-привязкой discovery (`Some("web")`) или
    /// без неё (`None` совместим с адаптерами, не публикующими metadata).
    pub async fn send_message_with_transport(
        &mut self,
        session: SessionRef,
        text: String,
        request_id: String,
        transport: Option<String>,
    ) -> Result<Value, PortError> {
        self.send_message_impl(session, text, request_id, transport)
            .await
    }

    async fn send_message_impl(
        &mut self,
        session: SessionRef,
        text: String,
        request_id: String,
        transport: Option<String>,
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
        let mut params = serde_json::json!({
            "sessionRef": session,
            "text": text,
            "requestId": request_id.clone(),
        });
        if let (Some(transport), Some(object)) = (transport.as_ref(), params.as_object_mut()) {
            // Явная доверенная привязка из discovery; без metadata параметр не
            // добавляется и адаптер сохраняет свою существующую семантику.
            object.insert("transport".to_string(), Value::String(transport.clone()));
        }
        let request_scope = RequestScope::for_session(&session).with_request_id(request_id.clone());
        let key = request_key;
        let ids = (
            session.installation.environment_id.as_str().to_string(),
            session.installation.installation_id.clone(),
            session.installation.engine_id.clone(),
            request_id.clone(),
        );
        let token = attempt_token;
        let dispatch_gate = self.dispatch_gate.clone();
        let gate_params = (
            session.installation.environment_id.as_str().to_string(),
            session.installation.installation_id.clone(),
            session.installation.engine_id.clone(),
            request_id.clone(),
        );
        let (sender, receiver) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            if let Some(gate) = &dispatch_gate {
                if let Err(error) = gate() {
                    // Отказ fence ДО mark_dispatched/IPC: pending бронь снимается
                    // владельцем, вызывающий получает pre-dispatch ошибку, а
                    // adapter не отправляет сообщение. Вызывающий уже разоружил
                    // rollback (handoff), поэтому освобождение здесь единственное.
                    let (environment, installation, engine, request) = gate_params;
                    if let Some(durable) = &durable {
                        let registry = Arc::clone(durable);
                        let release_token = token.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            let registry = registry.lock().expect("registry");
                            let _ = registry.release_pending_claim(
                                &environment,
                                &installation,
                                &engine,
                                &request,
                                &release_token,
                            );
                        })
                        .await;
                    }
                    let _ = sender.send(Err(error));
                    return;
                }
            }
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
            // Финальный admission fence: все блокирующие ожидания (durable
            // mark, RAM-ledger и process lock) уже пройдены, а IPC ещё не
            // начат. Отзыв grant во время этих ожиданий обязан отклонить
            // отправку до фактической передачи байтов адаптеру.
            if let Some(gate) = &dispatch_gate {
                if let Err(error) = gate() {
                    {
                        let mut ledger = ledger.lock().await;
                        ledger.release(&key);
                    }
                    if let Some(durable) = &durable {
                        let registry = Arc::clone(durable);
                        let release_token = token.clone();
                        let (release_env, release_install, release_engine, release_request) = (
                            environment.clone(),
                            installation.clone(),
                            engine.clone(),
                            request.clone(),
                        );
                        let _ = tokio::task::spawn_blocking(move || {
                            let registry = registry.lock().expect("registry");
                            let _ = registry.release_pending_claim(
                                &release_env,
                                &release_install,
                                &release_engine,
                                &release_request,
                                &release_token,
                            );
                        })
                        .await;
                    }
                    let _ = sender.send(Err(error));
                    return;
                }
            }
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
            process.stop().await;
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
