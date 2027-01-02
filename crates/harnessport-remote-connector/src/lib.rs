//! R8b transient stdio remote connector.
//!
//! The connector is launched by Core through pinned OpenSSH. It has no
//! listener, no shell/exec passthrough and no engine-specific logic. It serves
//! only allowlisted adapters/runtimes from its operator-provided config.

pub mod config;
pub mod journal;

use config::{AdapterConfig, ConnectorConfig, RuntimeConfig};
use harnessport_adapter_host::{PluginProcess, resolve_manifest_base};
use harnessport_environments::command::SystemCommandRunner;
use harnessport_protocol::errors::{ErrorCode, PortError};
use harnessport_protocol::identity::{EnvironmentId, SessionRef};
use harnessport_protocol::ipc::{
    MAX_FRAME_BYTES, PluginKind, PluginManifest, Request, RequestScope, Response, WireError,
};
use harnessport_protocol::remote::{R8B_PROTOCOL_VERSION, RemoteHandshake};
use harnessport_runtimes::{
    CliRuntimeProvider, ContainerCandidate, RuntimeInventory, RuntimeKind, RuntimeProvider,
};
use journal::{Claim, Journal, OpenState, PollResult};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const ADAPTER_RPC_METHODS: [&str; 9] = [
    "detect",
    "getCapabilities",
    "listSessions",
    "getHistory",
    "attachSession",
    "pollAttachment",
    "detachAttachment",
    "watchSession",
    "sendCount",
];

const CAPABILITIES: [&str; 11] = [
    "environment.info",
    "runtime.inventory",
    "container.inspect",
    "adapter.open",
    "adapter.rpc",
    "adapter.dispatch",
    "adapter.dispatch_status",
    "adapter.close",
    "events.subscribe",
    "events.poll",
    "events.unsubscribe",
];

struct OpenAdapter {
    process: PluginProcess,
    /// Number of open handles (`adapter.open` callers) sharing the child.
    refs: u32,
}

pub struct Connector {
    config: ConnectorConfig,
    journal: Journal,
    epoch: Option<u64>,
    initialized: bool,
    adapters: HashMap<String, OpenAdapter>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct InitializeParams {
    protocol_version: String,
    #[serde(default)]
    expected_journal_epoch: Option<u64>,
    #[serde(default)]
    nonce: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AdapterOnly {
    adapter_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AdapterRpcParams {
    adapter_id: String,
    method: String,
    #[serde(default)]
    params: Value,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DispatchParams {
    adapter_id: String,
    dispatch_id: String,
    fingerprint: String,
    params: Value,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DispatchStatusParams {
    adapter_id: String,
    dispatch_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct InspectParams {
    runtime: String,
    container_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StreamParams {
    stream: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PollParams {
    stream: String,
    cursor: u64,
    epoch: u64,
    #[serde(default)]
    limit: Option<usize>,
}

impl Connector {
    pub fn load(config: ConnectorConfig) -> Result<Self, PortError> {
        config.validate()?;
        let journal = Journal::new(
            config.state_dir.clone(),
            config.limits.event_journal_capacity,
            config.limits.max_dispatch_entries,
        )?;
        match journal.inspect()? {
            OpenState::Ready(epoch) => {
                // If meta/data are ready, keep it; corrupt/missing half is
                // detected again under lock at handshake so it fails closed.
                let _ = epoch;
            }
            OpenState::Fresh | OpenState::Corrupt => {}
        }
        Ok(Self {
            config,
            journal,
            epoch: None,
            initialized: false,
            adapters: HashMap::new(),
        })
    }

    fn environment_id(&self) -> Result<EnvironmentId, PortError> {
        EnvironmentId::new(&self.config.environment_id)
            .map_err(|error| PortError::invalid_input(error.to_string()))
    }

    fn require_initialized(&mut self) -> Result<u64, PortError> {
        if !self.initialized {
            return Err(PortError::invalid_input(
                "initialize обязателен до вызова методов",
            ));
        }
        self.epoch.ok_or_else(|| {
            PortError::new(ErrorCode::JournalUnavailable, "journal epoch не установлен")
        })
    }

    fn adapter_config(&self, adapter_id: &str) -> Result<&AdapterConfig, PortError> {
        self.config
            .adapter(adapter_id)
            .ok_or_else(|| PortError::new(ErrorCode::NotFound, "adapter не разрешён allowlist"))
    }

    async fn ensure_adapter(&mut self, adapter_id: &str) -> Result<(), PortError> {
        if self.adapters.contains_key(adapter_id) {
            return Ok(());
        }
        let adapter = self.adapter_config(adapter_id)?.clone();
        let text = std::fs::read_to_string(&adapter.manifest).map_err(|error| {
            PortError::new(ErrorCode::EngineError, format!("adapter manifest: {error}"))
        })?;
        let manifest: PluginManifest = serde_json::from_str(&text).map_err(|error| {
            PortError::new(ErrorCode::EngineError, format!("adapter manifest: {error}"))
        })?;
        manifest.validate()?;
        if !matches!(manifest.kind, PluginKind::EngineAdapter) {
            return Err(PortError::unsupported(
                "allowlist принимает только EngineAdapter",
            ));
        }
        if manifest.engine.as_deref() != Some(adapter.engine_id.as_str()) {
            return Err(PortError::new(
                ErrorCode::IdentityMismatch,
                "adapter engine_id не совпадает с manifest",
            ));
        }
        let base = resolve_manifest_base(&adapter.manifest);
        let mut entry = manifest.entry.clone();
        if (entry[0].contains('/') || entry[0].contains('\\'))
            && std::path::Path::new(&entry[0]).is_relative()
        {
            entry[0] = base.join(&entry[0]).display().to_string();
        }
        let timeout = Duration::from_millis(self.config.limits.call_timeout_ms);
        let mut process = PluginProcess::spawn_in(&entry, Some(&base))
            .await?
            .with_timeout(timeout);
        let init = process
            .call(
                "initialize",
                json!({"sdkApi": harnessport_protocol::ipc::SDK_API_VERSION, "client": "harnessport-remote-connector"}),
            )
            .await?;
        let version = init
            .get("sdkApi")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if version != harnessport_protocol::ipc::SDK_API_VERSION {
            return Err(PortError::new(
                ErrorCode::IncompatibleVersion,
                format!("adapter sdkApi={version}"),
            ));
        }
        self.adapters
            .insert(adapter.id, OpenAdapter { process, refs: 0 });
        Ok(())
    }

    pub async fn handle(
        &mut self,
        method: &str,
        params: Value,
        scope: Option<RequestScope>,
    ) -> Result<Value, PortError> {
        match method {
            "initialize" => self.initialize(params),
            "environment.info" => {
                self.require_initialized()?;
                Ok(json!({
                    "environment_id": self.config.environment_id,
                    "connector_id": self.config.connector_id,
                    "host_os": self.config.host_os,
                    "protocol_version": R8B_PROTOCOL_VERSION,
                    "capabilities": CAPABILITIES,
                }))
            }
            "runtime.inventory" => {
                let epoch = self.require_initialized()?;
                self.runtime_inventory(epoch).await
            }
            "container.inspect" => {
                let epoch = self.require_initialized()?;
                let params: InspectParams = parse_params(params)?;
                self.container_inspect(epoch, params).await
            }
            "adapter.open" => {
                self.require_initialized()?;
                let params: AdapterOnly = parse_params(params)?;
                let engine_id = self.adapter_config(&params.adapter_id)?.engine_id.clone();
                self.ensure_adapter(&params.adapter_id).await?;
                if let Some(adapter) = self.adapters.get_mut(&params.adapter_id) {
                    adapter.refs = adapter.refs.saturating_add(1);
                }
                Ok(json!({"adapter_id": params.adapter_id, "engine_id": engine_id, "opened": true}))
            }
            "adapter.rpc" => {
                let epoch = self.require_initialized()?;
                let params: AdapterRpcParams = parse_params(params)?;
                self.adapter_rpc(epoch, params, scope).await
            }
            "adapter.dispatch" => {
                let epoch = self.require_initialized()?;
                let params: DispatchParams = parse_params(params)?;
                self.adapter_dispatch(epoch, params, scope).await
            }
            "adapter.dispatch_status" => {
                let epoch = self.require_initialized()?;
                let params: DispatchStatusParams = parse_params(params)?;
                self.adapter_config(&params.adapter_id)?;
                validate_digest("dispatch_id", &params.dispatch_id)?;
                let entry = self.journal.dispatch_status(epoch, &params.dispatch_id)?;
                Ok(json!({"found": entry.is_some(), "entry": entry}))
            }
            "adapter.close" => {
                self.require_initialized()?;
                let params: AdapterOnly = parse_params(params)?;
                let remove = match self.adapters.get_mut(&params.adapter_id) {
                    Some(adapter) => {
                        adapter.refs = adapter.refs.saturating_sub(1);
                        adapter.refs == 0
                    }
                    None => false,
                };
                if remove {
                    if let Some(adapter) = self.adapters.remove(&params.adapter_id) {
                        adapter.process.shutdown().await;
                    }
                }
                Ok(json!({"adapter_id": params.adapter_id, "closed": true}))
            }
            "events.subscribe" => {
                let epoch = self.require_initialized()?;
                let params: StreamParams = parse_params(params)?;
                validate_stream(&params.stream)?;
                let (cursor, journal_epoch) = self.journal.subscribe(epoch, &params.stream)?;
                Ok(
                    json!({"stream": params.stream, "cursor": cursor, "journal_epoch": journal_epoch}),
                )
            }
            "events.poll" => {
                let epoch = self.require_initialized()?;
                let params: PollParams = parse_params(params)?;
                validate_stream(&params.stream)?;
                if params.epoch != epoch {
                    return Err(PortError::new(
                        ErrorCode::CursorGap,
                        "journal epoch изменился: нужен resync",
                    ));
                }
                let limit = params.limit.unwrap_or(32).clamp(1, 64);
                match self
                    .journal
                    .poll(epoch, &params.stream, params.cursor, limit)?
                {
                    PollResult::Events {
                        mut events,
                        next_cursor,
                        journal_epoch,
                    } => {
                        for event in &mut events {
                            event.host_id = self.config.environment_id.clone();
                        }
                        Ok(json!({
                            "events": events,
                            "next_cursor": next_cursor,
                            "journal_epoch": journal_epoch,
                        }))
                    }
                    PollResult::Gap {
                        journal_epoch,
                        reason,
                    } => Err(PortError::new(
                        ErrorCode::CursorGap,
                        format!("remote event gap: {reason} (epoch {journal_epoch})"),
                    )),
                }
            }
            "events.unsubscribe" => {
                self.require_initialized()?;
                let params: StreamParams = parse_params(params)?;
                validate_stream(&params.stream)?;
                Ok(json!({"stream": params.stream, "unsubscribed": true}))
            }
            other => Err(PortError::unsupported(format!(
                "метод {other} не входит в allowlist r8b/1"
            ))),
        }
    }

    fn initialize(&mut self, params: Value) -> Result<Value, PortError> {
        let params: InitializeParams = parse_params(params)?;
        if params.protocol_version != R8B_PROTOCOL_VERSION {
            return Err(PortError::new(
                ErrorCode::IncompatibleVersion,
                "protocol_version несовместим",
            ));
        }
        if self.initialized {
            return Err(PortError::new(
                ErrorCode::Conflict,
                "initialize уже выполнен",
            ));
        }
        let _ = params.nonce; // nonce is not secret and never logged/stored.
        let epoch = self
            .journal
            .initialize(params.expected_journal_epoch, &self.config.connector_id)?;
        self.epoch = Some(epoch);
        self.initialized = true;
        let environment_id = self.environment_id()?;
        let handshake = RemoteHandshake {
            protocol_version: R8B_PROTOCOL_VERSION.to_string(),
            environment_id,
            connector_id: self.config.connector_id.clone(),
            host_os: self.config.host_os,
            capabilities: CAPABILITIES
                .iter()
                .map(|value| (*value).to_string())
                .collect(),
            journal_epoch: epoch,
        };
        serde_json::to_value(handshake)
            .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))
    }

    async fn runtime_inventory(&mut self, epoch: u64) -> Result<Value, PortError> {
        let (inventory, availability) = self.discover_runtimes().await?;
        self.record_runtime_inventory(epoch, &inventory)?;
        Ok(json!({"inventory": inventory, "availability": availability}))
    }

    async fn discover_runtimes(
        &self,
    ) -> Result<(RuntimeInventory, BTreeMap<String, String>), PortError> {
        let environment = self.environment_id()?;
        let mut availability = BTreeMap::new();
        let mut inventory = RuntimeInventory::default();
        for (kind, config) in [
            (RuntimeKind::Docker, self.config.runtimes.docker.as_ref()),
            (RuntimeKind::Podman, self.config.runtimes.podman.as_ref()),
        ] {
            let label = kind_label(kind);
            let provider = build_provider(kind, &environment, config);
            match provider.discover().await {
                Ok(found) => {
                    validate_inventory(&found, &environment, kind)?;
                    availability.insert(label.to_string(), "available".to_string());
                    for runtime in found.runtimes {
                        if !inventory.runtimes.iter().any(|existing| {
                            existing.kind == runtime.kind && existing.endpoint == runtime.endpoint
                        }) {
                            inventory.runtimes.push(runtime);
                        }
                    }
                    for container in found.containers {
                        if !inventory.containers.iter().any(|existing| {
                            existing.id == container.id
                                && existing.runtime_kind == container.runtime_kind
                                && existing.endpoint == container.endpoint
                        }) {
                            inventory.containers.push(container);
                        }
                    }
                }
                Err(error) if error.code == ErrorCode::NotInstalled => {
                    availability.insert(label.to_string(), "not_installed".to_string());
                }
                Err(_) => {
                    availability.insert(label.to_string(), "error".to_string());
                }
            }
        }
        Ok((inventory, availability))
    }

    fn record_runtime_inventory(
        &self,
        epoch: u64,
        inventory: &RuntimeInventory,
    ) -> Result<(), PortError> {
        let summary: Vec<Value> = inventory
            .runtimes
            .iter()
            .map(|runtime| {
                json!({
                    "kind": kind_label(runtime.kind),
                    "daemon_id": daemon_id_from_endpoint(runtime.kind, &runtime.endpoint).unwrap_or_default()
                })
            })
            .collect();
        let digest = sha256_hex(&serde_json::to_vec(inventory).unwrap_or_default());
        let data = json!({
            "container_count": inventory.containers.len(),
            "runtimes": summary,
        });
        self.journal
            .update_runtime_digest(epoch, &self.config.environment_id, &digest, data)?;
        Ok(())
    }

    async fn container_inspect(
        &self,
        epoch: u64,
        params: InspectParams,
    ) -> Result<Value, PortError> {
        let kind = parse_runtime(&params.runtime)?;
        validate_container_id(&params.container_id)?;
        let (inventory, availability) = self.discover_runtimes().await?;
        self.record_runtime_inventory(epoch, &inventory)?;
        let label = kind_label(kind);
        if availability.get(label).map(String::as_str) != Some("available") {
            return Err(PortError::new(
                ErrorCode::NotInstalled,
                format!("remote runtime {label} недоступен"),
            ));
        }
        let runtime = inventory
            .runtimes
            .iter()
            .find(|runtime| runtime.kind == kind)
            .ok_or_else(|| PortError::new(ErrorCode::NotInstalled, "remote runtime не найден"))?;
        let daemon_id = daemon_id_from_endpoint(kind, &runtime.endpoint).ok_or_else(|| {
            PortError::new(ErrorCode::EngineError, "remote runtime identity невалидна")
        })?;
        let container: ContainerCandidate = inventory
            .containers
            .into_iter()
            .find(|container| {
                container.runtime_kind == kind
                    && container.id == params.container_id
                    && container.endpoint == runtime.endpoint
            })
            .ok_or_else(|| {
                PortError::new(
                    ErrorCode::NotFound,
                    "контейнер не найден по точному id в свежем remote inventory",
                )
            })?;
        Ok(json!({
            "item": container,
            "runtime": {
                "kind": kind,
                "endpoint": runtime.endpoint,
                "daemon_id": daemon_id,
            },
            "origin": "external",
            "control": "observe",
            "native": "NOT_VERIFIED",
        }))
    }

    async fn adapter_rpc(
        &mut self,
        epoch: u64,
        params: AdapterRpcParams,
        scope: Option<RequestScope>,
    ) -> Result<Value, PortError> {
        if !ADAPTER_RPC_METHODS.contains(&params.method.as_str()) {
            return Err(PortError::unsupported(
                "adapter method не входит в R8b allowlist",
            ));
        }
        let adapter = self.adapter_config(&params.adapter_id)?.clone();
        validate_scope(&scope, &self.config.environment_id, &adapter.engine_id)?;
        if params.params.to_string().len() > MAX_FRAME_BYTES / 2 {
            return Err(PortError::invalid_input("adapter params превышают лимит"));
        }
        self.ensure_adapter(&params.adapter_id).await?;
        let (result, remove) = {
            let handle = self
                .adapters
                .get_mut(&params.adapter_id)
                .ok_or_else(|| PortError::new(ErrorCode::Disconnected, "adapter не открыт"))?;
            let result = handle
                .process
                .call_scoped(&params.method, params.params, scope)
                .await;
            let remove = matches!(
                &result,
                Err(error) if matches!(error.code, ErrorCode::Disconnected | ErrorCode::EngineError)
            );
            (result, remove)
        };
        if remove {
            if let Some(adapter) = self.adapters.remove(&params.adapter_id) {
                adapter.process.shutdown().await;
            }
        }
        let result = result?;
        let _ = self.journal.append_event(
            epoch,
            &self.config.environment_id,
            &format!("adapter:{}", params.adapter_id),
            "adapter_event",
            json!({"adapter_id": params.adapter_id, "method": params.method, "status": "ok"}),
        );
        Ok(result)
    }

    async fn adapter_dispatch(
        &mut self,
        epoch: u64,
        params: DispatchParams,
        scope: Option<RequestScope>,
    ) -> Result<Value, PortError> {
        validate_digest("dispatch_id", &params.dispatch_id)?;
        validate_digest("fingerprint", &params.fingerprint)?;
        let adapter = self.adapter_config(&params.adapter_id)?.clone();
        let scope = scope.ok_or_else(|| {
            PortError::invalid_input("adapter.dispatch требует scoped RequestScope")
        })?;
        validate_scope(
            &Some(scope.clone()),
            &self.config.environment_id,
            &adapter.engine_id,
        )?;
        validate_dispatch_payload(
            &params.params,
            &scope,
            &self.config.environment_id,
            &adapter.engine_id,
        )?;
        match self
            .journal
            .claim(epoch, &params.dispatch_id, &params.fingerprint)?
        {
            Claim::Duplicate(entry) => match entry.state.as_str() {
                "completed" => entry.response.ok_or_else(|| {
                    PortError::new(ErrorCode::NotVerified, "dispatch completed без response")
                }),
                "failed" => Err(entry.error.unwrap_or_else(|| {
                    PortError::new(ErrorCode::EngineError, "remote dispatch failed")
                })),
                _ => Ok(json!({
                    "accepted": false,
                    "deduplicated": true,
                    "duplicate": true,
                    "status": "outcome_unknown",
                    "requestId": params.params.get("requestId").and_then(Value::as_str).unwrap_or_default(),
                })),
            },
            Claim::Claimed => {
                self.ensure_adapter(&params.adapter_id).await?;
                let call = {
                    let handle = self.adapters.get_mut(&params.adapter_id).ok_or_else(|| {
                        PortError::new(ErrorCode::Disconnected, "adapter не открыт")
                    })?;
                    handle
                        .process
                        .call_scoped("sendMessage", params.params, Some(scope))
                        .await
                };
                let result = match call {
                    Ok(value) => Ok(sanitize_dispatch_result(&value)),
                    Err(error) => Err(error),
                };
                // The terminal journal save is part of the response contract:
                // if it fails, the outcome is unknown and must never be
                // reported as success or blindly resent.
                let finish_result = self
                    .journal
                    .finish(epoch, &params.dispatch_id, result.clone());
                match (finish_result, result) {
                    (Err(finish_error), _) => {
                        if let Some(adapter) = self.adapters.remove(&params.adapter_id) {
                            adapter.process.shutdown().await;
                        }
                        Err(finish_error)
                    }
                    (Ok(()), Ok(safe)) => {
                        let _ = self.journal.append_event(
                            epoch,
                            &self.config.environment_id,
                            &format!("adapter:{}", params.adapter_id),
                            "adapter_event",
                            json!({"adapter_id": params.adapter_id, "method": "sendMessage", "status": "ok"}),
                        );
                        Ok(safe)
                    }
                    (Ok(()), Err(error)) => {
                        if let Some(adapter) = self.adapters.remove(&params.adapter_id) {
                            adapter.process.shutdown().await;
                        }
                        Err(error)
                    }
                }
            }
        }
    }
}

fn build_provider(
    kind: RuntimeKind,
    environment: &EnvironmentId,
    config: Option<&RuntimeConfig>,
) -> CliRuntimeProvider<SystemCommandRunner> {
    let mut provider = CliRuntimeProvider::new(SystemCommandRunner, kind, environment.clone());
    if let Some(config) = config {
        if let Some(executable) = &config.executable {
            provider = provider.with_executable(executable.clone());
        }
        if let Some(endpoint) = &config.docker_endpoint {
            provider = provider.with_docker_endpoint(Some(endpoint.clone()));
        }
        if let Some(socket) = &config.podman_socket {
            provider = provider.with_podman_socket(Some(socket.clone()));
        }
    }
    provider
}

fn parse_params<T: for<'de> Deserialize<'de>>(params: Value) -> Result<T, PortError> {
    serde_json::from_value(params)
        .map_err(|error| PortError::invalid_input(format!("params: {error}")))
}

fn kind_label(kind: RuntimeKind) -> &'static str {
    match kind {
        RuntimeKind::Docker => "docker",
        RuntimeKind::Podman => "podman",
    }
}

fn parse_runtime(raw: &str) -> Result<RuntimeKind, PortError> {
    match raw {
        "docker" => Ok(RuntimeKind::Docker),
        "podman" => Ok(RuntimeKind::Podman),
        _ => Err(PortError::invalid_input(
            "runtime должен быть docker|podman",
        )),
    }
}

fn daemon_id_from_endpoint(kind: RuntimeKind, endpoint: &str) -> Option<String> {
    let prefix = format!("local:{}:", kind_label(kind));
    endpoint
        .strip_prefix(&prefix)
        .filter(|id| !id.is_empty())
        .map(ToString::to_string)
}

fn validate_inventory(
    inventory: &RuntimeInventory,
    environment: &EnvironmentId,
    kind: RuntimeKind,
) -> Result<(), PortError> {
    for runtime in &inventory.runtimes {
        if &runtime.environment_id != environment
            || runtime.kind != kind
            || daemon_id_from_endpoint(kind, &runtime.endpoint).is_none()
        {
            return Err(PortError::new(
                ErrorCode::NotVerified,
                "remote inventory вернул runtime чужой identity",
            ));
        }
    }
    for container in &inventory.containers {
        validate_container_id(&container.id)?;
        if container.runtime_kind != kind
            || !inventory
                .runtimes
                .iter()
                .any(|runtime| runtime.endpoint == container.endpoint)
        {
            return Err(PortError::new(
                ErrorCode::NotVerified,
                "remote inventory вернул container чужого runtime",
            ));
        }
        if container
            .engine_candidates
            .iter()
            .any(|engine| !["dsh", "pi", "opencode", "codex"].contains(&engine.as_str()))
        {
            return Err(PortError::new(
                ErrorCode::NotVerified,
                "remote inventory вернул неизвестный engine hint",
            ));
        }
    }
    Ok(())
}

fn validate_container_id(id: &str) -> Result<(), PortError> {
    if id.is_empty()
        || id.len() > 256
        || !id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
    {
        return Err(PortError::invalid_input("container_id невалиден"));
    }
    Ok(())
}

fn validate_stream(stream: &str) -> Result<(), PortError> {
    if stream.is_empty()
        || stream.len() > 128
        || !stream
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | ':' | '.'))
    {
        return Err(PortError::invalid_input("stream невалиден"));
    }
    Ok(())
}

fn validate_digest(name: &str, value: &str) -> Result<(), PortError> {
    if value.len() != 64 || !value.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return Err(PortError::invalid_input(format!(
            "{name}: ожидается 64 hex"
        )));
    }
    Ok(())
}

fn validate_scope(
    scope: &Option<RequestScope>,
    environment_id: &str,
    engine_id: &str,
) -> Result<(), PortError> {
    if let Some(scope) = scope {
        if scope.environment_id.as_str() != environment_id {
            return Err(PortError::permission_required(
                "scope environment не совпадает с connector",
            ));
        }
        if let Some(session) = &scope.session_ref {
            if session.installation.environment_id.as_str() != environment_id
                || session.installation.engine_id != engine_id
            {
                return Err(PortError::permission_required(
                    "foreign session scope для connector",
                ));
            }
        }
    }
    Ok(())
}

fn validate_dispatch_payload(
    payload: &Value,
    scope: &RequestScope,
    environment_id: &str,
    engine_id: &str,
) -> Result<(), PortError> {
    if payload.to_string().len() > MAX_FRAME_BYTES / 2 {
        return Err(PortError::invalid_input("dispatch payload превышает лимит"));
    }
    let session: SessionRef = payload
        .get("sessionRef")
        .cloned()
        .ok_or_else(|| PortError::invalid_input("dispatch без sessionRef"))
        .and_then(|value| {
            serde_json::from_value(value)
                .map_err(|error| PortError::invalid_input(format!("sessionRef: {error}")))
        })?;
    session
        .validate()
        .map_err(|error| PortError::invalid_input(error.to_string()))?;
    if session.installation.environment_id.as_str() != environment_id
        || session.installation.engine_id != engine_id
    {
        return Err(PortError::permission_required(
            "dispatch sessionRef чужой среды/движка",
        ));
    }
    if scope.environment_id.as_str() != environment_id {
        return Err(PortError::permission_required("dispatch scope environment"));
    }
    let Some(scope_session) = &scope.session_ref else {
        return Err(PortError::invalid_input("dispatch scope без session_ref"));
    };
    if scope_session.identity_key() != session.identity_key() {
        return Err(PortError::permission_required(
            "dispatch scope sessionRef не совпадает с payload",
        ));
    }
    let request_id = payload
        .get("requestId")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| PortError::invalid_input("dispatch без requestId"))?;
    if scope.request_id.as_deref() != Some(request_id) {
        return Err(PortError::invalid_input(
            "dispatch scope.request_id не совпадает с payload",
        ));
    }
    if payload.get("text").and_then(Value::as_str).is_none() {
        return Err(PortError::invalid_input("dispatch без text"));
    }
    Ok(())
}

fn sanitize_dispatch_result(value: &Value) -> Value {
    let mut result = serde_json::Map::new();
    if let Some(accepted) = value.get("accepted").and_then(Value::as_bool) {
        result.insert("accepted".to_string(), Value::Bool(accepted));
    }
    if let Some(request_id) = value.get("requestId").and_then(Value::as_str) {
        if request_id.len() <= 128 {
            result.insert(
                "requestId".to_string(),
                Value::String(request_id.to_string()),
            );
        }
    }
    if let Some(status) = value.get("status").and_then(Value::as_str) {
        if [
            "accepted",
            "working",
            "completed",
            "succeeded",
            "failed",
            "canceled",
        ]
        .contains(&status)
        {
            result.insert("status".to_string(), Value::String(status.to_string()));
        }
    }
    if let Some(count) = value.get("sendCount").and_then(Value::as_u64) {
        if count <= 1_000_000 {
            result.insert("sendCount".to_string(), Value::from(count));
        }
    }
    if let Some(session) = value.get("session_ref") {
        if let Ok(parsed) = serde_json::from_value::<SessionRef>(session.clone()) {
            if parsed.validate().is_ok() {
                result.insert(
                    "session_ref".to_string(),
                    serde_json::to_value(parsed).unwrap_or(Value::Null),
                );
            }
        }
    }
    Value::Object(result)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(64);
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

enum FrameLine {
    Eof,
    Line(Vec<u8>),
    TooLarge,
    Partial,
}

/// Reads one newline-terminated frame without ever accumulating more than
/// `MAX_FRAME_BYTES` bytes. If the peer sends an oversized frame without a
/// newline, or closes mid-frame, the connection is terminated by the caller.
async fn read_frame_line<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
) -> std::io::Result<FrameLine> {
    let mut line = Vec::new();
    loop {
        let buffer = reader.fill_buf().await?;
        if buffer.is_empty() {
            return if line.is_empty() {
                Ok(FrameLine::Eof)
            } else {
                Ok(FrameLine::Partial)
            };
        }
        if let Some(newline) = buffer.iter().position(|byte| *byte == b'\n') {
            let take = newline + 1;
            if line.len().saturating_add(take) > MAX_FRAME_BYTES {
                return Ok(FrameLine::TooLarge);
            }
            line.extend_from_slice(&buffer[..take]);
            reader.consume(take);
            return Ok(FrameLine::Line(line));
        }
        let available = buffer.len();
        if line.len().saturating_add(available) > MAX_FRAME_BYTES {
            return Ok(FrameLine::TooLarge);
        }
        line.extend_from_slice(buffer);
        reader.consume(available);
    }
}

/// Runs the line-delimited JSON-RPC loop on stdin/stdout.
pub async fn serve_stdio(config_path: &std::path::Path) -> Result<(), PortError> {
    let config = ConnectorConfig::load(config_path)?;
    let connector = Connector::load(config)?;
    let mut reader = BufReader::new(tokio::io::stdin());
    let mut stdout = tokio::io::stdout();
    serve_io(connector, &mut reader, &mut stdout).await
}

async fn serve_io<R, W>(
    mut connector: Connector,
    reader: &mut R,
    stdout: &mut W,
) -> Result<(), PortError>
where
    R: tokio::io::AsyncBufRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    loop {
        // A stdio connector is a long-lived transport: waiting for the next
        // request must not time out and close the SSH session after idle.
        // Only EOF, a framing error or an oversized/partial frame terminates
        // the channel.
        let frame = match read_frame_line(reader).await {
            Ok(frame) => frame,
            Err(_) => break,
        };
        let line = match frame {
            FrameLine::Eof => break,
            FrameLine::TooLarge => {
                let response = error_response(0, PortError::invalid_input("frame превышает лимит"));
                write_response(stdout, &response).await?;
                break;
            }
            FrameLine::Partial => {
                let response = error_response(
                    0,
                    PortError::invalid_input("frame оборван без перевода строки"),
                );
                write_response(stdout, &response).await?;
                break;
            }
            FrameLine::Line(line) => line,
        };
        let Ok(text) = String::from_utf8(line) else {
            let response =
                error_response(0, PortError::invalid_input("malformed JSON-RPC request"));
            write_response(stdout, &response).await?;
            continue;
        };
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<Request>(trimmed) {
            Ok(request) => {
                if request.jsonrpc != "2.0" {
                    error_response(
                        request.id,
                        PortError::new(ErrorCode::IncompatibleVersion, "ожидается JSON-RPC 2.0"),
                    )
                } else {
                    match connector
                        .handle(&request.method, request.params, request.scope)
                        .await
                    {
                        Ok(result) => Response {
                            jsonrpc: "2.0".to_string(),
                            id: request.id,
                            result: Some(result),
                            error: None,
                        },
                        Err(error) => error_response(request.id, error),
                    }
                }
            }
            Err(_) => error_response(0, PortError::invalid_input("malformed JSON-RPC request")),
        };
        write_response(stdout, &response).await?;
    }
    Ok(())
}

fn error_response(id: u64, error: PortError) -> Response {
    Response {
        jsonrpc: "2.0".to_string(),
        id,
        result: None,
        error: Some(WireError {
            code: error.code,
            message: error.message,
        }),
    }
}

async fn write_response<W: tokio::io::AsyncWrite + Unpin>(
    stdout: &mut W,
    response: &Response,
) -> Result<(), PortError> {
    let mut line = serde_json::to_string(response)
        .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?;
    if line.len() > MAX_FRAME_BYTES {
        line = serde_json::to_string(&error_response(
            response.id,
            PortError::new(ErrorCode::EngineError, "response превышает лимит"),
        ))
        .unwrap_or_default();
    }
    line.push('\n');
    stdout
        .write_all(line.as_bytes())
        .await
        .map_err(|error| PortError::new(ErrorCode::Disconnected, error.to_string()))?;
    stdout
        .flush()
        .await
        .map_err(|error| PortError::new(ErrorCode::Disconnected, error.to_string()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_and_runtime_validation() {
        assert!(config::validate_token("id", "prod-a_1").is_ok());
        assert!(config::validate_token("id", "../x").is_err());
        assert!(validate_container_id("0123456789ab").is_ok());
        assert!(validate_container_id("bad id").is_err());
        assert!(validate_digest("id", &"a".repeat(64)).is_ok());
        assert!(validate_digest("id", "abc").is_err());
    }

    #[test]
    fn dispatch_result_sanitization_strips_text() {
        let value = json!({"accepted": true, "requestId":"r1", "status":"completed", "text":"secret prompt", "session_ref": {"installation":{"environment_id":"env-a","engine_id":"dsh","installation_id":"i"},"native_session_id":"s","project_id":null}});
        let safe = sanitize_dispatch_result(&value);
        assert!(safe.get("text").is_none());
        assert_eq!(safe.get("accepted"), Some(&Value::Bool(true)));
        assert!(safe.get("session_ref").is_some());
    }

    fn test_config(state_dir: std::path::PathBuf) -> ConnectorConfig {
        ConnectorConfig {
            version: R8B_PROTOCOL_VERSION.to_string(),
            environment_id: "env-a".to_string(),
            connector_id: "connector-1".to_string(),
            host_os: harnessport_protocol::identity::HostOs::Linux,
            state_dir,
            adapters: Vec::new(),
            runtimes: config::RuntimesConfig::default(),
            limits: config::LimitsConfig::default(),
        }
    }

    fn temp_state_dir(name: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!(
            "harnessport-connector-framing-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|value| value.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&root).expect("temp state dir");
        root
    }

    async fn read_response_line<R: tokio::io::AsyncBufRead + Unpin>(
        reader: &mut R,
    ) -> serde_json::Value {
        let mut line = String::new();
        let read = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            tokio::io::AsyncBufReadExt::read_line(reader, &mut line),
        )
        .await
        .expect("response must not wait for EOF/timeout")
        .expect("read response");
        assert!(read > 0, "server closed before sending a response");
        serde_json::from_str(line.trim()).expect("response JSON")
    }

    async fn initialize_over_duplex(
        name: &str,
    ) -> (
        tokio::io::WriteHalf<tokio::io::DuplexStream>,
        tokio::io::BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>,
        tokio::task::JoinHandle<Result<(), PortError>>,
        std::path::PathBuf,
    ) {
        let root = temp_state_dir(name);
        let (client, server) = tokio::io::duplex(MAX_FRAME_BYTES * 2 + 4096);
        let (server_read, server_write) = tokio::io::split(server);
        let mut reader = tokio::io::BufReader::new(server_read);
        let mut writer = server_write;
        let connector = Connector::load(test_config(root.join("state"))).expect("connector");
        let server_task =
            tokio::spawn(async move { serve_io(connector, &mut reader, &mut writer).await });
        let (client_read, mut client_write) = tokio::io::split(client);
        let mut client_reader = tokio::io::BufReader::new(client_read);
        let init = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"protocol_version": R8B_PROTOCOL_VERSION}
        });
        use tokio::io::AsyncWriteExt as _;
        client_write
            .write_all(format!("{init}\n").as_bytes())
            .await
            .expect("write initialize");
        client_write.flush().await.expect("flush initialize");
        let response = read_response_line(&mut client_reader).await;
        assert!(response.get("error").map(Value::is_null).unwrap_or(true));
        assert!(response["result"]["journal_epoch"].as_u64().unwrap_or(0) > 0);
        (client_write, client_reader, server_task, root)
    }

    #[tokio::test]
    async fn serve_io_processes_normal_frame_then_bounds_just_above_limit_frame() {
        let (mut client_write, mut client_reader, server_task, root) =
            initialize_over_duplex("with-newline").await;
        use tokio::io::AsyncWriteExt as _;
        let mut payload = vec![b'x'; MAX_FRAME_BYTES + 1];
        payload.push(b'\n');
        client_write
            .write_all(&payload)
            .await
            .expect("write oversized frame");
        client_write.flush().await.expect("flush oversized");
        let response = read_response_line(&mut client_reader).await;
        let error = response
            .get("error")
            .expect("oversized frame error response");
        assert!(
            error["message"]
                .as_str()
                .unwrap_or_default()
                .contains("frame превышает лимит"),
            "unexpected error: {response}"
        );
        let result = tokio::time::timeout(std::time::Duration::from_secs(5), server_task)
            .await
            .expect("server must terminate channel after oversize")
            .expect("join server");
        assert!(result.is_ok(), "server loop result: {result:?}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn serve_io_malformed_and_nested_frames_return_typed_errors_and_stay_alive() {
        let (mut client_write, mut client_reader, server_task, root) =
            initialize_over_duplex("malformed-nested").await;
        use tokio::io::AsyncWriteExt as _;
        for payload in [
            "{not-json}\n".to_string(),
            format!("{}0{}\n", "[".repeat(200), "]".repeat(200)),
        ] {
            assert!(payload.len() < MAX_FRAME_BYTES);
            client_write
                .write_all(payload.as_bytes())
                .await
                .expect("write malformed frame");
            client_write.flush().await.expect("flush malformed frame");
            let response = read_response_line(&mut client_reader).await;
            let error = response.get("error").expect("typed error response");
            assert!(
                error.get("code").and_then(Value::as_str).is_some(),
                "ожидался typed код ошибки: {response}"
            );
        }
        // Сервер не упал: следующий валидный запрос получает ответ.
        let follow_up = json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "adapter.dispatch_status",
            "params": {"adapter_id": "missing", "dispatch_id": "d"}
        });
        client_write
            .write_all(format!("{follow_up}\n").as_bytes())
            .await
            .expect("write follow-up");
        client_write.flush().await.expect("flush follow-up");
        let response = read_response_line(&mut client_reader).await;
        assert_eq!(
            response["id"], 9,
            "connector продолжил обслуживать кадры: {response}"
        );
        drop(client_write);
        drop(client_reader);
        let result = tokio::time::timeout(std::time::Duration::from_secs(5), server_task)
            .await
            .expect("server exits on EOF")
            .expect("join server");
        assert!(result.is_ok(), "server loop result: {result:?}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn serve_io_bounds_oversized_payload_without_newline_and_terminates() {
        let (mut client_write, mut client_reader, server_task, root) =
            initialize_over_duplex("no-newline").await;
        use tokio::io::AsyncWriteExt as _;
        let payload = vec![b'x'; MAX_FRAME_BYTES + 1];
        client_write
            .write_all(&payload)
            .await
            .expect("write oversized no-newline frame");
        client_write.flush().await.expect("flush oversized");
        let response = read_response_line(&mut client_reader).await;
        let error = response
            .get("error")
            .expect("oversized frame error response");
        assert!(
            error["message"]
                .as_str()
                .unwrap_or_default()
                .contains("frame превышает лимит"),
            "unexpected error: {response}"
        );
        let result = tokio::time::timeout(std::time::Duration::from_secs(5), server_task)
            .await
            .expect("server must terminate channel without waiting for newline/EOF")
            .expect("join server");
        assert!(result.is_ok(), "server loop result: {result:?}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn serve_io_stays_responsive_after_idle_and_exits_on_eof() {
        let (mut client_write, mut client_reader, server_task, root) =
            initialize_over_duplex("idle").await;
        use tokio::io::AsyncWriteExt as _;
        // Regression for the removed 300s read deadline: an idle connector
        // must keep waiting for the next frame instead of closing the session.
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        let follow_up = json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "adapter.dispatch_status",
            "params": {"adapter_id": "missing", "dispatch_id": "d"}
        });
        client_write
            .write_all(format!("{follow_up}\n").as_bytes())
            .await
            .expect("write after idle");
        client_write.flush().await.expect("flush after idle");
        let response = read_response_line(&mut client_reader).await;
        assert_eq!(
            response["id"], 11,
            "connector responds after idle: {response}"
        );
        assert!(response.get("error").is_some());
        drop(client_write);
        drop(client_reader);
        let result = tokio::time::timeout(std::time::Duration::from_secs(5), server_task)
            .await
            .expect("server exits on EOF")
            .expect("join server");
        assert!(result.is_ok(), "server loop result: {result:?}");
        let _ = std::fs::remove_dir_all(root);
    }
}
