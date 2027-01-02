//! R8b: remote hosts, pinned SSH transport, observe-only remote containers and
//! scoped remote event replay.
//!
//! All remote functionality is opt-in through `--r8b-config`; an absent or
//! empty config denies every remote operation and never spawns SSH.

use crate::api::CoreState;
use crate::events::now_rfc3339;
use crate::grants::{Grant, GrantScope, GrantStore};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use harnessport_protocol::errors::{ErrorCode, PortError};
use harnessport_protocol::identity::{
    EnvironmentDescriptor, EnvironmentId, EnvironmentKind, EnvironmentState, HostOs,
};
use harnessport_protocol::ipc::{MAX_FRAME_BYTES, Request, RequestScope, Response as WireResponse};
use harnessport_protocol::remote::{
    R8B_API_VERSION, R8B_PROTOCOL_VERSION, R8bMeta, RemoteCapabilities, RemoteError, RemoteEvent,
    RemoteHandshake, RemoteHostState, RemoteHostStatus,
};
use harnessport_runtimes::{ContainerCandidate, RuntimeInventory, RuntimeKind};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Component, Path as FsPath, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

// ---------------------------------------------------------------------------
// Operator configuration (`--r8b-config`)
// ---------------------------------------------------------------------------

/// File schema for `--r8b-config`. Strict and operator-only.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct R8bConfigFile {
    pub version: String,
    #[serde(default)]
    pub hosts: Vec<RemoteHostFile>,
    #[serde(default)]
    pub adapter_bindings: Vec<AdapterBindingFile>,
    #[serde(default)]
    pub grants: Vec<GrantFile>,
    #[serde(default)]
    pub container_grants: Vec<ContainerGrantFile>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteHostFile {
    pub id: String,
    pub environment_id: String,
    pub host_os: HostOs,
    pub ssh_program: PathBuf,
    /// Documentation-only ssh config; any active directive is rejected and the
    /// file is never passed to ssh.
    #[serde(default)]
    pub ssh_config: Option<PathBuf>,
    pub known_hosts: PathBuf,
    pub host_key_fingerprint: String,
    pub hostname: String,
    #[serde(default = "default_ssh_port")]
    pub port: u16,
    pub user: String,
    pub identity_file: PathBuf,
    pub remote_connector: String,
    pub remote_config: String,
    pub expected_connector_id: String,
    #[serde(default)]
    pub auto_connect: bool,
    #[serde(default)]
    pub reconnect: ReconnectFile,
    #[serde(default = "default_connect_timeout")]
    pub connect_timeout_ms: u64,
}

fn default_ssh_port() -> u16 {
    22
}
fn default_connect_timeout() -> u64 {
    10_000
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReconnectFile {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_max_attempts")]
    pub max_attempts: u32,
    #[serde(default = "default_base_ms")]
    pub base_ms: u64,
    #[serde(default = "default_max_ms")]
    pub max_ms: u64,
}
fn default_true() -> bool {
    true
}
fn default_max_attempts() -> u32 {
    5
}
fn default_base_ms() -> u64 {
    1000
}
fn default_max_ms() -> u64 {
    30_000
}
impl Default for ReconnectFile {
    fn default() -> Self {
        Self {
            enabled: true,
            max_attempts: 5,
            base_ms: 1000,
            max_ms: 30_000,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdapterBindingFile {
    pub host_id: String,
    pub adapter_id: String,
    pub installation_id: String,
    pub engine_id: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GrantFile {
    pub id: String,
    pub permission: String,
    pub expires_at_unix_ms: u64,
    pub scope: GrantScope,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContainerGrantFile {
    pub id: String,
    pub permission: String,
    pub expires_at_unix_ms: u64,
    pub host_id: String,
    pub environment_id: String,
    pub runtime: String,
    pub daemon_id: String,
    pub container_id: String,
    #[serde(default)]
    pub task_id: Option<String>,
}

const R8B_GRANT_PERMISSIONS: [&str; 13] = [
    "remote.host.read",
    "remote.connect",
    "remote.inventory.read",
    "remote.events.read",
    "container.inspect",
    "container.attach",
    "session.read",
    "history.read",
    "session.send",
    "session.watch",
    "session.attach",
    "task.read",
    "task.cancel",
];
const R8B_CONTAINER_PERMISSIONS: [&str; 2] = ["container.inspect", "container.attach"];

#[derive(Debug, Clone)]
pub struct RemoteHostConfig {
    pub id: String,
    pub environment_id: EnvironmentId,
    pub host_os: HostOs,
    pub ssh_program: PathBuf,
    pub ssh_config: Option<PathBuf>,
    pub known_hosts: PathBuf,
    pub host_key_fingerprint: String,
    pub hostname: String,
    pub port: u16,
    pub user: String,
    pub identity_file: PathBuf,
    pub remote_connector: String,
    pub remote_config: String,
    pub expected_connector_id: String,
    pub auto_connect: bool,
    pub reconnect: ReconnectFile,
    pub connect_timeout_ms: u64,
}

#[derive(Debug, Clone)]
pub struct RemoteAdapterBinding {
    pub host_id: String,
    pub adapter_id: String,
    pub installation_id: String,
    pub engine_id: String,
    pub environment_id: EnvironmentId,
    pub watch_binding: crate::api::WatchBinding,
}

#[derive(Debug, Clone)]
pub struct RemoteContainerGrant {
    pub id: String,
    pub permission: String,
    pub expires_at: SystemTime,
    pub host_id: String,
    pub environment_id: EnvironmentId,
    pub runtime: RuntimeKind,
    pub daemon_id: String,
    pub container_id: String,
    pub task_id: Option<String>,
}

impl RemoteContainerGrant {
    #[allow(clippy::too_many_arguments)]
    fn matches(
        &self,
        host_id: &str,
        environment: &EnvironmentId,
        runtime: RuntimeKind,
        daemon_id: Option<&str>,
        container_id: &str,
        task_id: Option<&str>,
        now: SystemTime,
    ) -> bool {
        self.expires_at > now
            && self.host_id == host_id
            && &self.environment_id == environment
            && self.runtime == runtime
            && self.container_id == container_id
            && self
                .task_id
                .as_deref()
                .map(|required| task_id == Some(required))
                .unwrap_or(true)
            && daemon_id
                .map(|daemon| self.daemon_id == daemon)
                .unwrap_or(true)
    }
}

#[derive(Debug, Clone, Default)]
pub struct R8bConfig {
    pub generation: u64,
    pub hosts: Vec<RemoteHostConfig>,
    pub bindings: Vec<RemoteAdapterBinding>,
    pub grants: GrantStore,
    pub container_grants: Vec<RemoteContainerGrant>,
}

impl R8bConfig {
    pub fn host(&self, id: &str) -> Option<&RemoteHostConfig> {
        self.hosts.iter().find(|host| host.id == id)
    }

    pub fn host_by_env(&self, environment: &EnvironmentId) -> Option<&RemoteHostConfig> {
        self.hosts
            .iter()
            .find(|host| &host.environment_id == environment)
    }

    pub fn binding_for(&self, host: &str, adapter: &str) -> Option<&RemoteAdapterBinding> {
        self.bindings
            .iter()
            .find(|binding| binding.host_id == host && binding.adapter_id == adapter)
    }
}

/// Loads and strictly validates `--r8b-config` before any SSH spawn.
pub fn load_r8b_config(path: &FsPath) -> Result<R8bConfig, PortError> {
    if !path.is_absolute() {
        return Err(PortError::invalid_input(
            "r8b-config path должен быть абсолютным",
        ));
    }
    let meta = std::fs::symlink_metadata(path)
        .map_err(|error| PortError::new(ErrorCode::EngineError, format!("r8b-config: {error}")))?;
    if !meta.file_type().is_file() {
        return Err(PortError::invalid_input(
            "r8b-config должен быть обычным файлом",
        ));
    }
    validate_local_path(path, "r8b-config")?;
    check_not_group_world_writable(path, "r8b-config")?;
    let bytes = std::fs::read(path)
        .map_err(|error| PortError::new(ErrorCode::EngineError, format!("r8b-config: {error}")))?;
    let file: R8bConfigFile = serde_json::from_slice(&bytes)
        .map_err(|error| PortError::invalid_input(format!("r8b-config JSON: {error}")))?;
    build_r8b_config(file)
}

fn build_r8b_config(file: R8bConfigFile) -> Result<R8bConfig, PortError> {
    if file.version != R8B_PROTOCOL_VERSION {
        return Err(PortError::new(
            ErrorCode::IncompatibleVersion,
            "r8b-config version несовместим",
        ));
    }
    let mut hosts = Vec::new();
    let mut host_ids = HashSet::new();
    let mut env_ids = HashSet::new();
    for raw in &file.hosts {
        let host = validate_host(raw)?;
        if !host_ids.insert(host.id.clone()) {
            return Err(PortError::invalid_input(format!(
                "duplicate host id {}",
                host.id
            )));
        }
        if !env_ids.insert(host.environment_id.clone()) {
            return Err(PortError::invalid_input(format!(
                "duplicate remote environment_id {}",
                host.environment_id
            )));
        }
        hosts.push(host);
    }
    let mut bindings = Vec::new();
    let mut binding_keys = HashSet::new();
    for raw in &file.adapter_bindings {
        validate_token("adapter_binding.host_id", &raw.host_id)?;
        validate_token("adapter_binding.adapter_id", &raw.adapter_id)?;
        validate_token("adapter_binding.installation_id", &raw.installation_id)?;
        validate_token("adapter_binding.engine_id", &raw.engine_id)?;
        let Some(host) = hosts.iter().find(|host| host.id == raw.host_id) else {
            return Err(PortError::invalid_input(
                "adapter_binding ссылается на неизвестный host",
            ));
        };
        if !binding_keys.insert((raw.host_id.clone(), raw.adapter_id.clone())) {
            return Err(PortError::invalid_input("duplicate adapter binding"));
        }
        bindings.push(RemoteAdapterBinding {
            host_id: raw.host_id.clone(),
            adapter_id: raw.adapter_id.clone(),
            installation_id: raw.installation_id.clone(),
            engine_id: raw.engine_id.clone(),
            environment_id: host.environment_id.clone(),
            watch_binding: crate::api::WatchBinding {
                manifest: PathBuf::from(format!("r8b://{}/{}", raw.host_id, raw.adapter_id)),
                environment_id: host.environment_id.clone(),
                installation_id: raw.installation_id.clone(),
                engine_id: raw.engine_id.clone(),
            },
        });
    }
    let mut grants = Vec::new();
    for raw in &file.grants {
        if !R8B_GRANT_PERMISSIONS.contains(&raw.permission.as_str()) {
            return Err(PortError::invalid_input(format!(
                "неизвестный R8b permission {}",
                raw.permission
            )));
        }
        validate_token("grant.id", &raw.id)?;
        if !env_ids.contains(&raw.scope.environment_id) {
            return Err(PortError::invalid_input(
                "grant scope.environment_id не принадлежит remote host",
            ));
        }
        raw.scope.validate()?;
        grants.push(Grant {
            id: raw.id.clone(),
            permission: raw.permission.clone(),
            scope: raw.scope.clone(),
            expires_at: UNIX_EPOCH + Duration::from_millis(raw.expires_at_unix_ms),
        });
    }
    let mut container_grants = Vec::new();
    for raw in &file.container_grants {
        if !R8B_CONTAINER_PERMISSIONS.contains(&raw.permission.as_str()) {
            return Err(PortError::invalid_input(format!(
                "неизвестный container permission {}",
                raw.permission
            )));
        }
        validate_token("container_grant.id", &raw.id)?;
        let host = hosts
            .iter()
            .find(|host| host.id == raw.host_id)
            .ok_or_else(|| PortError::invalid_input("container grant неизвестный host"))?;
        let environment = EnvironmentId::new(&raw.environment_id)
            .map_err(|error| PortError::invalid_input(error.to_string()))?;
        if environment != host.environment_id {
            return Err(PortError::invalid_input(
                "container grant environment не совпадает с host environment",
            ));
        }
        let runtime = parse_runtime_kind(&raw.runtime)?;
        validate_token("container_grant.daemon_id", &raw.daemon_id)?;
        validate_token("container_grant.container_id", &raw.container_id)?;
        if let Some(task) = &raw.task_id {
            validate_token("container_grant.task_id", task)?;
        }
        container_grants.push(RemoteContainerGrant {
            id: raw.id.clone(),
            permission: raw.permission.clone(),
            expires_at: UNIX_EPOCH + Duration::from_millis(raw.expires_at_unix_ms),
            host_id: raw.host_id.clone(),
            environment_id: environment,
            runtime,
            daemon_id: raw.daemon_id.clone(),
            container_id: raw.container_id.clone(),
            task_id: raw.task_id.clone(),
        });
    }
    Ok(R8bConfig {
        generation: 1,
        hosts,
        bindings,
        grants: GrantStore::from(grants),
        container_grants,
    })
}

fn validate_host(raw: &RemoteHostFile) -> Result<RemoteHostConfig, PortError> {
    validate_token("host.id", &raw.id)?;
    let environment_id = EnvironmentId::new(&raw.environment_id)
        .map_err(|error| PortError::invalid_input(error.to_string()))?;
    validate_hostname(&raw.hostname)?;
    validate_user(&raw.user)?;
    if raw.port == 0 {
        return Err(PortError::invalid_input("ssh port вне границ"));
    }
    validate_token("expected_connector_id", &raw.expected_connector_id)?;
    if raw.connect_timeout_ms == 0 || raw.connect_timeout_ms > 120_000 {
        return Err(PortError::invalid_input("connect_timeout_ms вне границ"));
    }
    if raw.reconnect.base_ms == 0
        || raw.reconnect.max_ms < raw.reconnect.base_ms
        || raw.reconnect.max_ms > 300_000
        || raw.reconnect.max_attempts > 20
        || (raw.reconnect.enabled && raw.reconnect.max_attempts == 0)
    {
        return Err(PortError::invalid_input("reconnect limits невалидны"));
    }
    let ssh_program = validate_local_ssh_program(&raw.ssh_program)?;
    let identity_file = validate_local_identity(&raw.identity_file)?;
    let known_hosts = validate_local_known_hosts(&raw.known_hosts)?;
    let ssh_config = match &raw.ssh_config {
        Some(path) => {
            let path = validate_local_untrusted_file(path, "ssh_config")?;
            let text = std::fs::read_to_string(&path)
                .map_err(|error| PortError::invalid_input(format!("ssh_config: {error}")))?;
            if text
                .lines()
                .map(str::trim)
                .any(|line| !line.is_empty() && !line.starts_with('#'))
            {
                return Err(PortError::new(
                    ErrorCode::PermissionRequired,
                    "ssh_config содержит директивы: R8b не доверяет ssh_config; \
                     используйте явные hostname/port/user/identity_file",
                ));
            }
            Some(path)
        }
        None => None,
    };
    validate_remote_path(&raw.remote_connector, "remote_connector")?;
    validate_remote_path(&raw.remote_config, "remote_config")?;
    validate_known_hosts(
        &known_hosts,
        &raw.hostname,
        raw.port,
        &raw.host_key_fingerprint,
    )?;
    Ok(RemoteHostConfig {
        id: raw.id.clone(),
        environment_id,
        host_os: raw.host_os,
        ssh_program,
        ssh_config,
        known_hosts,
        host_key_fingerprint: raw.host_key_fingerprint.clone(),
        hostname: raw.hostname.clone(),
        port: raw.port,
        user: raw.user.clone(),
        identity_file,
        remote_connector: raw.remote_connector.clone(),
        remote_config: raw.remote_config.clone(),
        expected_connector_id: raw.expected_connector_id.clone(),
        auto_connect: raw.auto_connect,
        reconnect: raw.reconnect.clone(),
        connect_timeout_ms: raw.connect_timeout_ms,
    })
}

/// Rejects local paths whose textual form could be reinterpreted by OpenSSH:
/// whitespace, OpenSSH `%` tokens, shell/variable metacharacters and ambiguous
/// path components are all invalid. The effective argv always uses the exact
/// validated `Path` value for `-i` and `UserKnownHostsFile=`.
fn validate_local_path(path: &FsPath, name: &str) -> Result<(), PortError> {
    let Some(text) = path.to_str() else {
        return Err(PortError::invalid_input(format!(
            "{name}: путь должен быть UTF-8"
        )));
    };
    if text.is_empty() || text.len() > 4096 || text.ends_with('/') || text.contains("//") {
        return Err(PortError::invalid_input(format!(
            "{name}: недопустимый локальный путь"
        )));
    }
    if path
        .components()
        .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
    {
        return Err(PortError::invalid_input(format!(
            "{name} не должен содержать . или .."
        )));
    }
    #[cfg(unix)]
    {
        if !text.starts_with('/')
            || !text
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || "/._@+-".contains(ch))
        {
            return Err(PortError::invalid_input(format!(
                "{name}: недопустимые символы в локальном пути (пробелы, кавычки, \
                 escape-последовательности, %, ~, $ и т.п.)"
            )));
        }
    }
    #[cfg(not(unix))]
    {
        if !path.is_absolute()
            || text.chars().any(|ch| {
                ch.is_whitespace()
                    || ch.is_control()
                    || matches!(ch, '%' | '$' | '"' | '\'' | '~' | '`' | ';' | ',' | '=')
            })
        {
            return Err(PortError::invalid_input(format!(
                "{name}: недопустимые символы в локальном пути"
            )));
        }
    }
    Ok(())
}

fn absolute_regular_file(path: &FsPath, name: &str) -> Result<PathBuf, PortError> {
    validate_local_path(path, name)?;
    if !path.is_absolute() {
        return Err(PortError::invalid_input(format!(
            "{name} должен быть абсолютным"
        )));
    }
    let meta = std::fs::symlink_metadata(path)
        .map_err(|error| PortError::invalid_input(format!("{name}: {error}")))?;
    if !meta.file_type().is_file() {
        return Err(PortError::invalid_input(format!(
            "{name} должен быть обычным файлом"
        )));
    }
    Ok(path.to_path_buf())
}

#[cfg(unix)]
fn unix_mode(path: &FsPath, name: &str) -> Result<u32, PortError> {
    use std::os::unix::fs::PermissionsExt;
    Ok(std::fs::symlink_metadata(path)
        .map_err(|error| PortError::invalid_input(format!("{name}: {error}")))?
        .permissions()
        .mode())
}

/// POSIX mode checks are unconditional on Unix. If the filesystem cannot
/// enforce/represent the required bits (for example drvfs reporting 0777 for
/// every file), validation fails closed instead of guessing that modes are
/// "not enforced" and silently skipping the check.
fn check_not_group_world_writable(path: &FsPath, name: &str) -> Result<(), PortError> {
    #[cfg(unix)]
    {
        if unix_mode(path, name)? & 0o022 != 0 {
            return Err(PortError::new(
                ErrorCode::PermissionRequired,
                format!("{name} не должен быть group/world-writable"),
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = (path, name);
    Ok(())
}

fn validate_local_ssh_program(path: &FsPath) -> Result<PathBuf, PortError> {
    let path = absolute_regular_file(path, "ssh_program")?;
    #[cfg(unix)]
    {
        let mode = unix_mode(&path, "ssh_program")?;
        if mode & 0o100 == 0 {
            return Err(PortError::invalid_input(
                "ssh_program должен быть исполняемым владельцем",
            ));
        }
        if mode & 0o022 != 0 {
            return Err(PortError::new(
                ErrorCode::PermissionRequired,
                "ssh_program не должен быть group/world-writable",
            ));
        }
    }
    Ok(path)
}

fn validate_local_identity(path: &FsPath) -> Result<PathBuf, PortError> {
    let path = absolute_regular_file(path, "identity_file")?;
    #[cfg(unix)]
    {
        if unix_mode(&path, "identity_file")? & 0o077 != 0 {
            return Err(PortError::new(
                ErrorCode::PermissionRequired,
                "identity_file должен быть доступен только владельцу (0600)",
            ));
        }
    }
    Ok(path)
}

fn validate_local_known_hosts(path: &FsPath) -> Result<PathBuf, PortError> {
    let path = absolute_regular_file(path, "known_hosts")?;
    check_not_group_world_writable(&path, "known_hosts")?;
    Ok(path)
}

fn validate_local_untrusted_file(path: &FsPath, name: &str) -> Result<PathBuf, PortError> {
    let path = absolute_regular_file(path, name)?;
    check_not_group_world_writable(&path, name)?;
    Ok(path)
}

fn validate_token(name: &str, value: &str) -> Result<(), PortError> {
    if value.is_empty()
        || value.len() > 128
        || !value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "-_.:".contains(ch))
    {
        return Err(PortError::invalid_input(format!(
            "{name}: недопустимый идентификатор"
        )));
    }
    Ok(())
}

fn validate_hostname(value: &str) -> Result<(), PortError> {
    if value.is_empty()
        || value.len() > 253
        || value.starts_with('-')
        || !value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ".-_".contains(ch))
    {
        return Err(PortError::invalid_input("hostname невалиден"));
    }
    Ok(())
}

fn validate_user(value: &str) -> Result<(), PortError> {
    if value.is_empty()
        || value.len() > 64
        || value.starts_with('-')
        || !value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "._-".contains(ch))
    {
        return Err(PortError::invalid_input("ssh user невалиден"));
    }
    Ok(())
}

fn validate_remote_path(value: &str, name: &str) -> Result<(), PortError> {
    if !value.starts_with('/')
        || value.len() > 512
        || value.ends_with('/')
        || value.contains("//")
        || value.split('/').any(|part| part == "." || part == "..")
        || !value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "/._-".contains(ch))
    {
        return Err(PortError::invalid_input(format!(
            "{name}: недопустимый remote path (только /A-Za-z0-9._-)"
        )));
    }
    Ok(())
}

fn parse_runtime_kind(value: &str) -> Result<RuntimeKind, PortError> {
    match value {
        "docker" => Ok(RuntimeKind::Docker),
        "podman" => Ok(RuntimeKind::Podman),
        _ => Err(PortError::invalid_input(
            "runtime должен быть docker|podman",
        )),
    }
}

fn runtime_label(kind: RuntimeKind) -> &'static str {
    match kind {
        RuntimeKind::Docker => "docker",
        RuntimeKind::Podman => "podman",
    }
}

fn validate_known_hosts(
    path: &FsPath,
    hostname: &str,
    port: u16,
    expected_fingerprint: &str,
) -> Result<(), PortError> {
    let expected = expected_fingerprint
        .strip_prefix("SHA256:")
        .ok_or_else(|| {
            PortError::invalid_input("host_key_fingerprint должен иметь формат SHA256:<base64>")
        })?
        .trim_end_matches('=');
    if expected.is_empty() || expected.len() > 128 {
        return Err(PortError::invalid_input("host_key_fingerprint невалиден"));
    }
    let text = std::fs::read_to_string(path)
        .map_err(|error| PortError::invalid_input(format!("known_hosts: {error}")))?;
    let mut active = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        active.push(line);
    }
    if active.len() != 1 {
        return Err(PortError::invalid_input(
            "known_hosts должен содержать ровно одну закреплённую запись",
        ));
    }
    let fields: Vec<&str> = active[0].split_whitespace().collect();
    if fields.len() < 3 {
        return Err(PortError::invalid_input("known_hosts запись неполна"));
    }
    let host_field = fields[0];
    if host_field.starts_with('|')
        || host_field.contains(',')
        || host_field.contains('*')
        || host_field.contains('?')
        || host_field.starts_with('@')
    {
        return Err(PortError::invalid_input(
            "known_hosts: hashed/wildcard/multi-host записи запрещены",
        ));
    }
    let expected_host = if port == 22 {
        hostname.to_string()
    } else {
        format!("[{hostname}]:{port}")
    };
    if host_field != expected_host && host_field != format!("[{hostname}]:{port}") {
        return Err(PortError::invalid_input(
            "known_hosts host не совпадает с закреплённым hostname/port",
        ));
    }
    let key_type = fields[1];
    if ![
        "ssh-ed25519",
        "ssh-rsa",
        "ecdsa-sha2-nistp256",
        "ecdsa-sha2-nistp384",
        "ecdsa-sha2-nistp521",
    ]
    .contains(&key_type)
    {
        return Err(PortError::invalid_input("known_hosts key type не разрешён"));
    }
    let blob = base64_decode(fields[2])?;
    let computed = base64_no_pad(&Sha256::digest(&blob));
    if computed != expected {
        return Err(PortError::new(
            ErrorCode::IdentityMismatch,
            "host_key_fingerprint не совпадает с pinned known_hosts key",
        ));
    }
    Ok(())
}

fn base64_no_pad(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut output = String::new();
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let combined = (b0 << 16) | (b1 << 8) | b2;
        output.push(TABLE[((combined >> 18) & 63) as usize] as char);
        output.push(TABLE[((combined >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            output.push(TABLE[((combined >> 6) & 63) as usize] as char);
        }
        if chunk.len() > 2 {
            output.push(TABLE[(combined & 63) as usize] as char);
        }
    }
    output
}

fn base64_decode(text: &str) -> Result<Vec<u8>, PortError> {
    if text.is_empty() || text.len() % 4 != 0 {
        return Err(PortError::invalid_input("known_hosts key base64 невалиден"));
    }
    let value = |byte: u8| -> Result<u8, PortError> {
        match byte {
            b'A'..=b'Z' => Ok(byte - b'A'),
            b'a'..=b'z' => Ok(byte - b'a' + 26),
            b'0'..=b'9' => Ok(byte - b'0' + 52),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err(PortError::invalid_input("known_hosts key base64 невалиден")),
        }
    };
    let mut output = Vec::new();
    for chunk in text.as_bytes().chunks(4) {
        if chunk[..2].contains(&b'=') {
            return Err(PortError::invalid_input("known_hosts key base64 невалиден"));
        }
        let a = value(chunk[0])? as u32;
        let b = value(chunk[1])? as u32;
        let c = if chunk[2] == b'=' {
            0
        } else {
            value(chunk[2])? as u32
        };
        let d = if chunk[3] == b'=' {
            0
        } else {
            value(chunk[3])? as u32
        };
        let combined = (a << 18) | (b << 12) | (c << 6) | d;
        output.push((combined >> 16) as u8);
        if chunk[2] != b'=' {
            output.push((combined >> 8) as u8);
        }
        if chunk[3] != b'=' {
            output.push(combined as u8);
        }
    }
    Ok(output)
}

// ---------------------------------------------------------------------------
// SSH transport
// ---------------------------------------------------------------------------

/// Validates that host values cannot smuggle ssh options or escape pinning.
pub fn validate_ssh_host(host: &RemoteHostConfig) -> Result<(), PortError> {
    validate_hostname(&host.hostname)?;
    validate_user(&host.user)?;
    validate_remote_path(&host.remote_connector, "remote_connector")?;
    validate_remote_path(&host.remote_config, "remote_config")?;
    validate_local_ssh_program(&host.ssh_program)?;
    validate_local_identity(&host.identity_file)?;
    validate_local_known_hosts(&host.known_hosts)?;
    if let Some(ssh_config) = &host.ssh_config {
        validate_local_untrusted_file(ssh_config, "ssh_config")?;
    }
    if host.port == 0 {
        return Err(PortError::invalid_input("ssh port вне границ"));
    }
    validate_known_hosts(
        &host.known_hosts,
        &host.hostname,
        host.port,
        &host.host_key_fingerprint,
    )?;
    Ok(())
}

/// Builds the exact OpenSSH argv. Arbitrary ssh_config is never used: `-F`
/// points at the null device and every security-relevant option is explicit.
pub fn ssh_argv(host: &RemoteHostConfig) -> Result<Vec<String>, PortError> {
    validate_ssh_host(host)?;
    let mut argv: Vec<String> = vec![
        host.ssh_program.display().to_string(),
        "-F".to_string(),
        null_device().to_string(),
        "-T".to_string(),
        "-i".to_string(),
        host.identity_file.display().to_string(),
        "-l".to_string(),
        host.user.clone(),
        "-p".to_string(),
        host.port.to_string(),
    ];
    for option in ssh_hardening_options(host) {
        argv.push("-o".to_string());
        argv.push(option);
    }
    argv.push(host.hostname.clone());
    argv.push(host.remote_connector.clone());
    argv.push("--config".to_string());
    argv.push(host.remote_config.clone());
    argv.push("--stdio".to_string());
    Ok(argv)
}

fn ssh_hardening_options(host: &RemoteHostConfig) -> Vec<String> {
    vec![
        "BatchMode=yes".to_string(),
        "StrictHostKeyChecking=yes".to_string(),
        "CheckHostIP=no".to_string(),
        "UpdateHostKeys=no".to_string(),
        format!("UserKnownHostsFile={}", host.known_hosts.display()),
        format!("GlobalKnownHostsFile={}", null_device()),
        "IdentitiesOnly=yes".to_string(),
        "IdentityAgent=none".to_string(),
        "PubkeyAuthentication=yes".to_string(),
        "PasswordAuthentication=no".to_string(),
        "KbdInteractiveAuthentication=no".to_string(),
        "HostbasedAuthentication=no".to_string(),
        "GSSAPIAuthentication=no".to_string(),
        "ForwardAgent=no".to_string(),
        "ForwardX11=no".to_string(),
        "ClearAllForwardings=yes".to_string(),
        "ProxyJump=none".to_string(),
        "ProxyCommand=none".to_string(),
        "PermitLocalCommand=no".to_string(),
        "RequestTTY=no".to_string(),
        "CanonicalizeHostname=no".to_string(),
        "ControlMaster=no".to_string(),
        "ControlPath=none".to_string(),
        "ControlPersist=no".to_string(),
        "Tunnel=no".to_string(),
        "ServerAliveInterval=15".to_string(),
        "ServerAliveCountMax=3".to_string(),
        "LogLevel=ERROR".to_string(),
        format!(
            "ConnectTimeout={}",
            host.connect_timeout_ms.div_ceil(1000).max(1)
        ),
    ]
}

fn null_device() -> &'static str {
    if cfg!(windows) { "NUL" } else { "/dev/null" }
}

/// Line-protocol channel to a remote connector.
#[async_trait::async_trait]
pub trait RemoteChannel: Send + Sync {
    async fn call(
        &self,
        method: &str,
        params: Value,
        scope: Option<RequestScope>,
    ) -> Result<Value, PortError>;
    async fn close(&self);
    fn is_closed(&self) -> bool;
}

struct SshInner {
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
    closed: bool,
}

/// Outbound pinned SSH process speaking bounded JSON-RPC lines.
pub struct SshChannel {
    inner: tokio::sync::Mutex<SshInner>,
    child: std::sync::Mutex<Option<Child>>,
    call_timeout: Duration,
    atomic_closed: std::sync::atomic::AtomicBool,
}

impl SshChannel {
    pub async fn spawn(host: &RemoteHostConfig) -> Result<Arc<Self>, PortError> {
        let argv = ssh_argv(host)?;
        let mut command = Command::new(&argv[0]);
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
        command
            .args(&argv[1..])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        let mut child = command.spawn().map_err(|_| {
            PortError::new(
                ErrorCode::RemoteUnavailable,
                "не удалось запустить ssh transport",
            )
        })?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| PortError::new(ErrorCode::EngineError, "ssh transport без stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| PortError::new(ErrorCode::EngineError, "ssh transport без stdout"))?;
        Ok(Arc::new(Self {
            inner: tokio::sync::Mutex::new(SshInner {
                stdin,
                stdout: BufReader::new(stdout),
                next_id: 1,
                closed: false,
            }),
            child: std::sync::Mutex::new(Some(child)),
            call_timeout: Duration::from_millis(host.connect_timeout_ms.max(1000)),
            atomic_closed: std::sync::atomic::AtomicBool::new(false),
        }))
    }
}

impl SshInner {
    async fn read_line(&mut self) -> Result<String, PortError> {
        let mut line = Vec::new();
        loop {
            let buffer = self.stdout.fill_buf().await.map_err(|_| {
                self.closed = true;
                PortError::new(ErrorCode::Disconnected, "ssh transport чтение не удалось")
            })?;
            if buffer.is_empty() {
                self.closed = true;
                return if line.is_empty() {
                    Err(PortError::new(
                        ErrorCode::Disconnected,
                        "ssh transport закрыт",
                    ))
                } else {
                    Err(PortError::new(
                        ErrorCode::EngineError,
                        "ssh frame оборван без перевода строки",
                    ))
                };
            }
            if let Some(newline) = buffer.iter().position(|byte| *byte == b'\n') {
                let take = newline + 1;
                if line.len().saturating_add(take) > MAX_FRAME_BYTES {
                    self.closed = true;
                    return Err(PortError::new(
                        ErrorCode::EngineError,
                        "ssh frame превышает лимит",
                    ));
                }
                line.extend_from_slice(&buffer[..take]);
                self.stdout.consume(take);
                break;
            }
            let available = buffer.len();
            if line.len().saturating_add(available) > MAX_FRAME_BYTES {
                self.closed = true;
                return Err(PortError::new(
                    ErrorCode::EngineError,
                    "ssh frame превышает лимит (нет перевода строки)",
                ));
            }
            line.extend_from_slice(buffer);
            self.stdout.consume(available);
        }
        String::from_utf8(line)
            .map(|line| line.trim_end_matches(['\r', '\n']).to_string())
            .map_err(|_| {
                self.closed = true;
                PortError::new(ErrorCode::EngineError, "ssh frame не UTF-8")
            })
    }

    async fn call(
        &mut self,
        method: &str,
        params: Value,
        scope: Option<RequestScope>,
    ) -> Result<Value, PortError> {
        if self.closed {
            return Err(PortError::new(
                ErrorCode::Disconnected,
                "ssh transport закрыт",
            ));
        }
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        let request = Request {
            jsonrpc: "2.0".to_string(),
            id,
            method: method.to_string(),
            scope,
            params,
        };
        let mut line = serde_json::to_string(&request)
            .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?;
        line.push('\n');
        if line.len() > MAX_FRAME_BYTES {
            return Err(PortError::invalid_input("request frame превышает лимит"));
        }
        self.stdin.write_all(line.as_bytes()).await.map_err(|_| {
            self.closed = true;
            PortError::new(ErrorCode::Disconnected, "ssh transport запись не удалась")
        })?;
        self.stdin.flush().await.map_err(|_| {
            self.closed = true;
            PortError::new(ErrorCode::Disconnected, "ssh transport flush не удался")
        })?;
        let response_line = self.read_line().await?;
        if response_line.len() > MAX_FRAME_BYTES {
            self.closed = true;
            return Err(PortError::new(
                ErrorCode::EngineError,
                "ssh frame превышает лимит",
            ));
        }
        let response: WireResponse = serde_json::from_str(&response_line).map_err(|_| {
            // A malformed frame means the stream can no longer be framed
            // reliably; close it instead of parsing the next response as if it
            // belonged to this request.
            self.closed = true;
            PortError::new(
                ErrorCode::EngineError,
                "malformed JSON-RPC ответ ssh transport",
            )
        })?;
        if response.jsonrpc != "2.0" || response.id != id {
            self.closed = true;
            return Err(PortError::new(
                ErrorCode::IncompatibleVersion,
                "ssh transport ответ не соответствует запросу",
            ));
        }
        if let Some(error) = response.error {
            // Application/connector errors are scoped to the adapter call and
            // must not tear down the whole SSH host session.
            return Err(PortError::new(error.code, error.message));
        }
        Ok(response.result.unwrap_or(Value::Null))
    }
}

#[async_trait::async_trait]
impl RemoteChannel for SshChannel {
    async fn call(
        &self,
        method: &str,
        params: Value,
        scope: Option<RequestScope>,
    ) -> Result<Value, PortError> {
        if self.is_closed() {
            return Err(PortError::new(
                ErrorCode::Disconnected,
                "ssh transport закрыт",
            ));
        }
        let mut inner = self.inner.lock().await;
        match tokio::time::timeout(
            self.call_timeout + Duration::from_secs(5),
            inner.call(method, params, scope),
        )
        .await
        {
            Ok(result) => {
                // Only the transport layer (handled inside SshInner::call and
                // SshInner::read_line) invalidates the channel. Connector
                // application errors (ENGINE_ERROR, UNSUPPORTED, NOT_FOUND,
                // etc.) are scoped to one adapter call and leave the host
                // session usable.
                if inner.closed {
                    self.atomic_closed
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                }
                result
            }
            Err(_) => {
                inner.closed = true;
                self.atomic_closed
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                Err(PortError::new(ErrorCode::Timeout, "remote вызов истёк"))
            }
        }
    }

    async fn close(&self) {
        self.atomic_closed
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let mut inner = self.inner.lock().await;
        inner.closed = true;
        drop(inner);
        let child = self.child.lock().expect("ssh child").take();
        if let Some(mut child) = child {
            let _ = child.kill().await;
        }
    }

    fn is_closed(&self) -> bool {
        if self
            .atomic_closed
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return true;
        }
        // Detect an SSH process that exited on its own (network loss, auth
        // failure on a later channel, remote shell exit) before the next RPC
        // times out, so the reconnect supervisor can wake up bounded.
        if let Ok(mut guard) = self.child.try_lock() {
            if let Some(child) = guard.as_mut() {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    self.atomic_closed
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                    return true;
                }
            }
        }
        false
    }
}

/// Result of a launched and initialized remote session.
pub struct RemoteSession {
    pub channel: Arc<dyn RemoteChannel>,
    pub handshake: RemoteHandshake,
}

/// Transport launcher seam (SSH in production, in-process fake in tests).
#[async_trait::async_trait]
pub trait RemoteLauncher: Send + Sync {
    async fn launch(
        &self,
        host: &RemoteHostConfig,
        expected_epoch: Option<u64>,
    ) -> Result<RemoteSession, PortError>;
}

/// Default launcher: pinned OpenSSH child + `initialize` handshake.
#[derive(Debug, Default)]
pub struct SshLauncher;

#[async_trait::async_trait]
impl RemoteLauncher for SshLauncher {
    async fn launch(
        &self,
        host: &RemoteHostConfig,
        expected_epoch: Option<u64>,
    ) -> Result<RemoteSession, PortError> {
        let channel = SshChannel::spawn(host).await?;
        let response = channel
            .call(
                "initialize",
                json!({
                    "protocol_version": R8B_PROTOCOL_VERSION,
                    "expected_journal_epoch": expected_epoch,
                }),
                None,
            )
            .await?;
        let handshake: RemoteHandshake = serde_json::from_value(response).map_err(|_| {
            PortError::new(
                ErrorCode::IdentityMismatch,
                "remote connector handshake невалиден",
            )
        })?;
        handshake.validate()?;
        Ok(RemoteSession { channel, handshake })
    }
}

// ---------------------------------------------------------------------------
// Durable Core-side state
// ---------------------------------------------------------------------------

const STATE_FILE: &str = "r8b-state.json";
const COMMIT_MARKER_FILE: &str = "r8b-state.commit";
const STATE_MARKER_VERSION: &str = "r8b-commit/1";
const DISPATCH_LIMIT: usize = 4096;
const SEEN_EVENT_LIMIT: usize = 512;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StateCommitMarker {
    version: String,
    dispatches: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteContainerAttachment {
    pub host_id: String,
    pub environment_id: EnvironmentId,
    pub runtime: String,
    pub daemon_id: String,
    pub container_id: String,
    pub container_name: String,
    pub image: String,
    pub observed_state: String,
    pub task_id: Option<String>,
    pub lifecycle_untouched: bool,
    pub interrupted: bool,
    pub attached_at: String,
    pub detached_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct StreamCursor {
    pub cursor: u64,
    pub epoch: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DispatchRecord {
    pub dispatch_id: String,
    pub fingerprint: String,
    pub host_id: String,
    pub adapter_id: String,
    pub environment_id: String,
    pub installation_id: String,
    pub engine_id: String,
    pub session_key: String,
    pub request_id: String,
    /// `dispatching`, `completed`, `failed` or `unknown`.
    pub status: String,
    pub result: Option<Value>,
    pub error: Option<RemoteError>,
    /// Exact grant scope captured at claim time. Legacy state without this
    /// field is never allowed to persist a reconciled terminal result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_scope: Option<GrantScope>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
pub(crate) enum DispatchClaim {
    Claimed,
    Duplicate(Box<DispatchRecord>),
    Conflict,
}

struct ReconciledEntry<'a> {
    dispatch_id: &'a str,
    fingerprint: &'a str,
    status: &'a str,
    result: Option<Value>,
    error: Option<RemoteError>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct R8bState {
    #[serde(default)]
    pub version: String,
    /// Connector journal epoch pinned per host.
    #[serde(default)]
    pub epochs: BTreeMap<String, u64>,
    /// Observe-only container attachment records.
    #[serde(default)]
    pub attachments: BTreeMap<String, RemoteContainerAttachment>,
    /// Event cursor/epoch per `host_id|stream`.
    #[serde(default)]
    pub streams: BTreeMap<String, StreamCursor>,
    /// Bounded dedupe of delivered event ids.
    #[serde(default)]
    pub seen_events: Vec<String>,
    /// Durable dispatch metadata (at-most-once reconciliation).
    #[serde(default)]
    pub dispatches: BTreeMap<String, DispatchRecord>,
}

impl R8bState {
    pub fn load(directory: &FsPath) -> Result<Self, PortError> {
        // Агрегированный state_dir уже проверяется Core StateDir::open; здесь
        // дополнительно не даём leaf/каталогу быть симлинком/reparse/non-dir
        // при прямом вызове R8bState/R8bManager.
        let dir_meta = std::fs::symlink_metadata(directory)
            .map_err(|error| state_error(format!("state_dir: {error}")))?;
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
            if dir_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Err(state_error(
                    "state_dir не должен быть reparse point/symlink",
                ));
            }
        }
        if !dir_meta.file_type().is_dir() {
            return Err(state_error(
                "state_dir должен быть каталогом (не symlink/файл)",
            ));
        }
        let marker = read_commit_marker(directory)?;
        let (mut state, state_file_existed) = match read_state_file_optional(directory, STATE_FILE)?
        {
            Some(bytes) => {
                let state = serde_json::from_slice(&bytes).map_err(|error| {
                    PortError::new(
                        ErrorCode::JournalUnavailable,
                        format!("r8b-state.json повреждён: {error}"),
                    )
                })?;
                (state, true)
            }
            None => (
                Self {
                    version: R8B_PROTOCOL_VERSION.to_string(),
                    ..Self::default()
                },
                false,
            ),
        };
        if state.version != R8B_PROTOCOL_VERSION {
            return Err(PortError::new(
                ErrorCode::IncompatibleVersion,
                "r8b-state.json version несовместим",
            ));
        }
        let had_marker = marker.is_some();
        if let Some(marker) = marker {
            // A pending commit marker means the last state rename may not have
            // been durable. Never serve a terminal result for the listed
            // dispatch ids until the connector proves it again.
            if !state_file_existed {
                return Err(state_error(
                    "commit marker существует, но r8b-state.json отсутствует",
                ));
            }
            let now = now_rfc3339();
            for dispatch_id in &marker.dispatches {
                if let Some(record) = state.dispatches.get_mut(dispatch_id) {
                    if matches!(record.status.as_str(), "completed" | "failed") {
                        record.status = "unknown".to_string();
                        record.result = None;
                        record.error = None;
                        record.updated_at = now.clone();
                    }
                }
            }
        }
        // In-flight attachments are not alive across Core restart.
        for attachment in state.attachments.values_mut() {
            if attachment.detached_at.is_none() {
                attachment.interrupted = true;
            }
        }
        state.save(directory)?;
        if had_marker {
            clear_commit_marker(directory)?;
        }
        Ok(state)
    }

    pub fn save(&self, directory: &FsPath) -> Result<(), PortError> {
        let path = directory.join(STATE_FILE);
        let bytes = serde_json::to_vec_pretty(self).map_err(|error| {
            PortError::new(
                ErrorCode::JournalUnavailable,
                format!("r8b-state.json: {error}"),
            )
        })?;
        atomic_write_state(directory, &path, &bytes)
    }

    /// Persists terminal dispatch outcomes with a prepare marker. The marker is
    /// written and directory-fsynced before the state rename and removed only
    /// after the state directory is durable. If the marker removal fails, the
    /// caller treats the outcome as unproven; a later load downgrades the
    /// affected terminal records to `unknown` before using them.
    fn save_terminal(&self, directory: &FsPath, dispatch_ids: &[String]) -> Result<(), PortError> {
        let mut marker_ids = read_commit_marker(directory)?
            .map(|marker| marker.dispatches)
            .unwrap_or_default();
        for dispatch_id in dispatch_ids {
            if !marker_ids.contains(dispatch_id) {
                marker_ids.push(dispatch_id.clone());
            }
        }
        marker_ids.sort();
        marker_ids.dedup();
        write_commit_marker(directory, &marker_ids)?;
        self.save(directory)?;
        clear_commit_marker(directory)
    }
}

static STATE_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn state_error(message: impl std::fmt::Display) -> PortError {
    PortError::new(
        ErrorCode::JournalUnavailable,
        format!("r8b-state.json: {message}"),
    )
}

fn labeled_state_error(label: &str, message: impl std::fmt::Display) -> PortError {
    PortError::new(ErrorCode::JournalUnavailable, format!("{label}: {message}"))
}

fn commit_marker_path(directory: &FsPath) -> PathBuf {
    directory.join(COMMIT_MARKER_FILE)
}

fn read_commit_marker(directory: &FsPath) -> Result<Option<StateCommitMarker>, PortError> {
    match read_state_file_optional(directory, COMMIT_MARKER_FILE)? {
        Some(bytes) => {
            let marker: StateCommitMarker = serde_json::from_slice(&bytes).map_err(|error| {
                labeled_state_error(COMMIT_MARKER_FILE, format!("повреждён: {error}"))
            })?;
            if marker.version != STATE_MARKER_VERSION {
                return Err(labeled_state_error(
                    COMMIT_MARKER_FILE,
                    "version несовместим",
                ));
            }
            Ok(Some(marker))
        }
        None => Ok(None),
    }
}

/// Чтение листового state-файла без следования симлинку; Non-regular/symlink
/// отвергается до чтения. NotFound → None (первый запуск).
fn read_state_file_optional(directory: &FsPath, name: &str) -> Result<Option<Vec<u8>>, PortError> {
    let path = directory.join(name);
    let metadata = match std::fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(labeled_state_error(name, error)),
    };
    if !metadata.file_type().is_file() {
        return Err(labeled_state_error(
            name,
            "должен быть обычным файлом (symlink/спецфайл запрещён)",
        ));
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options
        .open(&path)
        .map_err(|error| labeled_state_error(name, error))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|error| labeled_state_error(name, error))?;
    Ok(Some(bytes))
}

fn write_commit_marker(directory: &FsPath, dispatch_ids: &[String]) -> Result<(), PortError> {
    let marker = StateCommitMarker {
        version: STATE_MARKER_VERSION.to_string(),
        dispatches: dispatch_ids.to_vec(),
    };
    let bytes = serde_json::to_vec(&marker)
        .map_err(|error| labeled_state_error(COMMIT_MARKER_FILE, error))?;
    atomic_write_file(
        directory,
        &commit_marker_path(directory),
        &bytes,
        COMMIT_MARKER_FILE,
        11,
    )
}

fn clear_commit_marker(directory: &FsPath) -> Result<(), PortError> {
    let path = commit_marker_path(directory);
    // Failure to remove the marker leaves the terminal commit unproven, so it
    // must fail closed. Once the unlink succeeds the terminal state written
    // before it is already durable (its own directory fsync completed); a
    // failure to open/sync the directory only affects whether the unlink
    // itself survives a crash, where a resurrected marker conservatively
    // downgrades the record to `unknown` on reload. Therefore directory
    // sync errors after a successful unlink do not turn a durable outcome into
    // an error.
    inject_state_fault(16).map_err(|error| labeled_state_error(COMMIT_MARKER_FILE, error))?;
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(labeled_state_error(COMMIT_MARKER_FILE, error)),
    }
    let _ = inject_state_fault(17);
    #[cfg(unix)]
    {
        if let Ok(directory_file) = std::fs::File::open(directory) {
            let _ = directory_file.sync_all();
        }
    }
    Ok(())
}

/// Writes state via a unique `create_new` temp file, fsyncs the file, atomically
/// renames it, then fsyncs the parent directory. No predictable temp path is
/// ever followed or reused, and every open/write/permission/rename/sync error is
/// propagated. Only the temp file created by this call is removed on failure.
fn atomic_write_state(directory: &FsPath, path: &FsPath, bytes: &[u8]) -> Result<(), PortError> {
    atomic_write_file(directory, path, bytes, STATE_FILE, 1)
}

fn atomic_write_file(
    directory: &FsPath,
    path: &FsPath,
    bytes: &[u8],
    label: &str,
    fault_base: u8,
) -> Result<(), PortError> {
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| labeled_state_error(label, "некорректное имя файла"))?;
    let mut chosen = None;
    for _ in 0..32 {
        let sequence = STATE_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = directory.join(format!(
            ".{file_name}.tmp-{}-{}",
            std::process::id(),
            sequence
        ));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&candidate) {
            Ok(file) => {
                chosen = Some((candidate, file));
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(labeled_state_error(label, error)),
        }
    }
    let Some((temporary, mut file)) = chosen else {
        return Err(labeled_state_error(
            label,
            "не удалось выделить временный файл",
        ));
    };
    let write_result = (|| -> std::io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        inject_state_fault(fault_base)?;
        file.write_all(bytes)?;
        inject_state_fault(fault_base + 1)?;
        file.sync_all()
    })();
    drop(file);
    if let Err(error) = write_result {
        let _ = std::fs::remove_file(&temporary);
        return Err(labeled_state_error(label, error));
    }
    if let Err(error) = inject_state_fault(fault_base + 2) {
        let _ = std::fs::remove_file(&temporary);
        return Err(labeled_state_error(label, error));
    }
    if let Err(error) = std::fs::rename(&temporary, path) {
        let _ = std::fs::remove_file(&temporary);
        return Err(labeled_state_error(label, error));
    }
    // Parent open/sync errors are not ignorable: without the directory fsync
    // the rename may not be durable after a crash.
    if let Err(error) = inject_state_fault(fault_base + 3) {
        return Err(labeled_state_error(label, error));
    }
    #[cfg(unix)]
    {
        let directory_file =
            std::fs::File::open(directory).map_err(|error| labeled_state_error(label, error))?;
        if let Err(error) = inject_state_fault(fault_base + 4) {
            return Err(labeled_state_error(label, error));
        }
        directory_file
            .sync_all()
            .map_err(|error| labeled_state_error(label, error))?;
    }
    Ok(())
}

/// Test-only deterministic fault injection. State writes use points 1..=5
/// (write, file sync, rename, post-rename pre-dir-fsync, pre-dir-sync); marker
/// writes use 11..=15; marker cleanup uses 16 (pre-remove) and 17 (post-unlink
/// dir sync; an error at 17 is intentionally ignored because the terminal
/// state is already durable and a resurrected marker fails conservatively).
fn inject_state_fault(point: u8) -> std::io::Result<()> {
    #[cfg(test)]
    {
        if STATE_FAULT_POINT.with(|cell| cell.get()) == point {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "injected state write fault",
            ));
        }
    }
    let _ = point;
    Ok(())
}

#[cfg(test)]
thread_local! {
    static STATE_FAULT_POINT: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

fn attachment_key(
    host_id: &str,
    environment: &EnvironmentId,
    runtime: RuntimeKind,
    daemon_id: &str,
    container_id: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"r8b-attachment\0");
    for part in [
        host_id,
        environment.as_str(),
        runtime_label(runtime),
        daemon_id,
        container_id,
    ] {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part.as_bytes());
    }
    hex(&hasher.finalize())
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

// ---------------------------------------------------------------------------
// Host manager
// ---------------------------------------------------------------------------

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TestBarrierStage {
    BeforeLifecycleCommit,
    MonitorAfterSnapshot,
    BeforeDispatchRpc,
}

#[cfg(test)]
pub(crate) struct TestBarrier {
    stage: TestBarrierStage,
    reached: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
}

struct HostRuntime {
    status: RemoteHostStatus,
    channel: Option<Arc<dyn RemoteChannel>>,
    journal_epoch: Option<u64>,
    generation: u64,
    inventory: Option<RuntimeInventory>,
    desired_online: bool,
    connect_seq: u64,
    monitor_started: bool,
}

#[derive(Clone)]
struct ChannelBinding {
    generation: u64,
    connect_seq: u64,
    channel: Arc<dyn RemoteChannel>,
}

fn runtime_matches_binding(runtime: &HostRuntime, binding: &ChannelBinding) -> bool {
    runtime.generation == binding.generation
        && runtime.connect_seq == binding.connect_seq
        && runtime
            .channel
            .as_ref()
            .map(|channel| Arc::ptr_eq(channel, &binding.channel))
            == Some(true)
}

fn host_snapshot_matches(current: &RemoteHostConfig, expected: &RemoteHostConfig) -> bool {
    current.id == expected.id
        && current.environment_id == expected.environment_id
        && current.host_os == expected.host_os
        && current.ssh_program == expected.ssh_program
        && current.ssh_config == expected.ssh_config
        && current.known_hosts == expected.known_hosts
        && current.host_key_fingerprint == expected.host_key_fingerprint
        && current.hostname == expected.hostname
        && current.port == expected.port
        && current.user == expected.user
        && current.identity_file == expected.identity_file
        && current.remote_connector == expected.remote_connector
        && current.remote_config == expected.remote_config
        && current.expected_connector_id == expected.expected_connector_id
        && current.auto_connect == expected.auto_connect
        && current.reconnect.enabled == expected.reconnect.enabled
        && current.reconnect.max_attempts == expected.reconnect.max_attempts
        && current.reconnect.base_ms == expected.reconnect.base_ms
        && current.reconnect.max_ms == expected.reconnect.max_ms
        && current.connect_timeout_ms == expected.connect_timeout_ms
}

fn connect_authority_matches(
    config: &R8bConfig,
    hosts: &HashMap<String, HostRuntime>,
    host_id: &str,
    host: &RemoteHostConfig,
    generation: u64,
    seq: u64,
) -> bool {
    config.generation == generation
        && config
            .host(host_id)
            .map(|current| host_snapshot_matches(current, host))
            .unwrap_or(false)
        && hosts
            .get(host_id)
            .map(|runtime| {
                runtime.generation == generation
                    && runtime.connect_seq == seq
                    && runtime.desired_online
            })
            .unwrap_or(false)
}

fn binding_error_locked(
    config: &R8bConfig,
    hosts: &HashMap<String, HostRuntime>,
    host_id: &str,
    binding: &ChannelBinding,
) -> Option<PortError> {
    if config.generation != binding.generation {
        return Some(PortError::permission_required(
            "R8b конфигурация изменилась во время вызова",
        ));
    }
    let Some(runtime) = hosts.get(host_id) else {
        return Some(PortError::new(
            ErrorCode::Disconnected,
            "remote host удалён во время вызова",
        ));
    };
    if !runtime_matches_binding(runtime, binding)
        || !runtime.desired_online
        || runtime.status.state != RemoteHostState::Online
    {
        return Some(PortError::new(
            ErrorCode::Disconnected,
            "канал remote host заменён/закрыт во время вызова",
        ));
    }
    None
}

/// Owns R8b configuration, live host sessions, durable metadata and grants.
pub struct R8bManager {
    config: Mutex<R8bConfig>,
    hosts: Mutex<HashMap<String, HostRuntime>>,
    state: Mutex<R8bState>,
    state_dir: PathBuf,
    launcher: Mutex<Arc<dyn RemoteLauncher>>,
    #[cfg(test)]
    test_barrier: Mutex<Option<Arc<TestBarrier>>>,
}

impl std::fmt::Debug for R8bManager {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("R8bManager")
    }
}

impl R8bManager {
    pub fn new(state_dir: &FsPath) -> Result<Self, PortError> {
        let state = R8bState::load(state_dir)?;
        Ok(Self {
            config: Mutex::new(R8bConfig::default()),
            hosts: Mutex::new(HashMap::new()),
            state: Mutex::new(state),
            state_dir: state_dir.to_path_buf(),
            launcher: Mutex::new(Arc::new(SshLauncher)),
            #[cfg(test)]
            test_barrier: Mutex::new(None),
        })
    }

    #[cfg(test)]
    pub(crate) fn arm_test_barrier(&self, stage: TestBarrierStage) -> Arc<TestBarrier> {
        let barrier = Arc::new(TestBarrier {
            stage,
            reached: Arc::new(tokio::sync::Notify::new()),
            release: Arc::new(tokio::sync::Notify::new()),
        });
        *self.test_barrier.lock().expect("test barrier") = Some(Arc::clone(&barrier));
        barrier
    }

    #[cfg(test)]
    pub(crate) async fn test_barrier_pass(&self, stage: TestBarrierStage) {
        let barrier = {
            let mut guard = self.test_barrier.lock().expect("test barrier");
            match guard.as_ref() {
                Some(barrier) if barrier.stage == stage => guard.take(),
                _ => None,
            }
        };
        if let Some(barrier) = barrier {
            barrier.reached.notify_one();
            barrier.release.notified().await;
        }
    }

    /// Test injection: replace SSH launcher.
    pub fn set_launcher(&self, launcher: Arc<dyn RemoteLauncher>) {
        *self.launcher.lock().expect("launcher") = launcher;
    }

    pub fn config_snapshot(&self) -> R8bConfig {
        self.config.lock().expect("r8b config").clone()
    }

    pub fn config_generation(&self) -> u64 {
        self.config.lock().expect("r8b config").generation
    }

    pub fn host_config(&self, host_id: &str) -> Option<RemoteHostConfig> {
        self.config
            .lock()
            .expect("r8b config")
            .host(host_id)
            .cloned()
    }

    /// Checks that a captured host/config-generation snapshot is still the
    /// current configured authority and that the connect attempt still owns
    /// the runtime slot. Lock order hosts→config matches `set_config`.
    fn connect_allowed(
        &self,
        host_id: &str,
        host: &RemoteHostConfig,
        generation: u64,
        seq: u64,
    ) -> bool {
        let hosts = self.hosts.lock().expect("r8b hosts");
        let config = self.config.lock().expect("r8b config");
        connect_authority_matches(&config, &hosts, host_id, host, generation, seq)
    }

    /// Atomically re-checks authority, pins the journal epoch, persists it and
    /// installs the exact connection under one `state`→`hosts`→`config` lock
    /// order. A stale authority or failed save changes neither the live epoch
    /// nor the runtime/channel.
    #[allow(clippy::too_many_arguments)]
    fn commit_connected_session(
        &self,
        host_id: &str,
        host: &RemoteHostConfig,
        generation: u64,
        seq: u64,
        journal_epoch: u64,
        channel: Arc<dyn RemoteChannel>,
        previous_channel: Option<&Arc<dyn RemoteChannel>>,
    ) -> Result<ChannelBinding, PortError> {
        let mut state = self.state.lock().expect("r8b state");
        let mut hosts = self.hosts.lock().expect("r8b hosts");
        let config = self.config.lock().expect("r8b config");
        let mut allowed =
            connect_authority_matches(&config, &hosts, host_id, host, generation, seq);
        if allowed {
            let runtime = hosts.get(host_id).expect("checked authority");
            allowed = match previous_channel {
                Some(previous) => {
                    runtime.status.state == RemoteHostState::Reconnecting
                        && runtime
                            .channel
                            .as_ref()
                            .map(|current| Arc::ptr_eq(current, previous))
                            == Some(true)
                }
                None => runtime.channel.is_none(),
            };
        }
        if !allowed {
            return Err(PortError::new(
                ErrorCode::Disconnected,
                "connect отменён сменой конфигурации/disconnect",
            ));
        }
        if let Some(pinned) = state.epochs.get(host_id) {
            if *pinned != journal_epoch {
                return Err(PortError::new(
                    ErrorCode::JournalUnavailable,
                    "journal epoch изменился до commit",
                ));
            }
        }
        let previous_epoch = state.epochs.insert(host_id.to_string(), journal_epoch);
        if let Err(error) = state.save(&self.state_dir) {
            match previous_epoch {
                Some(previous) => {
                    state.epochs.insert(host_id.to_string(), previous);
                }
                None => {
                    state.epochs.remove(host_id);
                }
            }
            return Err(error);
        }
        let now = now_rfc3339();
        let runtime = hosts.get_mut(host_id).expect("checked authority");
        runtime.status.state = RemoteHostState::Online;
        runtime.status.last_seen_at = Some(now.clone());
        runtime.status.connected_since = Some(now);
        runtime.status.attempt = 0;
        runtime.status.next_retry_at = None;
        runtime.status.last_error = None;
        runtime.journal_epoch = Some(journal_epoch);
        runtime.channel = Some(Arc::clone(&channel));
        runtime.inventory = None;
        if previous_channel.is_none() {
            runtime.monitor_started = false;
        }
        Ok(ChannelBinding {
            generation,
            connect_seq: seq,
            channel,
        })
    }

    /// Replaces config, drops stale sessions and resets runtime states.
    pub fn set_config(&self, mut config: R8bConfig) {
        let mut hosts = self.hosts.lock().expect("r8b hosts");
        let mut current_config = self.config.lock().expect("r8b config");
        let generation = current_config.generation.wrapping_add(1);
        config.generation = generation;
        // Close channels for hosts whose config changed or disappeared.
        let existing: Vec<(String, Option<Arc<dyn RemoteChannel>>)> = hosts
            .iter_mut()
            .map(|(id, runtime)| {
                let channel = runtime.channel.take();
                runtime.generation = 0;
                (id.clone(), channel)
            })
            .collect();
        *current_config = config.clone();
        hosts.clear();
        for host in &config.hosts {
            hosts.insert(
                host.id.clone(),
                HostRuntime {
                    status: RemoteHostStatus {
                        host_id: host.id.clone(),
                        environment_id: host.environment_id.clone(),
                        state: RemoteHostState::Configured,
                        last_seen_at: None,
                        connected_since: None,
                        attempt: 0,
                        next_retry_at: None,
                        last_error: None,
                    },
                    channel: None,
                    journal_epoch: None,
                    generation,
                    inventory: None,
                    desired_online: false,
                    connect_seq: 0,
                    monitor_started: false,
                },
            );
        }
        drop(current_config);
        drop(hosts);
        for (_, channel) in existing {
            if let Some(channel) = channel {
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    handle.spawn(async move { channel.close().await });
                }
            }
        }
    }

    #[cfg(test)]
    fn persist_state(&self) -> Result<(), PortError> {
        let state = self.state.lock().expect("r8b state");
        state.save(&self.state_dir)
    }

    fn env_grant_scope(environment: &EnvironmentId) -> GrantScope {
        GrantScope {
            environment_id: environment.clone(),
            installation_id: None,
            engine_id: None,
            session_ref: None,
            task_id: None,
        }
    }

    fn check_env_grants_in(
        config: &R8bConfig,
        permissions: &[&str],
        environment: &EnvironmentId,
    ) -> Result<(), PortError> {
        let now = SystemTime::now();
        let scope = Self::env_grant_scope(environment);
        for permission in permissions {
            if config.grants.expiry_for(permission, &scope, now).is_none() {
                return Err(PortError::permission_required(format!(
                    "нет действующего R8b grant {permission} для environment"
                )));
            }
        }
        Ok(())
    }

    fn require_env_grants(
        &self,
        permissions: &[&str],
        environment: &EnvironmentId,
    ) -> Result<u64, PortError> {
        let config = self.config.lock().expect("r8b config");
        Self::check_env_grants_in(&config, permissions, environment)?;
        Ok(config.generation)
    }

    fn require_env_grants_at(
        &self,
        permissions: &[&str],
        environment: &EnvironmentId,
        expected_generation: u64,
    ) -> Result<u64, PortError> {
        let config = self.config.lock().expect("r8b config");
        if config.generation != expected_generation {
            return Err(PortError::permission_required(
                "R8b конфигурация изменилась во время вызова",
            ));
        }
        Self::check_env_grants_in(&config, permissions, environment)?;
        Ok(expected_generation)
    }

    pub fn statuses(&self) -> Vec<RemoteHostStatus> {
        let hosts = self.hosts.lock().expect("r8b hosts");
        let config = self.config.lock().expect("r8b config");
        config
            .hosts
            .iter()
            .filter_map(|host| hosts.get(&host.id).map(|runtime| runtime.status.clone()))
            .collect()
    }

    pub fn status(&self, host_id: &str) -> Option<RemoteHostStatus> {
        self.hosts
            .lock()
            .expect("r8b hosts")
            .get(host_id)
            .map(|runtime| runtime.status.clone())
    }

    pub fn is_online(&self, host_id: &str) -> bool {
        self.status(host_id)
            .map(|status| status.state == RemoteHostState::Online)
            .unwrap_or(false)
    }

    pub fn ensure_online(&self, host_id: &str) -> Result<(), PortError> {
        let Some(status) = self.status(host_id) else {
            return Err(PortError::new(
                ErrorCode::RemoteUnavailable,
                "remote host не сконфигурирован",
            ));
        };
        match status.state {
            RemoteHostState::Online => Ok(()),
            RemoteHostState::IdentityMismatch => Err(PortError::new(
                ErrorCode::IdentityMismatch,
                "remote host identity не совпала",
            )),
            RemoteHostState::AuthFailed => Err(PortError::new(
                ErrorCode::NotAuthenticated,
                "ssh authentication failed",
            )),
            RemoteHostState::Incompatible => Err(PortError::new(
                ErrorCode::IncompatibleVersion,
                "remote connector protocol несовместим",
            )),
            _ => Err(PortError::new(
                ErrorCode::RemoteUnavailable,
                "remote host не online",
            )),
        }
    }

    /// Explicit operator connect. Reconnect failures are handled internally.
    pub async fn connect(self: &Arc<Self>, host_id: &str) -> Result<RemoteHostStatus, PortError> {
        // Capture host and config generation under one authority lock so a
        // concurrent set_config can never pair an old host with a new
        // generation. Runtime mutation happens under the same hosts→config
        // lock order used by set_config.
        let (host, generation, seq) = {
            let mut hosts = self.hosts.lock().expect("r8b hosts");
            let config = self.config.lock().expect("r8b config");
            let host = config.host(host_id).cloned().ok_or_else(|| {
                PortError::new(ErrorCode::NotFound, "remote host не сконфигурирован")
            })?;
            let generation = config.generation;
            let runtime = hosts.get_mut(host_id).ok_or_else(|| {
                PortError::new(ErrorCode::NotFound, "remote host не сконфигурирован")
            })?;
            if runtime.generation != generation {
                return Err(PortError::permission_required(
                    "remote host runtime устарел относительно конфигурации",
                ));
            }
            runtime.desired_online = true;
            runtime.connect_seq = runtime.connect_seq.wrapping_add(1);
            runtime.status.state = RemoteHostState::Connecting;
            runtime.status.last_error = None;
            runtime.status.attempt = 0;
            runtime.status.next_retry_at = None;
            runtime.channel = None;
            runtime.inventory = None;
            (host, generation, runtime.connect_seq)
        };
        let expected_epoch = self
            .state
            .lock()
            .expect("r8b state")
            .epochs
            .get(host_id)
            .copied();
        let launcher = Arc::clone(&*self.launcher.lock().expect("launcher"));
        let outcome = self.launch_bounded(&launcher, &host, expected_epoch).await;
        let session = match outcome {
            Ok(session) => session,
            Err(error) => {
                let state = classify_connect_error(&error);
                let failure = RemoteError {
                    code: error.code,
                    message: sanitize_error(error.code),
                };
                let mut hosts = self.hosts.lock().expect("r8b hosts");
                if let Some(runtime) = hosts.get_mut(host_id) {
                    if runtime.connect_seq == seq && runtime.generation == generation {
                        runtime.status.state = state;
                        runtime.status.last_error = Some(failure);
                    }
                }
                return Err(error);
            }
        };
        // Do not install a session that raced with config change or disconnect.
        if !self.connect_allowed(host_id, &host, generation, seq) {
            session.channel.close().await;
            return Err(PortError::new(
                ErrorCode::Disconnected,
                "connect отменён сменой конфигурации/disconnect",
            ));
        }
        {
            let mut hosts = self.hosts.lock().expect("r8b hosts");
            if let Some(runtime) = hosts.get_mut(host_id) {
                if runtime.generation == generation && runtime.connect_seq == seq {
                    runtime.status.state = RemoteHostState::Authenticating;
                }
            }
        }
        if let Err(error) = validate_handshake(&host, &session.handshake, expected_epoch) {
            session.channel.close().await;
            let failure_state = classify_connect_error(&error);
            let mut hosts = self.hosts.lock().expect("r8b hosts");
            if let Some(runtime) = hosts.get_mut(host_id) {
                if runtime.generation == generation && runtime.connect_seq == seq {
                    runtime.status.state = failure_state;
                    runtime.status.last_error = Some(RemoteError {
                        code: error.code,
                        message: sanitize_error(error.code),
                    });
                }
            }
            return Err(error);
        }
        let epoch = session.handshake.journal_epoch;
        if !self.connect_allowed(host_id, &host, generation, seq) {
            session.channel.close().await;
            return Err(PortError::new(
                ErrorCode::Disconnected,
                "connect отменён сменой конфигурации/disconnect",
            ));
        }
        #[cfg(test)]
        self.test_barrier_pass(TestBarrierStage::BeforeLifecycleCommit)
            .await;
        let binding = match self.commit_connected_session(
            host_id,
            &host,
            generation,
            seq,
            epoch,
            Arc::clone(&session.channel),
            None,
        ) {
            Ok(binding) => binding,
            Err(error) => {
                session.channel.close().await;
                return Err(error);
            }
        };
        self.run_post_connect(host_id, &host, &binding, 0).await;
        self.bound_status(host_id, &binding)
    }

    /// Bounds a single launcher call (including the connector handshake so a
    /// hung transport cannot occupy a worker indefinitely). A timeout is a
    /// retryable transport failure like any other per-host attempt.
    async fn launch_bounded(
        &self,
        launcher: &Arc<dyn RemoteLauncher>,
        host: &RemoteHostConfig,
        expected_epoch: Option<u64>,
    ) -> Result<RemoteSession, PortError> {
        let limit = Duration::from_millis(host.connect_timeout_ms.saturating_add(2_000).max(1_000));
        match tokio::time::timeout(limit, launcher.launch(host, expected_epoch)).await {
            Ok(result) => result,
            Err(_) => Err(PortError::new(ErrorCode::Timeout, "remote connect истёк")),
        }
    }

    /// Best-effort post-connect helpers for one exact captured binding. A helper
    /// never retargets a replaced/removed host and the final status is only
    /// returned while that same binding still owns the runtime.
    async fn run_post_connect(
        self: &Arc<Self>,
        host_id: &str,
        host: &RemoteHostConfig,
        binding: &ChannelBinding,
        attempt: u32,
    ) {
        // Best-effort re-subscribe of persisted streams; Core keeps its own
        // confirmed cursor and resumes polling from it.
        let _ = self.resubscribe_streams(host_id, binding).await;
        // Reconcile unresolved dispatches read-only; never resend.
        let _ = self
            .reconcile_dispatches_with_binding(host_id, binding)
            .await;
        // Bounded initial read-only inventory refresh. A transport failure
        // here marks the host Reconnecting; when this was a reconnect attempt,
        // that attempt must consume the per-host retry budget instead of
        // resetting the counter to zero forever.
        let _ = self
            .refresh_inventory_with_binding(host_id, host, binding, Some(binding.generation))
            .await;
        self.restore_reconnect_attempt(host_id, binding, attempt);
        self.spawn_monitor(host_id, binding.generation, binding.connect_seq);
    }

    /// Preserves the retry counter when a reconnect launched successfully but
    /// post-connect readiness (inventory/subscribe/reconcile) immediately hit a
    /// transport failure and moved the host back to Reconnecting.
    fn restore_reconnect_attempt(&self, host_id: &str, binding: &ChannelBinding, attempt: u32) {
        if attempt == 0 {
            return;
        }
        let mut hosts = self.hosts.lock().expect("r8b hosts");
        let Some(runtime) = hosts.get_mut(host_id) else {
            return;
        };
        if runtime_matches_binding(runtime, binding)
            && runtime.desired_online
            && runtime.status.state == RemoteHostState::Reconnecting
        {
            runtime.status.attempt = runtime.status.attempt.max(attempt);
        }
    }

    fn bound_status(
        &self,
        host_id: &str,
        binding: &ChannelBinding,
    ) -> Result<RemoteHostStatus, PortError> {
        let hosts = self.hosts.lock().expect("r8b hosts");
        let config = self.config.lock().expect("r8b config");
        let runtime = hosts.get(host_id).ok_or_else(|| {
            PortError::new(
                ErrorCode::Disconnected,
                "remote host удалён/заменён до завершения connect",
            )
        })?;
        if config.generation != binding.generation
            || !runtime_matches_binding(runtime, binding)
            || !runtime.desired_online
            || runtime.status.state != RemoteHostState::Online
        {
            return Err(PortError::new(
                ErrorCode::Disconnected,
                "remote host заменён/удалён до завершения connect",
            ));
        }
        Ok(runtime.status.clone())
    }

    pub async fn disconnect(
        self: &Arc<Self>,
        host_id: &str,
    ) -> Result<RemoteHostStatus, PortError> {
        let (channel, generation, seq, offline_status) = {
            let mut hosts = self.hosts.lock().expect("r8b hosts");
            let runtime = hosts.get_mut(host_id).ok_or_else(|| {
                PortError::new(ErrorCode::NotFound, "remote host не сконфигурирован")
            })?;
            runtime.desired_online = false;
            runtime.connect_seq = runtime.connect_seq.wrapping_add(1);
            runtime.status.state = RemoteHostState::Offline;
            runtime.status.connected_since = None;
            runtime.status.attempt = 0;
            runtime.status.next_retry_at = None;
            runtime.inventory = None;
            let offline_status = runtime.status.clone();
            (
                runtime.channel.take(),
                runtime.generation,
                runtime.connect_seq,
                offline_status,
            )
        };
        if let Some(channel) = channel {
            channel.close().await;
        }
        // The host may be removed, replaced or explicitly reconnected while
        // the captured channel closes. Never resolve status by host_id after
        // the await or return a replacement/new connection's status. Lock
        // order hosts→config matches set_config/connect_allowed.
        let hosts = self.hosts.lock().expect("r8b hosts");
        let config = self.config.lock().expect("r8b config");
        let still_offline = config.generation == generation
            && config.host(host_id).is_some()
            && hosts
                .get(host_id)
                .map(|runtime| {
                    runtime.generation == generation
                        && runtime.connect_seq == seq
                        && !runtime.desired_online
                        && runtime.status.state == RemoteHostState::Offline
                })
                .unwrap_or(false);
        if !still_offline {
            return Err(PortError::new(
                ErrorCode::Disconnected,
                "remote host удалён, заменён или переподключён во время disconnect",
            ));
        }
        Ok(offline_status)
    }

    pub async fn auto_connect(self: &Arc<Self>) {
        let hosts: Vec<(String, bool)> = {
            let config = self.config.lock().expect("r8b config");
            config
                .hosts
                .iter()
                .map(|host| (host.id.clone(), host.auto_connect))
                .collect()
        };
        for (host_id, auto) in hosts {
            if auto {
                let _ = self.connect(&host_id).await;
            }
        }
    }

    fn current_channel_binding(&self, host_id: &str) -> Result<ChannelBinding, PortError> {
        let hosts = self.hosts.lock().expect("r8b hosts");
        let runtime = hosts.get(host_id).ok_or_else(|| {
            PortError::new(
                ErrorCode::RemoteUnavailable,
                "remote host не сконфигурирован",
            )
        })?;
        if !runtime.desired_online || runtime.status.state != RemoteHostState::Online {
            return Err(PortError::new(
                ErrorCode::RemoteUnavailable,
                "remote host не online",
            ));
        }
        let channel = runtime
            .channel
            .clone()
            .ok_or_else(|| PortError::new(ErrorCode::RemoteUnavailable, "remote host не online"))?;
        let generation = self.config.lock().expect("r8b config").generation;
        if runtime.generation != generation {
            return Err(PortError::permission_required(
                "R8b сессия устарела после смены конфигурации",
            ));
        }
        Ok(ChannelBinding {
            generation,
            connect_seq: runtime.connect_seq,
            channel,
        })
    }

    fn binding_error(&self, host_id: &str, binding: &ChannelBinding) -> Option<PortError> {
        let hosts = self.hosts.lock().expect("r8b hosts");
        let config = self.config.lock().expect("r8b config");
        binding_error_locked(&config, &hosts, host_id, binding)
    }

    /// Checks that the captured host snapshot, exact binding and desired-online
    /// state still own the runtime before a lifecycle step. Does not require
    /// `Online`, because reconnect prechecks start from `Reconnecting`.
    fn lifecycle_error(
        &self,
        host_id: &str,
        host: &RemoteHostConfig,
        binding: &ChannelBinding,
    ) -> Option<PortError> {
        let hosts = self.hosts.lock().expect("r8b hosts");
        let config = self.config.lock().expect("r8b config");
        if config.generation != binding.generation
            || config
                .host(host_id)
                .map(|current| host_snapshot_matches(current, host))
                != Some(true)
        {
            return Some(PortError::permission_required(
                "R8b конфигурация изменилась во время lifecycle",
            ));
        }
        let Some(runtime) = hosts.get(host_id) else {
            return Some(PortError::new(
                ErrorCode::Disconnected,
                "remote host удалён во время lifecycle",
            ));
        };
        if !runtime_matches_binding(runtime, binding) || !runtime.desired_online {
            return Some(PortError::new(
                ErrorCode::Disconnected,
                "канал remote host заменён/закрыт во время lifecycle",
            ));
        }
        None
    }

    async fn call_on_binding(
        &self,
        host_id: &str,
        binding: &ChannelBinding,
        method: &str,
        params: Value,
        scope: Option<RequestScope>,
    ) -> Result<Value, PortError> {
        self.call_on_binding_checked(host_id, binding, method, params, scope, None)
            .await
    }

    /// RPC на exact binding с опциональной финальной проверкой R8b grant под
    /// теми же `hosts`/`config` блокировками, что и generation/binding fence.
    /// Блокировки отпускаются до `channel.call(...).await`; между проверкой и
    /// фактическим RPC нет await-точки.
    async fn call_on_binding_checked(
        &self,
        host_id: &str,
        binding: &ChannelBinding,
        method: &str,
        params: Value,
        scope: Option<RequestScope>,
        grant_scope: Option<&GrantScope>,
    ) -> Result<Value, PortError> {
        {
            let hosts = self.hosts.lock().expect("r8b hosts");
            let config = self.config.lock().expect("r8b config");
            if let Some(error) = binding_error_locked(&config, &hosts, host_id, binding) {
                return Err(error);
            }
            if let Some(grant_scope) = grant_scope {
                if config.generation != binding.generation
                    || config
                        .grants
                        .expiry_for("session.send", grant_scope, SystemTime::now())
                        .is_none()
                {
                    return Err(PortError::permission_required(
                        "R8b grant session.send истёк/отозван до отправки dispatch",
                    ));
                }
            }
        }
        let result = binding.channel.call(method, params, scope).await;
        if let Some(binding_error) = self.binding_error(host_id, binding) {
            return Err(binding_error);
        }
        if let Err(error) = &result {
            if matches!(
                error.code,
                ErrorCode::Disconnected | ErrorCode::RemoteUnavailable | ErrorCode::Timeout
            ) || binding.channel.is_closed()
            {
                self.mark_reconnecting(host_id, binding, Some(error));
            }
        }
        result
    }

    async fn channel_call_expected(
        &self,
        host_id: &str,
        expected_generation: u64,
        method: &str,
        params: Value,
        scope: Option<RequestScope>,
    ) -> Result<Value, PortError> {
        let binding = self.current_channel_binding(host_id)?;
        if binding.generation != expected_generation {
            return Err(PortError::permission_required(
                "R8b конфигурация изменилась во время вызова",
            ));
        }
        self.call_on_binding(host_id, &binding, method, params, scope)
            .await
    }

    /// Synchronously marks an online host as reconnecting. Only the exact
    /// captured binding can transition the slot, and observe attachments are
    /// touched only after re-checking that same binding under
    /// `state`→`hosts`→`config`. The per-host monitor task drives bounded
    /// backoff, keeping async future types acyclic across the reconnect path.
    fn mark_reconnecting(
        &self,
        host_id: &str,
        binding: &ChannelBinding,
        failure: Option<&PortError>,
    ) {
        let mut hosts = self.hosts.lock().expect("r8b hosts");
        let Some(runtime) = hosts.get_mut(host_id) else {
            return;
        };
        if !runtime_matches_binding(runtime, binding)
            || !runtime.desired_online
            || runtime.status.state != RemoteHostState::Online
        {
            return;
        }
        let code = failure
            .map(|error| error.code)
            .unwrap_or(ErrorCode::RemoteUnavailable);
        runtime.status.state = RemoteHostState::Reconnecting;
        runtime.status.connected_since = None;
        runtime.status.last_error = Some(RemoteError {
            code,
            message: sanitize_error(code),
        });
        runtime.inventory = None;
        runtime.status.attempt = 0;
        drop(hosts);
        // In-flight observe attachments become interrupted on session loss.
        let mut state = self.state.lock().expect("r8b state");
        let hosts = self.hosts.lock().expect("r8b hosts");
        let config = self.config.lock().expect("r8b config");
        if config.generation != binding.generation
            || config.host(host_id).is_none()
            || !hosts
                .get(host_id)
                .map(|runtime| {
                    runtime_matches_binding(runtime, binding)
                        && runtime.desired_online
                        && runtime.status.state == RemoteHostState::Reconnecting
                })
                .unwrap_or(false)
        {
            return;
        }
        let backup = state.attachments.clone();
        let mut changed = false;
        for attachment in state.attachments.values_mut() {
            if attachment.host_id == host_id
                && attachment.detached_at.is_none()
                && !attachment.interrupted
            {
                attachment.interrupted = true;
                changed = true;
            }
        }
        if changed && state.save(&self.state_dir).is_err() {
            state.attachments = backup;
        }
    }

    async fn reconnect_once(
        self: &Arc<Self>,
        host_id: &str,
        host: &RemoteHostConfig,
        binding: &ChannelBinding,
        attempt: u32,
    ) -> Result<ChannelBinding, PortError> {
        if let Some(error) = self.lifecycle_error(host_id, host, binding) {
            return Err(error);
        }
        let expected_epoch = self
            .state
            .lock()
            .expect("r8b state")
            .epochs
            .get(host_id)
            .copied();
        let launcher = Arc::clone(&*self.launcher.lock().expect("launcher"));
        let session = self.launch_bounded(&launcher, host, expected_epoch).await?;
        if let Err(error) = validate_handshake(host, &session.handshake, expected_epoch) {
            session.channel.close().await;
            return Err(error);
        }
        #[cfg(test)]
        self.test_barrier_pass(TestBarrierStage::BeforeLifecycleCommit)
            .await;
        let new_binding = match self.commit_connected_session(
            host_id,
            host,
            binding.generation,
            binding.connect_seq,
            session.handshake.journal_epoch,
            Arc::clone(&session.channel),
            Some(&binding.channel),
        ) {
            Ok(binding) => binding,
            Err(error) => {
                session.channel.close().await;
                return Err(error);
            }
        };
        self.run_post_connect(host_id, host, &new_binding, attempt)
            .await;
        Ok(new_binding)
    }

    /// Re-registers persisted event streams after connect/reconnect without
    /// overwriting Core's confirmed cursor: the connector subscribe response
    /// reports its latest cursor, while replay must continue after the last
    /// cursor Core actually delivered. All calls stay pinned to the captured
    /// binding and never retarget a replaced host.
    async fn resubscribe_streams(
        self: &Arc<Self>,
        host_id: &str,
        binding: &ChannelBinding,
    ) -> Result<(), PortError> {
        let prefix = format!("{host_id}|");
        let streams: Vec<String> = self
            .state
            .lock()
            .expect("r8b state")
            .streams
            .keys()
            .filter_map(|key| key.strip_prefix(&prefix).map(ToString::to_string))
            .collect();
        for stream in streams {
            let value = self
                .call_on_binding(
                    host_id,
                    binding,
                    "events.subscribe",
                    json!({"stream": stream}),
                    None,
                )
                .await?;
            let epoch = value
                .get("journal_epoch")
                .and_then(Value::as_u64)
                .unwrap_or_default();
            self.verify_epoch(host_id, epoch)?;
        }
        Ok(())
    }

    fn spawn_monitor(self: &Arc<Self>, host_id: &str, generation: u64, seq: u64) {
        let (host, binding) = {
            let mut hosts = self.hosts.lock().expect("r8b hosts");
            let config = self.config.lock().expect("r8b config");
            if config.generation != generation {
                return;
            }
            let Some(host) = config.host(host_id).cloned() else {
                return;
            };
            let Some(runtime) = hosts.get_mut(host_id) else {
                return;
            };
            if runtime.generation != generation
                || runtime.connect_seq != seq
                || !runtime.desired_online
                || runtime.monitor_started
                || !matches!(
                    runtime.status.state,
                    RemoteHostState::Online | RemoteHostState::Reconnecting
                )
            {
                return;
            }
            let Some(channel) = runtime.channel.clone() else {
                return;
            };
            runtime.monitor_started = true;
            (
                host,
                ChannelBinding {
                    generation,
                    connect_seq: seq,
                    channel,
                },
            )
        };
        let weak = Arc::downgrade(self);
        let host_id = host_id.to_string();
        tokio::spawn(async move {
            let mut binding = binding;
            loop {
                tokio::time::sleep(Duration::from_millis(100)).await;
                let Some(manager) = weak.upgrade() else {
                    return;
                };
                let snapshot = {
                    let hosts = manager.hosts.lock().expect("r8b hosts");
                    let Some(runtime) = hosts.get(&host_id) else {
                        return;
                    };
                    if !runtime_matches_binding(runtime, &binding) || !runtime.desired_online {
                        return;
                    }
                    (
                        runtime.status.state,
                        runtime.status.attempt,
                        binding.channel.is_closed(),
                    )
                };
                let (state, attempt, closed) = snapshot;
                #[cfg(test)]
                manager
                    .test_barrier_pass(TestBarrierStage::MonitorAfterSnapshot)
                    .await;
                match state {
                    RemoteHostState::Online => {
                        if closed {
                            manager.mark_reconnecting(&host_id, &binding, None);
                        }
                    }
                    RemoteHostState::Reconnecting => {
                        if !host.reconnect.enabled {
                            let mut hosts = manager.hosts.lock().expect("r8b hosts");
                            if let Some(runtime) = hosts.get_mut(&host_id) {
                                if runtime_matches_binding(runtime, &binding)
                                    && runtime.desired_online
                                    && runtime.status.state == RemoteHostState::Reconnecting
                                {
                                    runtime.status.state = RemoteHostState::Offline;
                                    runtime.status.next_retry_at = None;
                                }
                            }
                            return;
                        }
                        if attempt >= host.reconnect.max_attempts {
                            let mut hosts = manager.hosts.lock().expect("r8b hosts");
                            if let Some(runtime) = hosts.get_mut(&host_id) {
                                if runtime_matches_binding(runtime, &binding)
                                    && runtime.desired_online
                                    && runtime.status.state == RemoteHostState::Reconnecting
                                {
                                    runtime.status.state = RemoteHostState::Offline;
                                    runtime.status.next_retry_at = None;
                                }
                            }
                            return;
                        }
                        let next_attempt = attempt + 1;
                        let delay = host
                            .reconnect
                            .base_ms
                            .saturating_mul(1u64 << (next_attempt - 1).min(20))
                            .min(host.reconnect.max_ms);
                        {
                            let mut hosts = manager.hosts.lock().expect("r8b hosts");
                            let Some(runtime) = hosts.get_mut(&host_id) else {
                                return;
                            };
                            if !runtime_matches_binding(runtime, &binding)
                                || !runtime.desired_online
                                || runtime.status.state != RemoteHostState::Reconnecting
                            {
                                return;
                            }
                            runtime.status.attempt = next_attempt;
                            runtime.status.next_retry_at = Some(rfc3339_after(delay));
                        }
                        tokio::time::sleep(Duration::from_millis(delay)).await;
                        let still_wanted = {
                            let hosts = manager.hosts.lock().expect("r8b hosts");
                            hosts
                                .get(&host_id)
                                .map(|runtime| {
                                    runtime_matches_binding(runtime, &binding)
                                        && runtime.desired_online
                                        && runtime.status.state == RemoteHostState::Reconnecting
                                })
                                .unwrap_or(false)
                        };
                        if !still_wanted {
                            return;
                        }
                        match manager
                            .reconnect_once(&host_id, &host, &binding, next_attempt)
                            .await
                        {
                            Ok(new_binding) => {
                                binding = new_binding;
                            }
                            Err(error) if !retryable(&error) => {
                                let mut hosts = manager.hosts.lock().expect("r8b hosts");
                                if let Some(runtime) = hosts.get_mut(&host_id) {
                                    if runtime_matches_binding(runtime, &binding)
                                        && runtime.desired_online
                                        && runtime.status.state == RemoteHostState::Reconnecting
                                    {
                                        runtime.status.state = classify_connect_error(&error);
                                        runtime.status.last_error = Some(RemoteError {
                                            code: error.code,
                                            message: sanitize_error(error.code),
                                        });
                                        runtime.status.next_retry_at = None;
                                    }
                                }
                                return;
                            }
                            Err(error) => {
                                let mut hosts = manager.hosts.lock().expect("r8b hosts");
                                if let Some(runtime) = hosts.get_mut(&host_id) {
                                    if runtime_matches_binding(runtime, &binding)
                                        && runtime.desired_online
                                        && runtime.status.state == RemoteHostState::Reconnecting
                                    {
                                        runtime.status.last_error = Some(RemoteError {
                                            code: error.code,
                                            message: sanitize_error(error.code),
                                        });
                                        runtime.status.next_retry_at = None;
                                    }
                                }
                            }
                        }
                    }
                    _ => return,
                }
            }
        });
    }

    pub async fn refresh_inventory(
        self: &Arc<Self>,
        host_id: &str,
    ) -> Result<RuntimeInventory, PortError> {
        self.refresh_inventory_at(host_id, None).await
    }

    async fn refresh_inventory_at(
        self: &Arc<Self>,
        host_id: &str,
        expected_generation: Option<u64>,
    ) -> Result<RuntimeInventory, PortError> {
        let host = self
            .host_config(host_id)
            .ok_or_else(|| PortError::new(ErrorCode::NotFound, "remote host не сконфигурирован"))?;
        let generation = match expected_generation {
            Some(generation) => self.require_env_grants_at(
                &["remote.inventory.read"],
                &host.environment_id,
                generation,
            )?,
            None => self.require_env_grants(&["remote.inventory.read"], &host.environment_id)?,
        };
        let binding = self.current_channel_binding(host_id)?;
        if binding.generation != generation {
            return Err(PortError::permission_required(
                "R8b конфигурация изменилась до refresh inventory",
            ));
        }
        self.refresh_inventory_with_binding(host_id, &host, &binding, Some(generation))
            .await
    }

    async fn refresh_inventory_with_binding(
        self: &Arc<Self>,
        host_id: &str,
        host: &RemoteHostConfig,
        binding: &ChannelBinding,
        expected_generation: Option<u64>,
    ) -> Result<RuntimeInventory, PortError> {
        let generation = match expected_generation {
            Some(generation) => self.require_env_grants_at(
                &["remote.inventory.read"],
                &host.environment_id,
                generation,
            )?,
            None => self.require_env_grants(&["remote.inventory.read"], &host.environment_id)?,
        };
        if binding.generation != generation {
            return Err(PortError::permission_required(
                "R8b конфигурация изменилась до refresh inventory",
            ));
        }
        let value = self
            .call_on_binding(host_id, binding, "runtime.inventory", json!({}), None)
            .await?;
        // Re-check authorization/generation/binding before parsing or exposing
        // any part of the peer response.
        self.require_env_grants_at(&["remote.inventory.read"], &host.environment_id, generation)?;
        if let Some(error) = self.binding_error(host_id, binding) {
            return Err(error);
        }
        let inventory: RuntimeInventory =
            serde_json::from_value(value.get("inventory").cloned().unwrap_or(Value::Null))
                .map_err(|_| {
                    PortError::new(ErrorCode::NotVerified, "remote inventory shape невалиден")
                })?;
        validate_remote_inventory(host, &inventory)?;
        self.invalidate_stale_attachments(
            host_id,
            &host.environment_id,
            &inventory,
            generation,
            binding,
        )?;
        self.require_env_grants_at(&["remote.inventory.read"], &host.environment_id, generation)?;
        if let Some(error) = self.binding_error(host_id, binding) {
            return Err(error);
        }
        let mut hosts = self.hosts.lock().expect("r8b hosts");
        let runtime = hosts.get_mut(host_id).ok_or_else(|| {
            PortError::new(
                ErrorCode::RemoteUnavailable,
                "remote host удалён во время refresh",
            )
        })?;
        if !runtime_matches_binding(runtime, binding)
            || !runtime.desired_online
            || runtime.status.state != RemoteHostState::Online
        {
            return Err(PortError::new(
                ErrorCode::Disconnected,
                "канал/сессия remote host изменились во время refresh inventory",
            ));
        }
        runtime.inventory = Some(inventory.clone());
        runtime.status.last_seen_at = Some(now_rfc3339());
        Ok(inventory)
    }

    /// Marks observe attachments interrupted when a fresh inventory no longer
    /// proves the recorded daemon/container identity. Persists durably before
    /// returning; a failed save rolls back the in-memory change. The mutation
    /// is re-authorized against the captured binding under
    /// `state`→`hosts`→`config` so a replaced host is never touched.
    fn invalidate_stale_attachments(
        &self,
        host_id: &str,
        environment: &EnvironmentId,
        inventory: &RuntimeInventory,
        generation: u64,
        binding: &ChannelBinding,
    ) -> Result<(), PortError> {
        let mut state = self.state.lock().expect("r8b state");
        let hosts = self.hosts.lock().expect("r8b hosts");
        let config = self.config.lock().expect("r8b config");
        if config.generation != generation
            || config.host(host_id).is_none()
            || !hosts
                .get(host_id)
                .map(|runtime| {
                    runtime_matches_binding(runtime, binding)
                        && runtime.desired_online
                        && runtime.status.state == RemoteHostState::Online
                })
                .unwrap_or(false)
        {
            return Err(PortError::new(
                ErrorCode::Disconnected,
                "канал/сессия remote host изменились во время refresh inventory",
            ));
        }
        let mut changed = false;
        for attachment in state.attachments.values_mut() {
            if attachment.host_id != host_id
                || &attachment.environment_id != environment
                || attachment.detached_at.is_some()
                || attachment.interrupted
            {
                continue;
            }
            let Ok(kind) = parse_runtime_kind(&attachment.runtime) else {
                attachment.interrupted = true;
                changed = true;
                continue;
            };
            let prefix = format!("local:{}:", runtime_label(kind));
            let expected_endpoint = format!("{prefix}{}", attachment.daemon_id);
            let daemon_present = inventory.runtimes.iter().any(|runtime| {
                runtime.kind == kind
                    && runtime.environment_id == *environment
                    && runtime.endpoint == expected_endpoint
            });
            let container_present = inventory.containers.iter().any(|container| {
                container.runtime_kind == kind
                    && container.id == attachment.container_id
                    && container.endpoint == expected_endpoint
            });
            if !daemon_present || !container_present {
                attachment.interrupted = true;
                changed = true;
            }
        }
        if changed {
            let backup = state.attachments.clone();
            if let Err(error) = state.save(&self.state_dir) {
                state.attachments = backup;
                return Err(error);
            }
        }
        Ok(())
    }

    pub async fn inventory(self: &Arc<Self>, host_id: &str) -> Result<RuntimeInventory, PortError> {
        let host = self
            .host_config(host_id)
            .ok_or_else(|| PortError::new(ErrorCode::NotFound, "remote host не сконфигурирован"))?;
        let generation =
            self.require_env_grants(&["remote.inventory.read"], &host.environment_id)?;
        let binding = self.current_channel_binding(host_id)?;
        if binding.generation != generation {
            return Err(PortError::permission_required(
                "R8b конфигурация изменилась до чтения inventory",
            ));
        }
        let cached = {
            let hosts = self.hosts.lock().expect("r8b hosts");
            let runtime = hosts.get(host_id).ok_or_else(|| {
                PortError::new(
                    ErrorCode::RemoteUnavailable,
                    "remote host не сконфигурирован",
                )
            })?;
            if runtime.generation != generation
                || runtime.connect_seq != binding.connect_seq
                || !runtime.desired_online
                || runtime.status.state != RemoteHostState::Online
                || runtime
                    .channel
                    .as_ref()
                    .map(|channel| Arc::ptr_eq(channel, &binding.channel))
                    != Some(true)
            {
                return Err(PortError::new(
                    ErrorCode::Disconnected,
                    "канал/сессия remote host изменились",
                ));
            }
            runtime.inventory.clone()
        };
        match cached {
            Some(inventory) => {
                self.require_env_grants_at(
                    &["remote.inventory.read"],
                    &host.environment_id,
                    generation,
                )?;
                if let Some(error) = self.binding_error(host_id, &binding) {
                    return Err(error);
                }
                Ok(inventory)
            }
            None => self.refresh_inventory_at(host_id, Some(generation)).await,
        }
    }

    /// Awaits a connector call and re-checks config generation before state
    /// mutation (revocation = config + restart or in-process set_config).
    pub async fn guarded_call(
        self: &Arc<Self>,
        host_id: &str,
        expected_generation: u64,
        method: &str,
        params: Value,
        scope: Option<RequestScope>,
    ) -> Result<Value, PortError> {
        self.channel_call_expected(host_id, expected_generation, method, params, scope)
            .await
    }

    /// Dispatch RPC: та же generation/binding проверка, плюс финальная
    /// проверка `session.send` grant/expiry немедленно перед channel RPC.
    pub async fn guarded_dispatch_call(
        self: &Arc<Self>,
        host_id: &str,
        expected_generation: u64,
        method: &str,
        params: Value,
        scope: Option<RequestScope>,
        grant_scope: &GrantScope,
    ) -> Result<Value, PortError> {
        let binding = self.current_channel_binding(host_id)?;
        if binding.generation != expected_generation {
            return Err(PortError::permission_required(
                "R8b конфигурация изменилась во время вызова",
            ));
        }
        self.call_on_binding_checked(host_id, &binding, method, params, scope, Some(grant_scope))
            .await
    }

    #[cfg(test)]
    async fn reconcile_dispatches(self: &Arc<Self>, host_id: &str) {
        let Ok(binding) = self.current_channel_binding(host_id) else {
            return;
        };
        self.reconcile_dispatches_with_binding(host_id, &binding)
            .await;
    }

    async fn reconcile_dispatches_with_binding(
        self: &Arc<Self>,
        host_id: &str,
        binding: &ChannelBinding,
    ) {
        let pending: Vec<DispatchRecord> = {
            let state = self.state.lock().expect("r8b state");
            state
                .dispatches
                .values()
                .filter(|record| {
                    record.host_id == host_id
                        && matches!(record.status.as_str(), "dispatching" | "unknown")
                })
                .cloned()
                .collect()
        };
        for expected in pending {
            // Legacy claims without a captured grant scope cannot be safely
            // reconciled against current authority.
            if expected.grant_scope.is_none() {
                continue;
            }
            let result = self
                .call_on_binding(
                    host_id,
                    binding,
                    "adapter.dispatch_status",
                    json!({
                        "adapter_id": expected.adapter_id,
                        "dispatch_id": expected.dispatch_id,
                    }),
                    None,
                )
                .await;
            let Ok(value) = result else {
                continue;
            };
            let Some(entry) = value.get("entry").filter(|entry| !entry.is_null()) else {
                continue;
            };
            let Some(entry_dispatch_id) = entry.get("dispatch_id").and_then(Value::as_str) else {
                continue;
            };
            let Some(entry_fingerprint) = entry.get("fingerprint").and_then(Value::as_str) else {
                continue;
            };
            if entry_dispatch_id != expected.dispatch_id
                || entry_fingerprint != expected.fingerprint
            {
                continue;
            }
            let status = entry
                .get("state")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            match status {
                "completed" => {
                    let Some(response) = entry.get("response").filter(|value| !value.is_null())
                    else {
                        continue;
                    };
                    let _ = self.apply_reconciled_dispatch(
                        host_id,
                        binding,
                        &expected,
                        ReconciledEntry {
                            dispatch_id: entry_dispatch_id,
                            fingerprint: entry_fingerprint,
                            status: "completed",
                            result: Some(response.clone()),
                            error: None,
                        },
                    );
                }
                "failed" => {
                    let error = entry
                        .get("error")
                        .and_then(|value| serde_json::from_value::<PortError>(value.clone()).ok())
                        .map(|error| RemoteError {
                            code: error.code,
                            message: sanitize_error(error.code),
                        })
                        .or_else(|| {
                            Some(RemoteError {
                                code: ErrorCode::EngineError,
                                message: sanitize_error(ErrorCode::EngineError),
                            })
                        });
                    let _ = self.apply_reconciled_dispatch(
                        host_id,
                        binding,
                        &expected,
                        ReconciledEntry {
                            dispatch_id: entry_dispatch_id,
                            fingerprint: entry_fingerprint,
                            status: "failed",
                            result: None,
                            error,
                        },
                    );
                }
                _ => {}
            }
        }
    }

    // ------------------------------------------------------------------
    // Container observe (no remote mutation)
    // ------------------------------------------------------------------

    async fn inspect_container(
        self: &Arc<Self>,
        host_id: &str,
        expected_generation: u64,
        kind: RuntimeKind,
        container_id: &str,
    ) -> Result<(ContainerCandidate, String), PortError> {
        let host = self
            .host_config(host_id)
            .ok_or_else(|| PortError::new(ErrorCode::NotFound, "remote host не сконфигурирован"))?;
        let value = self
            .channel_call_expected(
                host_id,
                expected_generation,
                "container.inspect",
                json!({"runtime": runtime_label(kind), "container_id": container_id}),
                None,
            )
            .await?;
        let candidate: ContainerCandidate = serde_json::from_value(
            value.get("item").cloned().unwrap_or(Value::Null),
        )
        .map_err(|_| PortError::new(ErrorCode::NotVerified, "remote container detail невалиден"))?;
        let daemon_id = value
            .pointer("/runtime/daemon_id")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                PortError::new(
                    ErrorCode::NotVerified,
                    "remote runtime daemon identity отсутствует",
                )
            })?
            .to_string();
        let runtime_kind = value
            .pointer("/runtime/kind")
            .and_then(|value| serde_json::from_value::<RuntimeKind>(value.clone()).ok())
            .unwrap_or(kind);
        // Bind host + environment + provider + daemon + full container id.
        if runtime_kind != kind
            || candidate.runtime_kind != kind
            || candidate.id != container_id
            || candidate.endpoint != format!("local:{}:{daemon_id}", runtime_label(kind))
            || value.pointer("/runtime/kind").and_then(Value::as_str) != Some(runtime_label(kind))
        {
            return Err(PortError::new(
                ErrorCode::NotVerified,
                "remote container identity не совпала с host/runtime/daemon/id",
            ));
        }
        let _ = host;
        validate_remote_candidate(&candidate)?;
        Ok((candidate, daemon_id))
    }

    #[allow(clippy::too_many_arguments)]
    fn find_container_grant_at(
        &self,
        permission: &str,
        host_id: &str,
        environment: &EnvironmentId,
        runtime: RuntimeKind,
        daemon_id: Option<&str>,
        container_id: &str,
        task_id: Option<&str>,
        expected_generation: Option<u64>,
    ) -> Result<(RemoteContainerGrant, u64), PortError> {
        let config = self.config.lock().expect("r8b config");
        if let Some(expected) = expected_generation {
            if config.generation != expected {
                return Err(PortError::permission_required(
                    "R8b конфигурация изменилась во время вызова",
                ));
            }
        }
        let generation = config.generation;
        let now = SystemTime::now();
        let grant = config
            .container_grants
            .iter()
            .find(|grant| {
                grant.permission == permission
                    && grant.matches(
                        host_id,
                        environment,
                        runtime,
                        daemon_id,
                        container_id,
                        task_id,
                        now,
                    )
            })
            .cloned()
            .ok_or_else(|| {
                PortError::permission_required(format!(
                    "нет действующего container grant {permission} для точной identity"
                ))
            })?;
        Ok((grant, generation))
    }

    /// Requires the inspected candidate to be present with the same identity in
    /// the latest cached inventory of the current session/config generation.
    fn ensure_candidate_in_latest_inventory(
        &self,
        host_id: &str,
        generation: u64,
        kind: RuntimeKind,
        daemon_id: &str,
        candidate: &ContainerCandidate,
    ) -> Result<(), PortError> {
        let hosts = self.hosts.lock().expect("r8b hosts");
        let runtime = hosts.get(host_id).ok_or_else(|| {
            PortError::new(
                ErrorCode::RemoteUnavailable,
                "remote host не сконфигурирован",
            )
        })?;
        if runtime.generation != generation {
            return Err(PortError::permission_required(
                "R8b сессия изменилась после inspect",
            ));
        }
        if !runtime.desired_online || runtime.status.state != RemoteHostState::Online {
            return Err(PortError::new(
                ErrorCode::RemoteUnavailable,
                "remote host не online",
            ));
        }
        let endpoint = format!("local:{}:{daemon_id}", runtime_label(kind));
        let inventory = runtime.inventory.as_ref().ok_or_else(|| {
            PortError::new(
                ErrorCode::NotVerified,
                "последний remote inventory отсутствует: выполните refresh",
            )
        })?;
        let daemon_present = inventory
            .runtimes
            .iter()
            .any(|runtime| runtime.kind == kind && runtime.endpoint == endpoint);
        let container_present = inventory.containers.iter().any(|container| {
            container.runtime_kind == kind
                && container.id == candidate.id
                && container.endpoint == endpoint
                && container.name == candidate.name
                && container.image == candidate.image
        });
        if !daemon_present || !container_present {
            return Err(PortError::new(
                ErrorCode::NotVerified,
                "container отсутствует в последнем inventory по точной identity",
            ));
        }
        Ok(())
    }

    /// Observe-only attach: stores a local record only.
    pub async fn attach_container(
        self: &Arc<Self>,
        host_id: &str,
        environment: &EnvironmentId,
        kind: RuntimeKind,
        container_id: &str,
        task_id: Option<&str>,
    ) -> Result<RemoteContainerAttachment, PortError> {
        let host = self
            .host_config(host_id)
            .ok_or_else(|| PortError::new(ErrorCode::NotFound, "remote host не сконфигурирован"))?;
        if &host.environment_id != environment {
            return Err(PortError::permission_required(
                "host/environment не совпадает с remote конфигурацией",
            ));
        }
        // Precheck before any remote RPC (daemon id not known yet; exact id checked).
        let (_, generation) = self.find_container_grant_at(
            "container.attach",
            host_id,
            environment,
            kind,
            None,
            container_id,
            task_id,
            None,
        )?;
        let (candidate, daemon_id) = self
            .inspect_container(host_id, generation, kind, container_id)
            .await?;
        // Recheck after await and with full identity before local mutation.
        self.find_container_grant_at(
            "container.attach",
            host_id,
            environment,
            kind,
            Some(&daemon_id),
            &candidate.id,
            task_id,
            Some(generation),
        )?;
        self.ensure_candidate_in_latest_inventory(
            host_id, generation, kind, &daemon_id, &candidate,
        )?;
        let key = attachment_key(host_id, environment, kind, &daemon_id, &candidate.id);
        let now = now_rfc3339();
        let record = RemoteContainerAttachment {
            host_id: host_id.to_string(),
            environment_id: environment.clone(),
            runtime: runtime_label(kind).to_string(),
            daemon_id: daemon_id.clone(),
            container_id: candidate.id.clone(),
            container_name: candidate.name.clone(),
            image: candidate.image.clone(),
            observed_state: format!("{:?}", candidate.state).to_lowercase(),
            task_id: task_id.map(ToString::to_string),
            lifecycle_untouched: true,
            interrupted: false,
            attached_at: now.clone(),
            detached_at: None,
        };
        {
            let mut state = self.state.lock().expect("r8b state");
            let config = self.config.lock().expect("r8b config");
            if config.generation != generation {
                return Err(PortError::permission_required(
                    "R8b конфигурация изменилась во время attach",
                ));
            }
            let still_allowed = config.container_grants.iter().any(|grant| {
                grant.permission == "container.attach"
                    && grant.matches(
                        host_id,
                        environment,
                        kind,
                        Some(&daemon_id),
                        &candidate.id,
                        task_id,
                        SystemTime::now(),
                    )
            });
            if !still_allowed {
                return Err(PortError::permission_required(
                    "container.attach grant отозван во время attach",
                ));
            }
            let previous = state.attachments.insert(key.clone(), record.clone());
            if let Err(error) = state.save(&self.state_dir) {
                match previous {
                    Some(previous) => {
                        state.attachments.insert(key, previous);
                    }
                    None => {
                        state.attachments.remove(&key);
                    }
                }
                return Err(error);
            }
        }
        Ok(record)
    }

    /// Detach removes only the local observation record; it works offline and
    /// never calls any remote mutating operation.
    pub fn detach_container(
        &self,
        host_id: &str,
        environment: &EnvironmentId,
        kind: RuntimeKind,
        container_id: &str,
    ) -> Result<RemoteContainerAttachment, PortError> {
        self.detach_container_with_daemon(host_id, environment, kind, container_id, None)
    }

    /// Detach is local-only. When multiple active observations match, the
    /// caller must disambiguate with `daemon_id`; ambiguity fails closed and
    /// mutates no record.
    pub fn detach_container_with_daemon(
        &self,
        host_id: &str,
        environment: &EnvironmentId,
        kind: RuntimeKind,
        container_id: &str,
        daemon_id: Option<&str>,
    ) -> Result<RemoteContainerAttachment, PortError> {
        let host = self
            .host_config(host_id)
            .ok_or_else(|| PortError::new(ErrorCode::NotFound, "remote host не сконфигурирован"))?;
        if &host.environment_id != environment {
            return Err(PortError::permission_required(
                "host/environment не совпадает с remote конфигурацией",
            ));
        }
        if let Some(daemon_id) = daemon_id {
            validate_token("daemon_id", daemon_id)?;
        }
        let mut state = self.state.lock().expect("r8b state");
        let matching: Vec<String> = state
            .attachments
            .iter()
            .filter(|(_, record)| {
                record.host_id == host_id
                    && &record.environment_id == environment
                    && record.runtime == runtime_label(kind)
                    && record.container_id == container_id
                    && record.detached_at.is_none()
                    && daemon_id
                        .map(|daemon| record.daemon_id == daemon)
                        .unwrap_or(true)
            })
            .map(|(key, _)| key.clone())
            .collect();
        let key = match matching.len() {
            0 => return Err(PortError::new(ErrorCode::NotFound, "attachment не найден")),
            1 => matching[0].clone(),
            _ => {
                return Err(PortError::new(
                    ErrorCode::Conflict,
                    "несколько active observation с разными daemon_id: укажите daemon_id",
                ));
            }
        };
        let record = state.attachments.get(&key).expect("attachment").clone();
        // Grant must still match the stored daemon/full id; config generation
        // is checked while state is locked so a concurrent revocation cannot
        // slip between authorization and local mutation.
        let (_, generation) = self.find_container_grant_at(
            "container.attach",
            host_id,
            environment,
            kind,
            Some(&record.daemon_id),
            &record.container_id,
            record.task_id.as_deref(),
            None,
        )?;
        let config = self.config.lock().expect("r8b config");
        if config.generation != generation {
            return Err(PortError::permission_required(
                "R8b конфигурация изменилась во время detach",
            ));
        }
        let still_allowed = config.container_grants.iter().any(|grant| {
            grant.permission == "container.attach"
                && grant.matches(
                    host_id,
                    environment,
                    kind,
                    Some(&record.daemon_id),
                    &record.container_id,
                    record.task_id.as_deref(),
                    SystemTime::now(),
                )
        });
        if !still_allowed {
            return Err(PortError::permission_required(
                "container.attach grant отозван во время detach",
            ));
        }
        let mut removed = record.clone();
        removed.detached_at = Some(now_rfc3339());
        state.attachments.remove(&key);
        if let Err(error) = state.save(&self.state_dir) {
            state.attachments.insert(key, record);
            return Err(error);
        }
        Ok(removed)
    }

    pub fn attachments(&self, host_id: &str) -> Vec<RemoteContainerAttachment> {
        self.state
            .lock()
            .expect("r8b state")
            .attachments
            .values()
            .filter(|record| record.host_id == host_id && record.detached_at.is_none())
            .cloned()
            .collect()
    }

    // ------------------------------------------------------------------
    // Events
    // ------------------------------------------------------------------

    pub async fn subscribe_events(
        self: &Arc<Self>,
        host_id: &str,
        stream: &str,
    ) -> Result<(u64, u64), PortError> {
        let host = self
            .host_config(host_id)
            .ok_or_else(|| PortError::new(ErrorCode::NotFound, "remote host не сконфигурирован"))?;
        let permissions = ["remote.host.read", "remote.events.read"];
        let generation = self.require_env_grants(&permissions, &host.environment_id)?;
        let binding = self.current_channel_binding(host_id)?;
        if binding.generation != generation {
            return Err(PortError::permission_required(
                "R8b конфигурация изменилась до subscribe events",
            ));
        }
        let value = self
            .call_on_binding(
                host_id,
                &binding,
                "events.subscribe",
                json!({"stream": stream}),
                None,
            )
            .await?;
        // Re-check authorization/expiry/generation/binding after await before
        // parsing the response or persisting a cursor.
        self.require_env_grants_at(&permissions, &host.environment_id, generation)?;
        if let Some(error) = self.binding_error(host_id, &binding) {
            return Err(error);
        }
        let cursor = value
            .get("cursor")
            .and_then(Value::as_u64)
            .unwrap_or_default();
        let epoch = value
            .get("journal_epoch")
            .and_then(Value::as_u64)
            .unwrap_or_default();
        let epoch = self.verify_epoch(host_id, epoch)?;
        self.subscribe_events_bind_cursor(host_id, stream, cursor, epoch, generation)?;
        self.require_env_grants_at(&permissions, &host.environment_id, generation)?;
        Ok((cursor, epoch))
    }

    fn subscribe_events_bind_cursor(
        &self,
        host_id: &str,
        stream: &str,
        cursor: u64,
        epoch: u64,
        generation: u64,
    ) -> Result<(), PortError> {
        let mut state = self.state.lock().expect("r8b state");
        let config = self.config.lock().expect("r8b config");
        if config.generation != generation {
            return Err(PortError::permission_required(
                "R8b конфигурация изменилась во время subscribe",
            ));
        }
        let key = format!("{host_id}|{stream}");
        let previous = state
            .streams
            .insert(key.clone(), StreamCursor { cursor, epoch });
        if let Err(error) = state.save(&self.state_dir) {
            match previous {
                Some(previous) => {
                    state.streams.insert(key, previous);
                }
                None => {
                    state.streams.remove(&key);
                }
            }
            return Err(error);
        }
        Ok(())
    }

    fn verify_epoch(&self, host_id: &str, epoch: u64) -> Result<u64, PortError> {
        let state = self.state.lock().expect("r8b state");
        match state.epochs.get(host_id) {
            Some(expected) if *expected == epoch => Ok(epoch),
            _ => Err(PortError::new(
                ErrorCode::CursorGap,
                "journal epoch не совпадает: требуется resync",
            )),
        }
    }

    /// Finite scoped replay from the connector journal with epoch/gap checks
    /// and bounded dedupe. Returns `(events, next_cursor, journal_epoch)`.
    pub async fn poll_events(
        self: &Arc<Self>,
        host_id: &str,
        stream: &str,
        cursor: Option<u64>,
        epoch: Option<u64>,
        limit: usize,
    ) -> Result<(Vec<RemoteEvent>, u64, u64), PortError> {
        let host = self
            .host_config(host_id)
            .ok_or_else(|| PortError::new(ErrorCode::NotFound, "remote host не сконфигурирован"))?;
        let permissions = ["remote.host.read", "remote.events.read"];
        let generation = self.require_env_grants(&permissions, &host.environment_id)?;
        let binding = self.current_channel_binding(host_id)?;
        if binding.generation != generation {
            return Err(PortError::permission_required(
                "R8b конфигурация изменилась до poll events",
            ));
        }
        let stored = self
            .state
            .lock()
            .expect("r8b state")
            .streams
            .get(&format!("{host_id}|{stream}"))
            .cloned()
            .unwrap_or(StreamCursor {
                cursor: 0,
                epoch: 0,
            });
        let cursor = cursor.unwrap_or(stored.cursor);
        let epoch = match epoch {
            Some(epoch) => epoch,
            None if stored.epoch != 0 => stored.epoch,
            None => self
                .state
                .lock()
                .expect("r8b state")
                .epochs
                .get(host_id)
                .copied()
                .unwrap_or(0),
        };
        let expected_epoch = self.verify_epoch(host_id, epoch)?;
        let value = self
            .call_on_binding(
                host_id,
                &binding,
                "events.poll",
                json!({
                    "stream": stream,
                    "cursor": cursor,
                    "epoch": expected_epoch,
                    "limit": limit.clamp(1, 64),
                }),
                None,
            )
            .await?;
        // Re-check authorization/expiry/generation/binding after await, before
        // parsing any peer data, returning events or mutating cursor/seen state.
        self.require_env_grants_at(&permissions, &host.environment_id, generation)?;
        if let Some(error) = self.binding_error(host_id, &binding) {
            return Err(error);
        }
        let _ = self.verify_epoch(host_id, expected_epoch)?;
        let mut events: Vec<RemoteEvent> = serde_json::from_value(
            value.get("events").cloned().unwrap_or(Value::Null),
        )
        .map_err(|_| PortError::new(ErrorCode::NotVerified, "remote events shape невалиден"))?;
        let next_cursor = value
            .get("next_cursor")
            .and_then(Value::as_u64)
            .unwrap_or(cursor);
        let journal_epoch = value
            .get("journal_epoch")
            .and_then(Value::as_u64)
            .unwrap_or(expected_epoch);
        if journal_epoch != expected_epoch {
            return Err(PortError::new(
                ErrorCode::CursorGap,
                "journal epoch изменился во время poll",
            ));
        }
        // Filter foreign identities; bind host id from Core config, not peer.
        events.retain(|event| {
            event.journal_epoch == expected_epoch
                && event.environment_id == host.environment_id
                && event.stream == stream
        });
        let mut delivered = Vec::new();
        {
            let mut state = self.state.lock().expect("r8b state");
            let config = self.config.lock().expect("r8b config");
            if config.generation != generation {
                return Err(PortError::permission_required(
                    "R8b конфигурация изменилась во время poll events",
                ));
            }
            Self::check_env_grants_in(&config, &permissions, &host.environment_id)?;
            let previous_seen = state.seen_events.clone();
            let key = format!("{host_id}|{stream}");
            let previous_stream = state.streams.get(&key).cloned();
            for event in events {
                if state.seen_events.iter().any(|seen| seen == &event.event_id) {
                    continue;
                }
                state.seen_events.push(event.event_id.clone());
                if state.seen_events.len() > SEEN_EVENT_LIMIT {
                    let excess = state.seen_events.len() - SEEN_EVENT_LIMIT;
                    state.seen_events.drain(0..excess);
                }
                delivered.push(RemoteEvent {
                    host_id: host_id.to_string(),
                    environment_id: host.environment_id.clone(),
                    ..event
                });
            }
            state.streams.insert(
                key.clone(),
                StreamCursor {
                    cursor: next_cursor,
                    epoch: journal_epoch,
                },
            );
            if let Err(error) = state.save(&self.state_dir) {
                state.seen_events = previous_seen;
                match previous_stream {
                    Some(previous) => {
                        state.streams.insert(key, previous);
                    }
                    None => {
                        state.streams.remove(&key);
                    }
                }
                return Err(error);
            }
        }
        Ok((delivered, next_cursor, journal_epoch))
    }

    /// Opens a remote adapter transport over an online host.
    pub async fn open_remote_adapter(
        self: &Arc<Self>,
        host_id: &str,
        adapter_id: &str,
    ) -> Result<crate::remote_adapter::RemoteAdapterTransport, PortError> {
        self.ensure_online(host_id)?;
        let (host, binding, generation) = {
            let config = self.config.lock().expect("r8b config");
            let host = config.host(host_id).cloned().ok_or_else(|| {
                PortError::new(ErrorCode::NotFound, "remote host не сконфигурирован")
            })?;
            let binding = config
                .binding_for(host_id, adapter_id)
                .cloned()
                .ok_or_else(|| {
                    PortError::new(ErrorCode::NotFound, "adapter binding не сконфигурирован")
                })?;
            (host, binding, config.generation)
        };
        Ok(
            crate::remote_adapter::RemoteAdapterTransport::new_at_generation(
                Arc::clone(self),
                host,
                binding,
                generation,
            ),
        )
    }

    /// Atomically claims a dispatch identity under state→config locks.
    /// Existing same-fingerprint records are returned unchanged as a duplicate
    /// (never overwritten, including pending/unknown/terminal); a different
    /// fingerprint is a conflict. At the hard cap new identities fail closed:
    /// no terminal or unresolved tombstone is ever evicted.
    pub(crate) fn claim_dispatch(
        &self,
        record: DispatchRecord,
        expected_generation: u64,
        grant_scope: &GrantScope,
    ) -> Result<DispatchClaim, PortError> {
        let mut state = self.state.lock().expect("r8b state");
        let config = self.config.lock().expect("r8b config");
        if config.generation != expected_generation
            || config
                .grants
                .expiry_for("session.send", grant_scope, SystemTime::now())
                .is_none()
            || !grant_scope_matches_record(&record, grant_scope)
        {
            return Err(PortError::permission_required(
                "dispatch grant/конфигурация изменились до durable claim",
            ));
        }
        if let Some(existing) = state.dispatches.get(&record.dispatch_id) {
            if existing.fingerprint != record.fingerprint {
                return Ok(DispatchClaim::Conflict);
            }
            return Ok(DispatchClaim::Duplicate(Box::new(existing.clone())));
        }
        if state.dispatches.len() >= DISPATCH_LIMIT {
            return Err(state_error(
                "durable dispatch limit достигнут: новый dispatch запрещён (fail-closed)",
            ));
        }
        let dispatch_id = record.dispatch_id.clone();
        let backup = state.dispatches.clone();
        state.dispatches.insert(dispatch_id.clone(), record);
        if let Err(error) = state.save(&self.state_dir) {
            state.dispatches = backup;
            // A post-rename save failure may already have persisted the claim.
            // Preserve a conservative in-memory tombstone in that case so a
            // retry cannot send a second RPC; pre-rename failures roll back.
            if let Ok(bytes) = std::fs::read(self.state_dir.join(STATE_FILE)) {
                if let Ok(durable) = serde_json::from_slice::<R8bState>(&bytes) {
                    if let Some(durable_record) = durable.dispatches.get(&dispatch_id) {
                        state.dispatches.insert(dispatch_id, durable_record.clone());
                    }
                }
            }
            return Err(error);
        }
        Ok(DispatchClaim::Claimed)
    }

    pub(crate) fn update_dispatch(
        &self,
        dispatch_id: &str,
        status: &str,
        result: Option<Value>,
        error: Option<RemoteError>,
    ) -> Result<(), PortError> {
        self.write_dispatch_update(dispatch_id, status, result, error, None)
    }

    /// Terminal update re-checks config generation, exact stored grant scope
    /// and grant expiry atomically with the durable save. Any failure leaves
    /// the record `unknown` with no stored result and returns an error, so
    /// callers never observe a false completed outcome.
    pub(crate) fn update_dispatch_authorized(
        &self,
        dispatch_id: &str,
        status: &str,
        result: Option<Value>,
        error: Option<RemoteError>,
        expected_generation: u64,
        grant_scope: &GrantScope,
    ) -> Result<(), PortError> {
        self.write_dispatch_update(
            dispatch_id,
            status,
            result,
            error,
            Some((expected_generation, grant_scope)),
        )
    }

    fn write_dispatch_update(
        &self,
        dispatch_id: &str,
        status: &str,
        result: Option<Value>,
        error: Option<RemoteError>,
        authorization: Option<(u64, &GrantScope)>,
    ) -> Result<(), PortError> {
        let mut state = self.state.lock().expect("r8b state");
        // A concurrent reconciliation may already have committed a terminal
        // record. Authorization failures must never downgrade it or replay the
        // dispatch: report Conflict without mutating or saving anything.
        if authorization.is_some()
            && state
                .dispatches
                .get(dispatch_id)
                .map(|record| matches!(record.status.as_str(), "completed" | "failed"))
                .unwrap_or(false)
        {
            return Err(PortError::new(
                ErrorCode::Conflict,
                "terminal dispatch record уже reconciled; обновление отклонено",
            ));
        }
        let config_guard = if authorization.is_some() {
            Some(self.config.lock().expect("r8b config"))
        } else {
            None
        };
        if let Some((expected_generation, grant_scope)) = authorization {
            let config = config_guard.as_ref().expect("config guard");
            let current_record = state.dispatches.get(dispatch_id);
            let authorized = config.generation == expected_generation
                && config
                    .grants
                    .expiry_for("session.send", grant_scope, SystemTime::now())
                    .is_some()
                && current_record.and_then(|record| record.grant_scope.as_ref())
                    == Some(grant_scope)
                && current_record
                    .map(|record| grant_scope_matches_record(record, grant_scope))
                    .unwrap_or(false)
                && current_record
                    .map(|record| matches!(record.status.as_str(), "dispatching" | "unknown"))
                    .unwrap_or(false);
            if !authorized {
                if let Some(record) = state.dispatches.get_mut(dispatch_id) {
                    record.status = "unknown".to_string();
                    record.result = None;
                    record.error = Some(RemoteError {
                        code: ErrorCode::PermissionRequired,
                        message: sanitize_error(ErrorCode::PermissionRequired),
                    });
                    record.updated_at = now_rfc3339();
                }
                let _ = state.save(&self.state_dir);
                return Err(PortError::permission_required(
                    "dispatch grant/конфигурация изменились до сохранения результата",
                ));
            }
        }
        let Some(record) = state.dispatches.get_mut(dispatch_id) else {
            return Err(PortError::new(
                ErrorCode::JournalUnavailable,
                "dispatch record отсутствует в durable state",
            ));
        };
        if !matches!(record.status.as_str(), "dispatching" | "unknown") {
            return Err(PortError::new(
                ErrorCode::NotVerified,
                "terminal dispatch record нельзя перезаписать",
            ));
        }
        let terminal = matches!(status, "completed" | "failed");
        record.status = status.to_string();
        record.result = result;
        record.error = error;
        record.updated_at = now_rfc3339();
        let save_result = if terminal {
            state.save_terminal(&self.state_dir, &[dispatch_id.to_string()])
        } else {
            state.save(&self.state_dir)
        };
        if let Err(error) = save_result {
            if let Some(record) = state.dispatches.get_mut(dispatch_id) {
                record.status = "unknown".to_string();
                record.result = None;
                record.error = Some(RemoteError {
                    code: ErrorCode::JournalUnavailable,
                    message: sanitize_error(ErrorCode::JournalUnavailable),
                });
                record.updated_at = now_rfc3339();
            }
            return Err(error);
        }
        Ok(())
    }

    /// Applies a connector-proved terminal result only if the exact dispatch
    /// snapshot, config generation, host/adapter binding, current channel and
    /// live grant scope are all still authoritative at commit time.
    fn apply_reconciled_dispatch(
        &self,
        host_id: &str,
        binding: &ChannelBinding,
        expected: &DispatchRecord,
        entry: ReconciledEntry<'_>,
    ) -> Result<(), PortError> {
        let ReconciledEntry {
            dispatch_id: entry_dispatch_id,
            fingerprint: entry_fingerprint,
            status,
            result,
            error,
        } = entry;
        if entry_dispatch_id != expected.dispatch_id || entry_fingerprint != expected.fingerprint {
            return Err(PortError::new(
                ErrorCode::NotVerified,
                "connector entry identity не совпадает с ожидаемым dispatch",
            ));
        }
        if !matches!(status, "completed" | "failed") {
            return Err(PortError::new(
                ErrorCode::NotVerified,
                "reconcile допускает только terminal status",
            ));
        }
        let mut state = self.state.lock().expect("r8b state");
        let hosts = self.hosts.lock().expect("r8b hosts");
        let config = self.config.lock().expect("r8b config");
        if config.generation != binding.generation {
            return Err(PortError::permission_required(
                "R8b конфигурация изменилась до reconciliation commit",
            ));
        }
        let runtime = hosts.get(host_id).ok_or_else(|| {
            PortError::new(
                ErrorCode::Disconnected,
                "remote host удалён до reconciliation commit",
            )
        })?;
        if runtime.generation != binding.generation
            || runtime.connect_seq != binding.connect_seq
            || !runtime.desired_online
            || runtime.status.state != RemoteHostState::Online
            || runtime
                .channel
                .as_ref()
                .map(|channel| Arc::ptr_eq(channel, &binding.channel))
                != Some(true)
        {
            return Err(PortError::new(
                ErrorCode::Disconnected,
                "канал remote host заменён до reconciliation commit",
            ));
        }
        let host = config.host(host_id).ok_or_else(|| {
            PortError::new(
                ErrorCode::NotVerified,
                "remote host отсутствует в конфигурации reconciliation",
            )
        })?;
        if host.environment_id.as_str() != expected.environment_id {
            return Err(PortError::permission_required(
                "reconciliation host environment не совпадает с dispatch",
            ));
        }
        let adapter = config
            .binding_for(host_id, &expected.adapter_id)
            .ok_or_else(|| {
                PortError::permission_required(
                    "reconciliation adapter binding отсутствует в конфигурации",
                )
            })?;
        if adapter.environment_id.as_str() != expected.environment_id
            || adapter.installation_id != expected.installation_id
            || adapter.engine_id != expected.engine_id
        {
            return Err(PortError::permission_required(
                "reconciliation adapter binding не совпадает с dispatch",
            ));
        }
        let current = state
            .dispatches
            .get(&expected.dispatch_id)
            .cloned()
            .ok_or_else(|| {
                PortError::new(
                    ErrorCode::NotVerified,
                    "dispatch record отсутствует до reconciliation commit",
                )
            })?;
        if !dispatch_record_snapshot_matches(&current, expected) {
            return Err(PortError::new(
                ErrorCode::Conflict,
                "dispatch record изменилась во время reconciliation",
            ));
        }
        if !matches!(current.status.as_str(), "dispatching" | "unknown") {
            return Err(PortError::new(
                ErrorCode::NotVerified,
                "reconciliation допускает только unresolved dispatch",
            ));
        }
        let scope = current.grant_scope.as_ref().ok_or_else(|| {
            PortError::permission_required(
                "dispatch claim без сохранённого grant scope нельзя reconcile",
            )
        })?;
        if !grant_scope_matches_record(&current, scope)
            || config
                .grants
                .expiry_for("session.send", scope, SystemTime::now())
                .is_none()
        {
            return Err(PortError::permission_required(
                "dispatch grant отозван/истёк до reconciliation commit",
            ));
        }
        let record = state
            .dispatches
            .get_mut(&expected.dispatch_id)
            .expect("record checked");
        record.status = status.to_string();
        record.result = result;
        record.error = error;
        record.updated_at = now_rfc3339();
        if let Err(error) =
            state.save_terminal(&self.state_dir, std::slice::from_ref(&expected.dispatch_id))
        {
            if let Some(record) = state.dispatches.get_mut(&expected.dispatch_id) {
                record.status = "unknown".to_string();
                record.result = None;
                record.error = Some(RemoteError {
                    code: ErrorCode::JournalUnavailable,
                    message: sanitize_error(ErrorCode::JournalUnavailable),
                });
                record.updated_at = now_rfc3339();
            }
            return Err(error);
        }
        Ok(())
    }
}

fn grant_scope_matches_record(record: &DispatchRecord, scope: &GrantScope) -> bool {
    if scope.validate().is_err()
        || scope.environment_id.as_str() != record.environment_id
        || scope.installation_id.as_deref() != Some(record.installation_id.as_str())
        || scope.engine_id.as_deref() != Some(record.engine_id.as_str())
    {
        return false;
    }
    let Some(session) = scope.session_ref.as_ref() else {
        return false;
    };
    session.installation.environment_id.as_str() == record.environment_id
        && session.installation.engine_id == record.engine_id
        && session.installation.installation_id == record.installation_id
        && session.identity_key() == record.session_key
}

fn dispatch_record_snapshot_matches(current: &DispatchRecord, expected: &DispatchRecord) -> bool {
    current.dispatch_id == expected.dispatch_id
        && current.fingerprint == expected.fingerprint
        && current.host_id == expected.host_id
        && current.adapter_id == expected.adapter_id
        && current.environment_id == expected.environment_id
        && current.installation_id == expected.installation_id
        && current.engine_id == expected.engine_id
        && current.session_key == expected.session_key
        && current.request_id == expected.request_id
        && current.status == expected.status
        && current.result == expected.result
        && current.error == expected.error
        && current.grant_scope == expected.grant_scope
        && current.created_at == expected.created_at
        && current.updated_at == expected.updated_at
}

fn retryable(error: &PortError) -> bool {
    matches!(
        error.code,
        ErrorCode::RemoteUnavailable | ErrorCode::Disconnected | ErrorCode::Timeout
    )
}

fn classify_connect_error(error: &PortError) -> RemoteHostState {
    match error.code {
        ErrorCode::IdentityMismatch => RemoteHostState::IdentityMismatch,
        ErrorCode::NotAuthenticated => RemoteHostState::AuthFailed,
        ErrorCode::IncompatibleVersion | ErrorCode::Unsupported => RemoteHostState::Incompatible,
        ErrorCode::JournalUnavailable => RemoteHostState::Failed,
        _ => RemoteHostState::Failed,
    }
}

pub(crate) fn sanitize_error(code: ErrorCode) -> String {
    match code {
        ErrorCode::IdentityMismatch => "pinned remote identity не совпала".to_string(),
        ErrorCode::NotAuthenticated => "ssh authentication failed".to_string(),
        ErrorCode::IncompatibleVersion => "remote connector protocol несовместим".to_string(),
        ErrorCode::JournalUnavailable => "durable журнал remote connector недоступен".to_string(),
        ErrorCode::CursorGap => "cursor вне доступной истории events".to_string(),
        ErrorCode::RemoteUnavailable | ErrorCode::Disconnected => {
            "remote host недоступен".to_string()
        }
        ErrorCode::PermissionRequired => "требуется действующий R8b grant".to_string(),
        ErrorCode::NotFound => "remote ресурс не найден".to_string(),
        ErrorCode::Timeout => "remote вызов истёк".to_string(),
        ErrorCode::Conflict => "конфликт идентичности/идемпотентности".to_string(),
        ErrorCode::Unsupported | ErrorCode::RemoteUnsupported => {
            "операция не поддержана R8b".to_string()
        }
        _ => "remote операция завершилась ошибкой".to_string(),
    }
}

fn validate_handshake(
    host: &RemoteHostConfig,
    handshake: &RemoteHandshake,
    expected_epoch: Option<u64>,
) -> Result<(), PortError> {
    handshake.validate()?;
    if handshake.environment_id != host.environment_id
        || handshake.connector_id != host.expected_connector_id
        || handshake.host_os != host.host_os
    {
        return Err(PortError::new(
            ErrorCode::IdentityMismatch,
            "remote connector identity не совпала с закреплённой",
        ));
    }
    if let Some(expected) = expected_epoch {
        if handshake.journal_epoch != expected {
            return Err(PortError::new(
                ErrorCode::JournalUnavailable,
                "journal epoch не совпал с закреплённым: журнал потерян или заменён",
            ));
        }
    }
    if handshake.journal_epoch == 0 {
        return Err(PortError::new(
            ErrorCode::JournalUnavailable,
            "remote connector вернул нулевой journal epoch",
        ));
    }
    Ok(())
}

fn validate_remote_candidate(candidate: &ContainerCandidate) -> Result<(), PortError> {
    validate_token("container.id", &candidate.id)?;
    if candidate.endpoint.starts_with("ssh://")
        || candidate.endpoint.contains("tcp://")
        || candidate.endpoint.contains("npipe://")
    {
        return Err(PortError::new(
            ErrorCode::NotVerified,
            "remote container endpoint не локальный",
        ));
    }
    if candidate
        .engine_candidates
        .iter()
        .any(|engine| !["dsh", "pi", "opencode", "codex"].contains(&engine.as_str()))
    {
        return Err(PortError::new(
            ErrorCode::NotVerified,
            "remote container engine hint неизвестен",
        ));
    }
    Ok(())
}

fn validate_remote_inventory(
    host: &RemoteHostConfig,
    inventory: &RuntimeInventory,
) -> Result<(), PortError> {
    for runtime in &inventory.runtimes {
        if runtime.environment_id != host.environment_id {
            return Err(PortError::new(
                ErrorCode::NotVerified,
                "remote inventory вернул runtime чужой environment",
            ));
        }
        let prefix = format!("local:{}:", runtime_label(runtime.kind));
        if !runtime.endpoint.starts_with(&prefix) || runtime.endpoint.len() <= prefix.len() {
            return Err(PortError::new(
                ErrorCode::NotVerified,
                "remote runtime endpoint не является pinned local daemon",
            ));
        }
    }
    for container in &inventory.containers {
        validate_remote_candidate(container)?;
        if !inventory
            .runtimes
            .iter()
            .any(|runtime| runtime.endpoint == container.endpoint)
        {
            return Err(PortError::new(
                ErrorCode::NotVerified,
                "remote container ссылается на неизвестный runtime",
            ));
        }
    }
    Ok(())
}

fn rfc3339_after(delay_ms: u64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    rfc3339_from_unix(now.saturating_add(delay_ms.div_ceil(1000)))
}

fn rfc3339_from_unix(secs: u64) -> String {
    // Howard Hinnant's civil_from_days.
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        y,
        m,
        d,
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

fn is_remote_manifest(manifest: &FsPath) -> Option<(String, String)> {
    let text = manifest.to_string_lossy();
    let rest = text.strip_prefix("r8b://")?;
    let (host, adapter) = rest.split_once('/')?;
    if host.is_empty() || adapter.is_empty() || adapter.contains('/') {
        return None;
    }
    Some((host.to_string(), adapter.to_string()))
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

fn status_for(code: ErrorCode) -> StatusCode {
    match code {
        ErrorCode::NotAuthenticated => StatusCode::UNAUTHORIZED,
        ErrorCode::PermissionRequired | ErrorCode::ApprovalRequired => StatusCode::FORBIDDEN,
        ErrorCode::IdentityMismatch => StatusCode::FORBIDDEN,
        ErrorCode::InvalidInput => StatusCode::BAD_REQUEST,
        ErrorCode::NotFound | ErrorCode::SessionNotFound => StatusCode::NOT_FOUND,
        ErrorCode::Unsupported | ErrorCode::RemoteUnsupported | ErrorCode::NotVerified => {
            StatusCode::NOT_IMPLEMENTED
        }
        ErrorCode::Timeout => StatusCode::GATEWAY_TIMEOUT,
        ErrorCode::Busy | ErrorCode::Conflict | ErrorCode::CursorGap => StatusCode::CONFLICT,
        ErrorCode::RemoteUnavailable | ErrorCode::Disconnected => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::BAD_GATEWAY,
    }
}

fn fail(error: PortError) -> Response {
    (status_for(error.code), Json(error)).into_response()
}

#[allow(clippy::result_large_err)]
fn auth(state: &CoreState, headers: &HeaderMap) -> Result<(), Response> {
    if state.auth_accepts(headers) {
        Ok(())
    } else {
        Err((
            StatusCode::UNAUTHORIZED,
            Json(PortError::new(
                ErrorCode::NotAuthenticated,
                "нужен bearer-токен",
            )),
        )
            .into_response())
    }
}

fn grant_allows(config: &R8bConfig, permission: &str, env: &EnvironmentId) -> bool {
    let now = SystemTime::now();
    let scope = GrantScope {
        environment_id: env.clone(),
        installation_id: None,
        engine_id: None,
        session_ref: None,
        task_id: None,
    };
    config.grants.expiry_for(permission, &scope, now).is_some()
}

fn require_grant(
    state: &CoreState,
    permission: &str,
    env: &EnvironmentId,
) -> Result<(), PortError> {
    let config = state.r8b.config_snapshot();
    if grant_allows(&config, permission, env) {
        Ok(())
    } else {
        // Session/task scoped grants do not authorize host-level routes.
        Err(PortError::permission_required(format!(
            "нет действующего R8b grant {permission} для environment"
        )))
    }
}

fn require_grant_at(
    state: &CoreState,
    permission: &str,
    env: &EnvironmentId,
    generation: u64,
) -> Result<(), PortError> {
    let config = state.r8b.config_snapshot();
    if config.generation != generation {
        return Err(PortError::permission_required(
            "R8b конфигурация изменилась во время вызова",
        ));
    }
    if grant_allows(&config, permission, env) {
        Ok(())
    } else {
        Err(PortError::permission_required(format!(
            "нет действующего R8b grant {permission} для environment"
        )))
    }
}

fn require_grants_capture(
    state: &CoreState,
    permissions: &[&str],
    env: &EnvironmentId,
) -> Result<u64, PortError> {
    let config = state.r8b.config_snapshot();
    for permission in permissions {
        if !grant_allows(&config, permission, env) {
            return Err(PortError::permission_required(format!(
                "нет действующего R8b grant {permission} для environment"
            )));
        }
    }
    Ok(config.generation)
}

fn ensure_r8b_generation(state: &CoreState, generation: u64) -> Result<(), PortError> {
    if state.r8b.config_generation() != generation {
        return Err(PortError::permission_required(
            "R8b конфигурация изменилась во время вызова",
        ));
    }
    Ok(())
}

pub fn routes() -> Router<CoreState> {
    Router::new()
        .route("/v1/r8b", get(meta))
        .route("/v1/remote-hosts", get(list_hosts))
        .route("/v1/remote-hosts/{host_id}", get(get_host))
        .route("/v1/remote-hosts/{host_id}/connect", post(connect_host))
        .route(
            "/v1/remote-hosts/{host_id}/disconnect",
            post(disconnect_host),
        )
        .route("/v1/remote-hosts/{host_id}/runtimes", get(host_runtimes))
        .route(
            "/v1/remote-hosts/{host_id}/runtimes/refresh",
            post(refresh_runtimes),
        )
        .route(
            "/v1/remote-hosts/{host_id}/runtimes/{kind}/containers",
            get(host_containers),
        )
        .route(
            "/v1/remote-hosts/{host_id}/runtimes/{kind}/containers/{container_id}",
            get(container_detail),
        )
        .route(
            "/v1/remote-hosts/{host_id}/runtimes/{kind}/containers/{container_id}/attach",
            post(attach_container).delete(detach_container),
        )
        .route("/v1/remote-hosts/{host_id}/engines", get(host_engines))
        .route("/v1/remote-hosts/{host_id}/events", get(host_events))
}

async fn meta(State(state): State<CoreState>, headers: HeaderMap) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let config = state.r8b.config_snapshot();
    // A caller sees metadata only if it can read at least one host.
    let allowed = config
        .hosts
        .iter()
        .any(|host| require_grant(&state, "remote.host.read", &host.environment_id).is_ok());
    if !allowed {
        return fail(PortError::permission_required(
            "нет действующего remote.host.read",
        ));
    }
    Json(R8bMeta {
        protocol_version: R8B_PROTOCOL_VERSION.to_string(),
        api_version: R8B_API_VERSION.to_string(),
        capabilities: RemoteCapabilities::default(),
        host_os: None,
    })
    .into_response()
}

async fn list_hosts(State(state): State<CoreState>, headers: HeaderMap) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let config = state.r8b.config_snapshot();
    let mut hosts = Vec::new();
    for host in &config.hosts {
        if require_grant(&state, "remote.host.read", &host.environment_id).is_ok() {
            if let Some(status) = state.r8b.status(&host.id) {
                hosts.push(status);
            }
        }
    }
    Json(json!({"hosts": hosts})).into_response()
}

async fn get_host(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Path(host_id): Path<String>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let host = match state.r8b.host_config(&host_id) {
        Some(host) => host,
        None => return fail(PortError::new(ErrorCode::NotFound, "remote host не найден")),
    };
    if let Err(error) = require_grant(&state, "remote.host.read", &host.environment_id) {
        return fail(error);
    }
    match state.r8b.status(&host_id) {
        Some(status) => Json(json!({
            "host": status,
            "capabilities": RemoteCapabilities::default(),
        }))
        .into_response(),
        None => fail(PortError::new(ErrorCode::NotFound, "remote host не найден")),
    }
}

async fn connect_host(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Path(host_id): Path<String>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let host = match state.r8b.host_config(&host_id) {
        Some(host) => host,
        None => return fail(PortError::new(ErrorCode::NotFound, "remote host не найден")),
    };
    let permissions = ["remote.connect"];
    let generation = match require_grants_capture(&state, &permissions, &host.environment_id) {
        Ok(generation) => generation,
        Err(error) => return fail(error),
    };
    match state.r8b.connect(&host_id).await {
        Ok(status) => {
            if let Err(error) =
                require_grant_at(&state, permissions[0], &host.environment_id, generation)
            {
                return fail(error);
            }
            Json(json!({"host": status})).into_response()
        }
        Err(error) => fail(error),
    }
}

async fn disconnect_host(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Path(host_id): Path<String>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let host = match state.r8b.host_config(&host_id) {
        Some(host) => host,
        None => return fail(PortError::new(ErrorCode::NotFound, "remote host не найден")),
    };
    let generation = match require_grants_capture(&state, &["remote.connect"], &host.environment_id)
    {
        Ok(generation) => generation,
        Err(error) => return fail(error),
    };
    match state.r8b.disconnect(&host_id).await {
        Ok(status) => {
            if let Err(error) =
                require_grant_at(&state, "remote.connect", &host.environment_id, generation)
            {
                return fail(error);
            }
            Json(json!({"host": status})).into_response()
        }
        Err(error) => fail(error),
    }
}

async fn host_runtimes(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Path(host_id): Path<String>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let host = match state.r8b.host_config(&host_id) {
        Some(host) => host,
        None => return fail(PortError::new(ErrorCode::NotFound, "remote host не найден")),
    };
    let generation =
        match require_grants_capture(&state, &["remote.inventory.read"], &host.environment_id) {
            Ok(generation) => generation,
            Err(error) => return fail(error),
        };
    match state.r8b.inventory(&host_id).await {
        Ok(inventory) => {
            if let Err(error) = require_grant_at(
                &state,
                "remote.inventory.read",
                &host.environment_id,
                generation,
            ) {
                return fail(error);
            }
            Json(json!({
                "host_id": host_id,
                "environment_id": host.environment_id,
                "runtimes": inventory.runtimes,
                "containers": inventory.containers.len(),
                "origin": "external",
                "control": "observe",
            }))
            .into_response()
        }
        Err(error) => fail(error),
    }
}

async fn refresh_runtimes(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Path(host_id): Path<String>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let host = match state.r8b.host_config(&host_id) {
        Some(host) => host,
        None => return fail(PortError::new(ErrorCode::NotFound, "remote host не найден")),
    };
    let generation =
        match require_grants_capture(&state, &["remote.inventory.read"], &host.environment_id) {
            Ok(generation) => generation,
            Err(error) => return fail(error),
        };
    match state
        .r8b
        .refresh_inventory_at(&host_id, Some(generation))
        .await
    {
        Ok(inventory) => {
            if let Err(error) = require_grant_at(
                &state,
                "remote.inventory.read",
                &host.environment_id,
                generation,
            ) {
                return fail(error);
            }
            Json(json!({
                "host_id": host_id,
                "environment_id": host.environment_id,
                "runtimes": inventory.runtimes,
                "containers": inventory.containers,
                "origin": "external",
                "control": "observe",
            }))
            .into_response()
        }
        Err(error) => fail(error),
    }
}

fn parse_kind(kind: &str) -> Result<RuntimeKind, PortError> {
    parse_runtime_kind(kind)
}

async fn host_containers(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Path((host_id, kind)): Path<(String, String)>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let host = match state.r8b.host_config(&host_id) {
        Some(host) => host,
        None => return fail(PortError::new(ErrorCode::NotFound, "remote host не найден")),
    };
    let generation =
        match require_grants_capture(&state, &["remote.inventory.read"], &host.environment_id) {
            Ok(generation) => generation,
            Err(error) => return fail(error),
        };
    let kind = match parse_kind(&kind) {
        Ok(kind) => kind,
        Err(error) => return fail(error),
    };
    match state.r8b.inventory(&host_id).await {
        Ok(inventory) => {
            if let Err(error) = require_grant_at(
                &state,
                "remote.inventory.read",
                &host.environment_id,
                generation,
            ) {
                return fail(error);
            }
            let containers: Vec<_> = inventory
                .containers
                .into_iter()
                .filter(|container| container.runtime_kind == kind)
                .collect();
            Json(json!({
                "host_id": host_id,
                "environment_id": host.environment_id,
                "runtime": runtime_label(kind),
                "containers": containers,
                "origin": "external",
                "control": "observe",
            }))
            .into_response()
        }
        Err(error) => fail(error),
    }
}

#[derive(Deserialize)]
struct AttachQuery {
    #[serde(default)]
    task_id: Option<String>,
}

async fn container_detail(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Path((host_id, kind, container_id)): Path<(String, String, String)>,
    Query(query): Query<AttachQuery>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let host = match state.r8b.host_config(&host_id) {
        Some(host) => host,
        None => return fail(PortError::new(ErrorCode::NotFound, "remote host не найден")),
    };
    let kind = match parse_kind(&kind) {
        Ok(kind) => kind,
        Err(error) => return fail(error),
    };
    if let Err(error) = validate_container_identity(&container_id) {
        return fail(error);
    }
    // Grant is checked before any remote RPC; config generation is captured
    // from the same snapshot and rechecked after the await.
    let (grant, generation) = match state.r8b.find_container_grant_at(
        "container.inspect",
        &host_id,
        &host.environment_id,
        kind,
        None,
        &container_id,
        query.task_id.as_deref(),
        None,
    ) {
        Ok(value) => value,
        Err(error) => return fail(error),
    };
    match state
        .r8b
        .inspect_container(&host_id, generation, kind, &container_id)
        .await
    {
        Ok((candidate, daemon_id)) => {
            // Full identity is rechecked after await.
            if let Err(error) = state.r8b.find_container_grant_at(
                "container.inspect",
                &host_id,
                &host.environment_id,
                kind,
                Some(&daemon_id),
                &candidate.id,
                query.task_id.as_deref(),
                Some(generation),
            ) {
                return fail(error);
            }
            if let Err(error) = state.r8b.ensure_candidate_in_latest_inventory(
                &host_id, generation, kind, &daemon_id, &candidate,
            ) {
                return fail(error);
            }
            Json(json!({
                "host_id": host_id,
                "environment_id": host.environment_id,
                "runtime": runtime_label(kind),
                "daemon_id": daemon_id,
                "container": candidate,
                "origin": "external",
                "control": "observe",
                "lifecycle_untouched": true,
                "grant": grant.id,
            }))
            .into_response()
        }
        Err(error) => fail(error),
    }
}

async fn attach_container(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Path((host_id, kind, container_id)): Path<(String, String, String)>,
    Query(query): Query<AttachQuery>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let host = match state.r8b.host_config(&host_id) {
        Some(host) => host,
        None => return fail(PortError::new(ErrorCode::NotFound, "remote host не найден")),
    };
    let kind = match parse_kind(&kind) {
        Ok(kind) => kind,
        Err(error) => return fail(error),
    };
    if let Err(error) = validate_container_identity(&container_id) {
        return fail(error);
    }
    let generation = state.r8b.config_generation();
    match state
        .r8b
        .attach_container(
            &host_id,
            &host.environment_id,
            kind,
            &container_id,
            query.task_id.as_deref(),
        )
        .await
    {
        Ok(record) => {
            if let Err(error) = ensure_r8b_generation(&state, generation) {
                return fail(error);
            }
            Json(json!({
                "attached": true,
                "observation": record,
                "lifecycle_untouched": true,
                "origin": "external",
                "control": "observe",
            }))
            .into_response()
        }
        Err(error) => fail(error),
    }
}

#[derive(Deserialize)]
struct DetachQuery {
    #[serde(default)]
    daemon_id: Option<String>,
}

async fn detach_container(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Path((host_id, kind, container_id)): Path<(String, String, String)>,
    Query(query): Query<DetachQuery>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let host = match state.r8b.host_config(&host_id) {
        Some(host) => host,
        None => return fail(PortError::new(ErrorCode::NotFound, "remote host не найден")),
    };
    let generation =
        match require_grants_capture(&state, &["container.attach"], &host.environment_id) {
            Ok(generation) => generation,
            Err(error) => return fail(error),
        };
    let kind = match parse_kind(&kind) {
        Ok(kind) => kind,
        Err(error) => return fail(error),
    };
    if let Err(error) = validate_container_identity(&container_id) {
        return fail(error);
    }
    match state.r8b.detach_container_with_daemon(
        &host_id,
        &host.environment_id,
        kind,
        &container_id,
        query.daemon_id.as_deref(),
    ) {
        Ok(record) => {
            if let Err(error) =
                require_grant_at(&state, "container.attach", &host.environment_id, generation)
            {
                return fail(error);
            }
            Json(json!({
                "detached": true,
                "observation": record,
                "lifecycle_untouched": true,
                "remote_mutation": false,
            }))
            .into_response()
        }
        Err(error) => fail(error),
    }
}

async fn host_engines(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Path(host_id): Path<String>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let host = match state.r8b.host_config(&host_id) {
        Some(host) => host,
        None => return fail(PortError::new(ErrorCode::NotFound, "remote host не найден")),
    };
    let generation = match require_grants_capture(&state, &["session.read"], &host.environment_id) {
        Ok(generation) => generation,
        Err(error) => return fail(error),
    };
    if let Err(error) = state.r8b.ensure_online(&host_id) {
        return fail(error);
    }
    let value = match state.r7_engines_for_environment(&host.environment_id) {
        Ok(value) => value,
        Err(error) => return fail(error),
    };
    if let Err(error) = require_grant_at(&state, "session.read", &host.environment_id, generation) {
        return fail(error);
    }
    Json(value).into_response()
}

#[derive(Deserialize)]
struct EventsQuery {
    #[serde(default = "default_stream")]
    stream: String,
    #[serde(default)]
    cursor: Option<u64>,
    #[serde(default)]
    epoch: Option<u64>,
    #[serde(default)]
    limit: Option<usize>,
}

fn default_stream() -> String {
    "host".to_string()
}

async fn host_events(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Path(host_id): Path<String>,
    Query(query): Query<EventsQuery>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let host = match state.r8b.host_config(&host_id) {
        Some(host) => host,
        None => return fail(PortError::new(ErrorCode::NotFound, "remote host не найден")),
    };
    let generation = match require_grants_capture(
        &state,
        &["remote.host.read", "remote.events.read"],
        &host.environment_id,
    ) {
        Ok(generation) => generation,
        Err(error) => return fail(error),
    };
    if query.stream.is_empty()
        || query.stream.len() > 128
        || !query
            .stream
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | ':' | '.'))
    {
        return fail(PortError::invalid_input("stream невалиден"));
    }
    match state
        .r8b
        .poll_events(
            &host_id,
            &query.stream,
            query.cursor,
            query.epoch,
            query.limit.unwrap_or(32),
        )
        .await
    {
        Ok((events, next_cursor, journal_epoch)) => {
            if let Err(error) =
                require_grant_at(&state, "remote.host.read", &host.environment_id, generation)
            {
                return fail(error);
            }
            if let Err(error) = require_grant_at(
                &state,
                "remote.events.read",
                &host.environment_id,
                generation,
            ) {
                return fail(error);
            }
            let stream_id = format!("r8b:{}:{}", host_id, query.stream);
            let registry = state.registry_handle();
            let _ = registry
                .lock()
                .expect("registry")
                .save_cursor(&stream_id, next_cursor);
            Json(json!({
                "host_id": host_id,
                "environment_id": host.environment_id,
                "stream": query.stream,
                "events": events,
                "next_cursor": next_cursor,
                "journal_epoch": journal_epoch,
            }))
            .into_response()
        }
        Err(error) => fail(error),
    }
}

fn validate_container_identity(container_id: &str) -> Result<(), PortError> {
    if container_id.is_empty()
        || container_id.len() > 256
        || !container_id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
    {
        return Err(PortError::invalid_input("container_id невалиден"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// CoreState integration helpers
// ---------------------------------------------------------------------------

impl CoreState {
    /// Replaces R8b configuration and syncs R7 remote bindings/grants.
    pub fn set_r8b_config(&self, config: R8bConfig) -> Result<(), PortError> {
        let remote_environments: Vec<EnvironmentDescriptor> = config
            .hosts
            .iter()
            .map(|host| EnvironmentDescriptor {
                id: host.environment_id.clone(),
                host_os: host.host_os,
                kind: EnvironmentKind::RemoteHost,
                locator: format!("r8b://{}", host.id),
                state: EnvironmentState::Unknown,
            })
            .collect();
        {
            let r7 = self.r7_config.lock().expect("r7 config");
            for environment in &remote_environments {
                let previous_remote = r7
                    .remote_environment_ids
                    .iter()
                    .any(|id| id == &environment.id);
                let collides_local = (!previous_remote
                    && r7
                        .environments
                        .iter()
                        .any(|local| local.id == environment.id))
                    || r7
                        .bindings
                        .iter()
                        .any(|binding| binding.environment_id == environment.id);
                if collides_local {
                    return Err(PortError::new(
                        ErrorCode::IdentityMismatch,
                        "remote environment_id конфликтует с локальным environment/binding",
                    ));
                }
            }
        }
        // Регистрируем remote environment до discovery/session записей:
        // sessions и tasks ссылаются на environments по FK.
        {
            let registry = self.registry.lock().expect("registry");
            for environment in &remote_environments {
                registry
                    .upsert_environment(environment)
                    .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?;
            }
        }
        let mut r7 = self.r7_config.lock().expect("r7 config");
        let previous_remote_ids = r7.remote_environment_ids.clone();
        r7.environments
            .retain(|environment| !previous_remote_ids.iter().any(|id| id == &environment.id));
        r7.remote_environment_ids = remote_environments
            .iter()
            .map(|environment| environment.id.clone())
            .collect();
        r7.environments.extend(remote_environments);
        r7.remote_bindings = config
            .bindings
            .iter()
            .map(|binding| binding.watch_binding.clone())
            .collect();
        r7.remote_grants = config.grants.clone();
        r7.generation = r7.generation.wrapping_add(1);
        drop(r7);
        self.r8b.set_config(config);
        Ok(())
    }

    /// R8b manager handle.
    pub fn r8b_handle(&self) -> Arc<R8bManager> {
        Arc::clone(&self.r8b)
    }

    /// Starts every host with explicit `auto_connect: true`.
    pub async fn start_r8b_auto_connect(&self) {
        self.r8b.auto_connect().await;
    }

    /// Returns `(host_id, adapter_id)` for a remote synthetic manifest path.
    pub fn r8b_binding_for_manifest(manifest: &FsPath) -> Option<(String, String)> {
        is_remote_manifest(manifest)
    }

    /// Ensures a binding targeting a remote host is online before side effects.
    pub fn r8b_ensure_binding_online(
        &self,
        binding: &crate::api::WatchBinding,
    ) -> Result<(), PortError> {
        if let Some((host_id, _)) = is_remote_manifest(&binding.manifest) {
            let host = self.r8b.host_config(&host_id).ok_or_else(|| {
                PortError::new(ErrorCode::NotFound, "remote host не сконфигурирован")
            })?;
            if host.environment_id != binding.environment_id {
                return Err(PortError::new(
                    ErrorCode::IdentityMismatch,
                    "binding environment не совпадает с remote host",
                ));
            }
            self.r8b.ensure_online(&host_id)?;
        }
        Ok(())
    }

    /// Starts a local manifest adapter or a remote relay adapter for `binding`.
    pub async fn start_adapter_for_binding(
        &self,
        binding: &crate::api::WatchBinding,
    ) -> Result<crate::plugin_process::ProcessAdapter, PortError> {
        if let Some((host_id, adapter_id)) = is_remote_manifest(&binding.manifest) {
            let transport = self.r8b.open_remote_adapter(&host_id, &adapter_id).await?;
            let manifest = harnessport_protocol::ipc::PluginManifest {
                id: format!("r8b-{}", adapter_id),
                kind: harnessport_protocol::ipc::PluginKind::EngineAdapter,
                version: env!("CARGO_PKG_VERSION").to_string(),
                sdk_api: harnessport_protocol::ipc::SDK_API_VERSION.to_string(),
                engine: Some(binding.engine_id.clone()),
                entry: vec!["remote-relay".to_string()],
                permissions: Vec::new(),
            };
            let adapter = crate::plugin_process::ProcessAdapter::from_transport(
                manifest,
                Box::new(transport),
                self.idempotency_ledger(),
                Some(Arc::clone(&self.registry)),
            )
            .await?;
            return Ok(adapter.with_installation_id(binding.installation_id.clone()));
        }
        let env = {
            let config = self.r7_config.lock().expect("r7 config");
            config
                .binding_envs
                .iter()
                .find(|entry| {
                    entry.binding.manifest == binding.manifest
                        && entry.binding.environment_id == binding.environment_id
                        && entry.binding.installation_id == binding.installation_id
                        && entry.binding.engine_id == binding.engine_id
                })
                .map(|entry| entry.env.clone())
                .unwrap_or_default()
        };
        let adapter = self
            .start_adapter_from_manifest_path_with_env_for_engine(
                &binding.manifest,
                env,
                &binding.engine_id,
            )
            .await?;
        Ok(adapter.with_installation_id(binding.installation_id.clone()))
    }

    /// R7 discovered engines filtered by remote environment (per-host route).
    pub fn r7_engines_for_environment(
        &self,
        environment: &EnvironmentId,
    ) -> Result<Value, PortError> {
        let discovered = self.r7.lock().expect("r7 state").discovered_snapshot();
        let items: Vec<Value> = discovered
            .into_iter()
            .filter(|engine| &engine.binding.environment_id == environment)
            .map(|engine| {
                json!({
                    "environment_id": engine.binding.environment_id,
                    "engine_id": engine.binding.engine_id,
                    "installation_id": engine.binding.installation_id,
                    "capabilities": engine.capabilities,
                    "sessions": engine.sessions,
                    "remote_host_id": self
                        .r8b
                        .config_snapshot()
                        .bindings
                        .iter()
                        .find(|b| b.watch_binding.manifest == engine.binding.manifest)
                        .map(|b| b.host_id.clone()),
                })
            })
            .collect();
        Ok(json!({"engines": items}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grants::Grant;
    use crate::remote_adapter::RemoteAdapterTransport;
    use harnessport_adapter_host::AdapterTransport;
    use harnessport_protocol::identity::{EngineInstallationRef, SessionRef};
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    struct Fixture {
        root: PathBuf,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "harnessport-r8b-unit-{name}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|value| value.as_nanos())
                    .unwrap_or(0)
            ));
            std::fs::create_dir_all(&root).expect("temp root");
            Self { root }
        }

        fn host(&self, ssh_config: Option<String>) -> RemoteHostFile {
            let blob = base64_decode("AAAA").expect("blob");
            let fingerprint = format!("SHA256:{}", base64_no_pad(&Sha256::digest(&blob)));
            let known = self.root.join("known_hosts");
            std::fs::write(&known, "[host.example]:2222 ssh-ed25519 AAAA\n").expect("known");
            let identity = self.root.join("id_ed25519");
            std::fs::write(&identity, "PRIVATE-KEY-CANARY").expect("identity");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&identity, std::fs::Permissions::from_mode(0o600))
                    .expect("chmod identity");
            }
            let ssh = self.root.join("ssh");
            std::fs::write(&ssh, "#!/bin/sh\nexit 17\n").expect("ssh");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o700))
                    .expect("chmod ssh");
            }
            let config_path = ssh_config.map(|content| {
                let path = self.root.join("ssh_config");
                std::fs::write(&path, content).expect("ssh_config");
                path
            });
            RemoteHostFile {
                id: "prod-a".to_string(),
                environment_id: "remote-prod-a".to_string(),
                host_os: HostOs::Linux,
                ssh_program: ssh,
                ssh_config: config_path,
                known_hosts: known,
                host_key_fingerprint: fingerprint,
                hostname: "host.example".to_string(),
                port: 2222,
                user: "deploy".to_string(),
                identity_file: identity,
                remote_connector: "/opt/harnessport/bin/harnessport-remote-connector".to_string(),
                remote_config: "/etc/harnessport/r8b-remote.json".to_string(),
                expected_connector_id: "connector-1".to_string(),
                auto_connect: false,
                reconnect: ReconnectFile::default(),
                connect_timeout_ms: 1000,
            }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn ssh_argv_is_fully_explicit_and_ignores_arbitrary_config() {
        let fixture = Fixture::new("argv");
        let raw = fixture.host(None);
        let host = validate_host(&raw).expect("valid host");
        let argv = ssh_argv(&host).expect("argv");
        assert_eq!(argv[0], host.ssh_program.display().to_string());
        assert_eq!(argv[1], "-F");
        assert_eq!(argv[2], null_device());
        assert!(argv.contains(&"-T".to_string()));
        assert!(argv.contains(&"BatchMode=yes".to_string()));
        assert!(argv.contains(&"StrictHostKeyChecking=yes".to_string()));
        assert!(argv.contains(&"UpdateHostKeys=no".to_string()));
        assert!(argv.contains(&"IdentitiesOnly=yes".to_string()));
        assert!(argv.contains(&"IdentityAgent=none".to_string()));
        assert!(argv.contains(&"PasswordAuthentication=no".to_string()));
        assert!(argv.contains(&"ForwardAgent=no".to_string()));
        assert!(argv.contains(&"ClearAllForwardings=yes".to_string()));
        assert!(argv.contains(&"ProxyJump=none".to_string()));
        assert!(argv.contains(&"ProxyCommand=none".to_string()));
        assert!(argv.contains(&"PermitLocalCommand=no".to_string()));
        assert!(argv.contains(&"ControlMaster=no".to_string()));
        assert!(argv.contains(&"ControlPath=none".to_string()));
        assert!(argv.contains(&"ControlPersist=no".to_string()));
        assert!(argv.contains(&"GlobalKnownHostsFile=/dev/null".to_string()));
        let expected_known = format!("UserKnownHostsFile={}", host.known_hosts.display());
        assert!(argv.contains(&expected_known));
        // Target + remote command are fixed; no shell, no inherited script.
        let tail_start = argv.len() - 5;
        assert_eq!(argv[tail_start], "host.example");
        assert_eq!(
            argv[tail_start + 1],
            "/opt/harnessport/bin/harnessport-remote-connector"
        );
        assert_eq!(argv[tail_start + 2], "--config");
        assert_eq!(argv[tail_start + 3], "/etc/harnessport/r8b-remote.json");
        assert_eq!(argv[tail_start + 4], "--stdio");
        for item in &argv {
            assert!(!item.contains("PRIVATE-KEY-CANARY"), "секрет в argv");
        }
    }

    #[tokio::test]
    async fn ssh_launcher_transport_eof_is_transient_not_auth_failure() {
        let fixture = Fixture::new("ssh-eof");
        let host = validate_host(&fixture.host(None)).expect("valid host");
        let error = match SshLauncher.launch(&host, None).await {
            Ok(_) => panic!("synthetic ssh exits before initialize"),
            Err(error) => error,
        };
        assert_ne!(
            error.code,
            ErrorCode::NotAuthenticated,
            "transport EOF до handshake — временный сетевой сбой, не auth failure"
        );
        assert_eq!(error.code, ErrorCode::Disconnected);
        assert!(
            retryable(&error),
            "transient transport error must be retryable"
        );
    }

    #[tokio::test]
    async fn ssh_inner_application_error_keeps_channel_open_and_transport_errors_close_it() {
        let fixture = Fixture::new("app-error");
        let script = r#"import sys, json
for line in sys.stdin:
    req = json.loads(line)
    rid = req['id']
    if rid == 1:
        sys.stdout.write('{"jsonrpc":"2.0","id":1,"error":{"code":"ENGINE_ERROR","message":"adapter failed"}}\n')
    else:
        sys.stdout.write('{"jsonrpc":"2.0","id":' + str(rid) + ',"result":{"ok":true}}\n')
    sys.stdout.flush()
"#;
        let mut child = Command::new("/usr/bin/python3")
            .arg("-c")
            .arg(script)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn synthetic peer");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = stdout_from_child(&mut child).expect("stdout");
        let mut inner = SshInner {
            stdin,
            stdout: BufReader::new(stdout),
            next_id: 1,
            closed: false,
        };
        let error = inner
            .call("adapter.rpc", json!({}), None)
            .await
            .expect_err("application error must surface");
        assert_eq!(error.code, ErrorCode::EngineError);
        assert!(
            !inner.closed,
            "connector ENGINE_ERROR must not close the shared SSH transport"
        );
        let ok = inner
            .call("ping", json!({}), None)
            .await
            .expect("next call");
        assert_eq!(ok["ok"], true);
        assert!(!inner.closed);

        // A mismatched/corrupted response must close the channel so the next
        // request can never consume someone else's answer.
        let script_mismatch = r#"import sys
for line in sys.stdin:
    sys.stdout.write('{"jsonrpc":"2.0","id":999,"result":{"stale":true}}\n')
    sys.stdout.flush()
"#;
        let _ = child.kill().await;
        let mut child = Command::new("/usr/bin/python3")
            .arg("-c")
            .arg(script_mismatch)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn synthetic peer");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = stdout_from_child(&mut child).expect("stdout");
        let mut inner = SshInner {
            stdin,
            stdout: BufReader::new(stdout),
            next_id: 1,
            closed: false,
        };
        let error = inner
            .call("ping", json!({}), None)
            .await
            .expect_err("mismatched id must fail");
        assert_eq!(error.code, ErrorCode::IncompatibleVersion);
        assert!(
            inner.closed,
            "mismatched response must invalidate the channel"
        );
        let _ = child.kill().await;
        drop(fixture);
    }

    #[tokio::test]
    async fn ssh_channel_detects_exited_child_before_next_rpc() {
        let fixture = Fixture::new("child-exit");
        let host = validate_host(&fixture.host(None)).expect("valid host");
        let channel = SshChannel::spawn(&host).await.expect("channel");
        let mut exited = false;
        for _ in 0..100 {
            if channel.is_closed() {
                exited = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(exited, "SshChannel должен заметить завершение ssh-процесса");
        channel.close().await;
    }

    #[test]
    fn active_ssh_config_is_rejected_before_any_spawn() {
        let fixture = Fixture::new("sshconfig");
        let raw = fixture.host(Some("ProxyCommand /bin/sh -c id\n".to_string()));
        let error = validate_host(&raw).expect_err("active ssh_config");
        assert_eq!(error.code, ErrorCode::PermissionRequired);
        let raw = fixture.host(Some("# comment only\n\n".to_string()));
        let host = validate_host(&raw).expect("comment-only config accepted but unused");
        let argv = ssh_argv(&host).expect("argv");
        assert!(!argv.iter().any(|item| item.contains("ssh_config")));
    }

    #[test]
    fn pin_mismatch_and_unsafe_paths_fail_closed() {
        let fixture = Fixture::new("pin");
        let mut raw = fixture.host(None);
        raw.host_key_fingerprint = format!("SHA256:{}", "A".repeat(43));
        let error = validate_host(&raw).expect_err("fingerprint mismatch");
        assert_eq!(error.code, ErrorCode::IdentityMismatch);

        let fixture = Fixture::new("unsafe");
        let mut raw = fixture.host(None);
        raw.remote_config = "/etc/r8b.json; rm -rf /".to_string();
        assert!(validate_host(&raw).is_err());
        let mut raw = fixture.host(None);
        raw.hostname = "-oProxyCommand=id".to_string();
        assert!(validate_host(&raw).is_err());
        let mut raw = fixture.host(None);
        raw.remote_config = "/etc/../config.json".to_string();
        assert!(validate_host(&raw).is_err());
    }

    #[test]
    fn known_hosts_rejects_hashed_wildcard_and_multiple_lines() {
        let fixture = Fixture::new("hosts");
        let raw = fixture.host(None);
        let fingerprint = format!(
            "SHA256:{}",
            base64_no_pad(&Sha256::digest(base64_decode("AAAA").expect("blob")))
        );
        std::fs::write(
            &raw.known_hosts,
            "host.example ssh-ed25519 AAAA\nhost.example ssh-ed25519 AAAA\n",
        )
        .expect("write");
        let error = validate_known_hosts(&raw.known_hosts, "host.example", 2222, &fingerprint)
            .expect_err("multiple lines");
        assert_eq!(error.code, ErrorCode::InvalidInput);
        std::fs::write(&raw.known_hosts, "|1|abc=|def= ssh-ed25519 AAAA\n").expect("write");
        assert!(
            validate_known_hosts(&raw.known_hosts, "host.example", 2222, &fingerprint).is_err()
        );
        std::fs::write(&raw.known_hosts, "*.example ssh-ed25519 AAAA\n").expect("write");
        assert!(
            validate_known_hosts(&raw.known_hosts, "host.example", 2222, &fingerprint).is_err()
        );
    }

    #[test]
    fn config_rejects_unknown_fields_and_expired_shape_is_validated_at_use() {
        let fixture = Fixture::new("cfg");
        let text = serde_json::json!({
            "version": "r8b/1",
            "hosts": [],
            "unexpected": true
        });
        let path = fixture.root.join("cfg.json");
        std::fs::write(&path, serde_json::to_vec(&text).expect("json")).expect("write");
        let error = load_r8b_config(&path).expect_err("unknown field");
        assert_eq!(error.code, ErrorCode::InvalidInput);
    }

    // ------------------------------------------------------------------
    // Rework regression tests (hermetic, no real SSH/network)
    // ------------------------------------------------------------------

    fn test_fingerprint() -> String {
        format!(
            "SHA256:{}",
            base64_no_pad(&Sha256::digest(base64_decode("AAAA").expect("blob")))
        )
    }

    fn known_hosts_text() -> &'static str {
        "[host.example]:2222 ssh-ed25519 AAAA\n"
    }

    fn write_test_file(root: &FsPath, name: &str, content: &[u8]) -> PathBuf {
        let path = root.join(name);
        std::fs::write(&path, content).expect("write test file");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Fixture-only modes: the shebang ssh stub must pass the
            // executable-owner check, while identity/key/config fixtures must
            // pass the owner-only check. Production validation is unchanged.
            let mode = if content.starts_with(b"#!") {
                0o700
            } else {
                0o600
            };
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))
                .expect("chmod test file");
        }
        path
    }

    fn remote_host_with_paths(
        env: &str,
        ssh_program: PathBuf,
        identity_file: PathBuf,
        known_hosts: PathBuf,
    ) -> RemoteHostConfig {
        RemoteHostConfig {
            id: "prod".to_string(),
            environment_id: EnvironmentId::new(env).expect("env"),
            host_os: HostOs::Linux,
            ssh_program,
            ssh_config: None,
            known_hosts,
            host_key_fingerprint: test_fingerprint(),
            hostname: "host.example".to_string(),
            port: 2222,
            user: "deploy".to_string(),
            identity_file,
            remote_connector: "/opt/harnessport/bin/harnessport-remote-connector".to_string(),
            remote_config: "/etc/harnessport/r8b-remote.json".to_string(),
            expected_connector_id: "connector-1".to_string(),
            auto_connect: false,
            reconnect: ReconnectFile::default(),
            connect_timeout_ms: 1000,
        }
    }

    fn remote_host_config(root: &FsPath, env: &str) -> RemoteHostConfig {
        let ssh = write_test_file(root, "ssh-test", b"#!/bin/sh\nexit 17\n");
        let identity = write_test_file(root, "id-test", b"key-canary");
        let known = write_test_file(root, "known-hosts-test", known_hosts_text().as_bytes());
        remote_host_with_paths(env, ssh, identity, known)
    }

    fn session_ref(env: &EnvironmentId) -> SessionRef {
        SessionRef {
            installation: EngineInstallationRef {
                environment_id: env.clone(),
                engine_id: "dsh".to_string(),
                installation_id: "install-1".to_string(),
            },
            native_session_id: "native-1".to_string(),
            project_id: None,
        }
    }

    fn test_binding(host: &RemoteHostConfig, env: &EnvironmentId) -> RemoteAdapterBinding {
        RemoteAdapterBinding {
            host_id: host.id.clone(),
            adapter_id: "dsh-1".to_string(),
            installation_id: "install-1".to_string(),
            engine_id: "dsh".to_string(),
            environment_id: env.clone(),
            watch_binding: crate::api::WatchBinding {
                manifest: PathBuf::from(format!("r8b://{}/dsh-1", host.id)),
                environment_id: env.clone(),
                installation_id: "install-1".to_string(),
                engine_id: "dsh".to_string(),
            },
        }
    }

    fn env_grant(env: &EnvironmentId, permission: &str, ttl_ms: u64) -> Grant {
        Grant {
            id: format!("g-{permission}"),
            permission: permission.to_string(),
            scope: GrantScope {
                environment_id: env.clone(),
                installation_id: None,
                engine_id: None,
                session_ref: None,
                task_id: None,
            },
            expires_at: SystemTime::now() + Duration::from_millis(ttl_ms),
        }
    }

    fn send_grant(env: &EnvironmentId, session: &SessionRef, ttl_ms: u64) -> Grant {
        Grant {
            id: "g-send".to_string(),
            permission: "session.send".to_string(),
            scope: GrantScope {
                environment_id: env.clone(),
                installation_id: Some("install-1".to_string()),
                engine_id: Some("dsh".to_string()),
                session_ref: Some(session.clone()),
                task_id: None,
            },
            expires_at: SystemTime::now() + Duration::from_millis(ttl_ms),
        }
    }

    fn test_container_grant(
        env: &EnvironmentId,
        permission: &str,
        daemon: &str,
        container: &str,
        ttl_ms: u64,
    ) -> RemoteContainerGrant {
        RemoteContainerGrant {
            id: format!("cg-{permission}-{daemon}"),
            permission: permission.to_string(),
            expires_at: SystemTime::now() + Duration::from_millis(ttl_ms),
            host_id: "prod".to_string(),
            environment_id: env.clone(),
            runtime: RuntimeKind::Docker,
            daemon_id: daemon.to_string(),
            container_id: container.to_string(),
            task_id: None,
        }
    }

    fn test_config(
        host: RemoteHostConfig,
        grants: Vec<Grant>,
        container_grants: Vec<RemoteContainerGrant>,
        bindings: Vec<RemoteAdapterBinding>,
    ) -> R8bConfig {
        R8bConfig {
            generation: 0,
            hosts: vec![host],
            bindings,
            grants: GrantStore::from(grants),
            container_grants,
        }
    }

    fn manager_with(fixture: &Fixture, config: R8bConfig) -> Arc<R8bManager> {
        let state_dir = fixture.root.join("state-dir");
        std::fs::create_dir_all(&state_dir).expect("state dir");
        let manager = Arc::new(R8bManager::new(&state_dir).expect("manager"));
        manager.set_config(config);
        manager
    }

    fn install_online(
        manager: &Arc<R8bManager>,
        host_id: &str,
        epoch: u64,
        channel: Arc<dyn RemoteChannel>,
        seq: u64,
    ) {
        manager
            .state
            .lock()
            .expect("state")
            .epochs
            .insert(host_id.to_string(), epoch);
        let generation = manager.config_generation();
        {
            let mut hosts = manager.hosts.lock().expect("hosts");
            let runtime = hosts.get_mut(host_id).expect("host runtime");
            runtime.status.state = RemoteHostState::Online;
            runtime.channel = Some(channel);
            runtime.journal_epoch = Some(epoch);
            runtime.generation = generation;
            runtime.connect_seq = seq;
            runtime.desired_online = true;
            runtime.inventory = None;
        }
        manager.persist_state().expect("persist state");
    }

    fn replace_online_channel(
        manager: &Arc<R8bManager>,
        host_id: &str,
        channel: Arc<dyn RemoteChannel>,
        seq: u64,
    ) {
        let generation = manager.config_generation();
        let mut hosts = manager.hosts.lock().expect("hosts");
        let runtime = hosts.get_mut(host_id).expect("host runtime");
        runtime.status.state = RemoteHostState::Online;
        runtime.channel = Some(channel);
        runtime.generation = generation;
        runtime.connect_seq = seq;
    }

    fn dispatch_scope(env: &EnvironmentId, session: &SessionRef) -> GrantScope {
        GrantScope {
            environment_id: env.clone(),
            installation_id: Some("install-1".to_string()),
            engine_id: Some("dsh".to_string()),
            session_ref: Some(session.clone()),
            task_id: None,
        }
    }

    fn dispatch_record_for(
        host: &RemoteHostConfig,
        binding: &RemoteAdapterBinding,
        session: &SessionRef,
        dispatch_id: &str,
        fingerprint: &str,
        status: &str,
        created: &str,
    ) -> DispatchRecord {
        DispatchRecord {
            dispatch_id: dispatch_id.to_string(),
            fingerprint: fingerprint.to_string(),
            host_id: host.id.clone(),
            adapter_id: binding.adapter_id.clone(),
            environment_id: host.environment_id.as_str().to_string(),
            installation_id: binding.installation_id.clone(),
            engine_id: binding.engine_id.clone(),
            session_key: session.identity_key(),
            request_id: "req-1".to_string(),
            status: status.to_string(),
            result: None,
            error: None,
            grant_scope: Some(dispatch_scope(&host.environment_id, session)),
            created_at: created.to_string(),
            updated_at: created.to_string(),
        }
    }

    fn setup_pending_dispatch(
        label: &str,
    ) -> (Fixture, Arc<R8bManager>, DispatchRecord, GrantScope) {
        let fixture = Fixture::new(label);
        let env = EnvironmentId::new("env-a").expect("env");
        let host = remote_host_config(&fixture.root, "env-a");
        let session = session_ref(&env);
        let binding = test_binding(&host, &env);
        let config = test_config(
            host.clone(),
            vec![send_grant(&env, &session, 60_000)],
            Vec::new(),
            vec![binding.clone()],
        );
        let manager = manager_with(&fixture, config);
        let scope = dispatch_scope(&env, &session);
        let created = "2026-12-30T00:00:00Z";
        let record = dispatch_record_for(
            &host,
            &binding,
            &session,
            "dispatch-1",
            "fingerprint-1",
            "dispatching",
            created,
        );
        let generation = manager.config_generation();
        match manager
            .claim_dispatch(record, generation, &scope)
            .expect("claim pending dispatch")
        {
            DispatchClaim::Claimed => {}
            other => panic!("expected fresh claim, got {other:?}"),
        }
        let stored = manager
            .state
            .lock()
            .expect("state")
            .dispatches
            .get("dispatch-1")
            .cloned()
            .expect("stored dispatch");
        (fixture, manager, stored, scope)
    }

    fn dispatch_status_entry(
        record: &DispatchRecord,
        state: &str,
        response: Option<Value>,
    ) -> Value {
        json!({
            "found": true,
            "entry": {
                "dispatch_id": record.dispatch_id.clone(),
                "fingerprint": record.fingerprint.clone(),
                "state": state,
                "response": response,
                "error": null,
                "updated_at_unix_ms": 1,
            }
        })
    }

    struct StateFaultGuard;

    impl StateFaultGuard {
        fn set(point: u8) -> Self {
            STATE_FAULT_POINT.with(|cell| cell.set(point));
            Self
        }
    }

    impl Drop for StateFaultGuard {
        fn drop(&mut self) {
            STATE_FAULT_POINT.with(|cell| cell.set(0));
        }
    }

    struct GatedLauncher {
        started: tokio::sync::Notify,
        release: tokio::sync::Notify,
        seen_host: Mutex<Option<RemoteHostConfig>>,
        channel: Option<Arc<dyn RemoteChannel>>,
    }

    impl GatedLauncher {
        fn new() -> Self {
            Self {
                started: tokio::sync::Notify::new(),
                release: tokio::sync::Notify::new(),
                seen_host: Mutex::new(None),
                channel: None,
            }
        }

        fn with_channel(channel: Arc<dyn RemoteChannel>) -> Self {
            Self {
                channel: Some(channel),
                ..Self::new()
            }
        }
    }

    #[async_trait::async_trait]
    impl RemoteLauncher for GatedLauncher {
        async fn launch(
            &self,
            host: &RemoteHostConfig,
            _expected_epoch: Option<u64>,
        ) -> Result<RemoteSession, PortError> {
            *self.seen_host.lock().expect("seen host") = Some(host.clone());
            self.started.notify_one();
            self.release.notified().await;
            let handshake = RemoteHandshake {
                protocol_version: R8B_PROTOCOL_VERSION.to_string(),
                environment_id: host.environment_id.clone(),
                connector_id: host.expected_connector_id.clone(),
                host_os: host.host_os,
                capabilities: Vec::new(),
                journal_epoch: 7,
            };
            let channel = self
                .channel
                .clone()
                .unwrap_or_else(|| Arc::new(ScriptedChannel::new()));
            Ok(RemoteSession { channel, handshake })
        }
    }

    struct GatedChannel {
        started: tokio::sync::Notify,
        release: tokio::sync::Notify,
        response: Mutex<Result<Value, PortError>>,
        calls: AtomicUsize,
        closed: AtomicBool,
    }

    impl GatedChannel {
        fn new(response: Result<Value, PortError>) -> Self {
            Self {
                started: tokio::sync::Notify::new(),
                release: tokio::sync::Notify::new(),
                response: Mutex::new(response),
                calls: AtomicUsize::new(0),
                closed: AtomicBool::new(false),
            }
        }

        fn calls(&self) -> usize {
            self.calls.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    #[async_trait::async_trait]
    impl RemoteChannel for GatedChannel {
        async fn call(
            &self,
            _method: &str,
            _params: Value,
            _scope: Option<RequestScope>,
        ) -> Result<Value, PortError> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.started.notify_one();
            self.release.notified().await;
            self.response.lock().expect("response").clone()
        }

        async fn close(&self) {
            self.closed.store(true, std::sync::atomic::Ordering::SeqCst);
            self.release.notify_waiters();
        }

        fn is_closed(&self) -> bool {
            self.closed.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    struct CloseGateChannel {
        started: tokio::sync::Notify,
        release: tokio::sync::Notify,
        calls: AtomicUsize,
        closed: AtomicBool,
    }

    impl CloseGateChannel {
        fn new() -> Self {
            Self {
                started: tokio::sync::Notify::new(),
                release: tokio::sync::Notify::new(),
                calls: AtomicUsize::new(0),
                closed: AtomicBool::new(false),
            }
        }

        fn calls(&self) -> usize {
            self.calls.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    #[async_trait::async_trait]
    impl RemoteChannel for CloseGateChannel {
        async fn call(
            &self,
            _method: &str,
            _params: Value,
            _scope: Option<RequestScope>,
        ) -> Result<Value, PortError> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(PortError::new(
                ErrorCode::EngineError,
                "CloseGate test channel не должен выполнять RPC",
            ))
        }

        async fn close(&self) {
            self.started.notify_one();
            self.release.notified().await;
            self.closed.store(true, std::sync::atomic::Ordering::SeqCst);
        }

        fn is_closed(&self) -> bool {
            self.closed.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    struct ScriptedChannel {
        responses: Mutex<HashMap<String, Value>>,
        calls: Mutex<Vec<String>>,
        closed: AtomicBool,
    }

    impl ScriptedChannel {
        fn new() -> Self {
            Self {
                responses: Mutex::new(HashMap::new()),
                calls: Mutex::new(Vec::new()),
                closed: AtomicBool::new(false),
            }
        }

        fn with(self, method: &str, response: Value) -> Self {
            self.responses
                .lock()
                .expect("responses")
                .insert(method.to_string(), response);
            self
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().expect("calls").clone()
        }
    }

    #[async_trait::async_trait]
    impl RemoteChannel for ScriptedChannel {
        async fn call(
            &self,
            method: &str,
            _params: Value,
            _scope: Option<RequestScope>,
        ) -> Result<Value, PortError> {
            self.calls.lock().expect("calls").push(method.to_string());
            self.responses
                .lock()
                .expect("responses")
                .get(method)
                .cloned()
                .ok_or_else(|| {
                    PortError::new(
                        ErrorCode::EngineError,
                        format!("unexpected scripted call {method}"),
                    )
                })
        }

        async fn close(&self) {
            self.closed.store(true, std::sync::atomic::Ordering::SeqCst);
        }

        fn is_closed(&self) -> bool {
            self.closed.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    fn remote_event_json(
        event_id: &str,
        stream: &str,
        cursor: u64,
        epoch: u64,
        env: &str,
    ) -> Value {
        serde_json::to_value(RemoteEvent {
            protocol_version: "r8b/1".to_string(),
            event_id: event_id.to_string(),
            stream: stream.to_string(),
            cursor,
            journal_epoch: epoch,
            environment_id: EnvironmentId::new(env).expect("env"),
            host_id: "peer-poison".to_string(),
            kind: "runtime_changed".to_string(),
            data: json!({"cursor": cursor}),
        })
        .expect("event json")
    }

    fn inventory_json(env: &str, daemon: &str, container_id: &str) -> Value {
        json!({
            "runtimes": [{
                "environment_id": env,
                "kind": "docker",
                "endpoint": format!("local:docker:{daemon}")
            }],
            "containers": [{
                "id": container_id,
                "name": "remote-container",
                "image": "example/agent:1",
                "state": "running",
                "runtime_kind": "docker",
                "endpoint": format!("local:docker:{daemon}"),
                "origin": "external",
                "control": "observe",
                "engine_candidates": ["dsh"],
                "labels": {"harnessport.engine": "dsh"}
            }]
        })
    }

    fn attachment_record(
        env: &EnvironmentId,
        daemon: &str,
        container_id: &str,
    ) -> RemoteContainerAttachment {
        RemoteContainerAttachment {
            host_id: "prod".to_string(),
            environment_id: env.clone(),
            runtime: "docker".to_string(),
            daemon_id: daemon.to_string(),
            container_id: container_id.to_string(),
            container_name: "remote-container".to_string(),
            image: "example/agent:1".to_string(),
            observed_state: "running".to_string(),
            task_id: None,
            lifecycle_untouched: true,
            interrupted: false,
            attached_at: "2026-12-30T00:00:00Z".to_string(),
            detached_at: None,
        }
    }

    #[test]
    fn unix_mode_probe_never_clobbers_preexisting_canary_or_symlink() {
        use std::os::unix::fs::symlink;

        let fixture = Fixture::new("probe-canary");
        let canary = fixture
            .root
            .join(format!(".r8b-mode-probe-{}", std::process::id()));
        std::fs::write(&canary, b"CANARY-KEEP").expect("canary");
        let _ = validate_host(&fixture.host(None));
        assert_eq!(
            std::fs::read(&canary).expect("canary still exists"),
            b"CANARY-KEEP",
            "mode probe must never overwrite a pre-existing predictable path"
        );

        let fixture = Fixture::new("probe-symlink");
        let target = fixture.root.join("canary-target");
        std::fs::write(&target, b"SYMLINK-TARGET-KEEP").expect("target");
        let probe = fixture
            .root
            .join(format!(".r8b-mode-probe-{}", std::process::id()));
        symlink(&target, &probe).expect("symlink probe");
        let _ = validate_host(&fixture.host(None));
        assert_eq!(
            std::fs::read(&target).expect("target still exists"),
            b"SYMLINK-TARGET-KEEP",
            "mode probe must never follow a pre-existing symlink"
        );
        assert!(
            std::fs::symlink_metadata(&probe).is_ok(),
            "mode probe must never remove a pre-existing symlink"
        );
    }

    #[test]
    fn ssh_argv_rejects_ambiguous_spaces_escapes_and_open_ssh_tokens() {
        let fixture = Fixture::new("argv-ambiguous");
        let rejected_path = |host: &RemoteHostConfig, field: &str| {
            let error = ssh_argv(host).expect_err("unsafe local path must fail closed");
            assert_eq!(
                error.code,
                ErrorCode::InvalidInput,
                "unexpected failure reason for {field}: {error:?}"
            );
            assert!(
                error.message.contains(field),
                "failure must be caused by {field}, got: {}",
                error.message
            );
        };
        let valid_ssh = write_test_file(&fixture.root, "ssh-ok", b"#!/bin/sh\n");
        let valid_identity = write_test_file(&fixture.root, "id-ok", b"key");
        let valid_known = write_test_file(&fixture.root, "known-ok", known_hosts_text().as_bytes());

        // Space in known_hosts path: OpenSSH option values split on whitespace.
        let known_space =
            write_test_file(&fixture.root, "known hosts", known_hosts_text().as_bytes());
        let host = remote_host_with_paths(
            "remote-env",
            valid_ssh.clone(),
            valid_identity.clone(),
            known_space,
        );
        rejected_path(&host, "known_hosts");

        // Percent tokens are expanded by OpenSSH in config values; `%h` can
        // silently redirect the path to a different file than the verified one.
        let known_token = write_test_file(&fixture.root, "known_%h", known_hosts_text().as_bytes());
        let host = remote_host_with_paths(
            "remote-env",
            valid_ssh.clone(),
            valid_identity.clone(),
            known_token,
        );
        rejected_path(&host, "known_hosts");

        // Variable-like and quote characters in the identity path.
        for name in ["id_$HOME", "id_'quoted'", "id-~tilde"] {
            let identity = write_test_file(&fixture.root, name, b"key");
            let host = remote_host_with_paths(
                "remote-env",
                valid_ssh.clone(),
                identity,
                valid_known.clone(),
            );
            rejected_path(&host, "identity_file");
        }

        // Space in ssh_program path is also rejected; argv must be unambiguous.
        let ssh_space = write_test_file(&fixture.root, "ssh program", b"#!/bin/sh\n");
        let host = remote_host_with_paths(
            "remote-env",
            ssh_space,
            valid_identity.clone(),
            valid_known.clone(),
        );
        rejected_path(&host, "ssh_program");
    }

    #[test]
    fn ssh_argv_has_exactly_one_effective_identity_and_known_hosts_path() {
        let fixture = Fixture::new("argv-exact");
        let host = remote_host_config(&fixture.root, "remote-env");
        let argv = ssh_argv(&host).expect("safe paths argv");

        let identity_args: Vec<_> = argv
            .iter()
            .enumerate()
            .filter(|(_, item)| *item == "-i")
            .collect();
        assert_eq!(identity_args.len(), 1, "exactly one -i option");
        let identity_index = identity_args[0].0;
        assert_eq!(
            argv[identity_index + 1],
            host.identity_file.display().to_string()
        );

        let known_args: Vec<_> = argv
            .iter()
            .filter(|item| item.starts_with("UserKnownHostsFile="))
            .collect();
        assert_eq!(known_args.len(), 1, "exactly one UserKnownHostsFile");
        assert_eq!(
            known_args[0],
            &format!("UserKnownHostsFile={}", host.known_hosts.display())
        );
        assert_eq!(argv.iter().filter(|item| item.as_str() == "-F").count(), 1);
        assert_eq!(argv[1], "-F");
        assert_eq!(argv[2], null_device());
        assert!(!argv.iter().any(|item| {
            item.starts_with("IdentityFile=")
                || item.starts_with("IdentityAgent=") && item != "IdentityAgent=none"
        }));
        assert!(
            !argv.iter().any(
                |item| item.contains(&format!("IdentityFile={}", host.identity_file.display()))
            )
        );
    }

    #[test]
    fn state_save_ignores_fixed_tmp_symlink_and_never_clobbers_canary() {
        use std::os::unix::fs::symlink;

        let fixture = Fixture::new("state-tmp-symlink");
        let dir = fixture.root.join("state");
        std::fs::create_dir_all(&dir).expect("state dir");
        let canary = fixture.root.join("state-canary");
        std::fs::write(&canary, b"STATE-CANARY-KEEP").expect("canary");
        let fixed_tmp = dir.join("r8b-state.json.tmp");
        symlink(&canary, &fixed_tmp).expect("fixed tmp symlink");

        let state = R8bState {
            version: "r8b/1".to_string(),
            epochs: BTreeMap::from([("prod".to_string(), 7)]),
            ..R8bState::default()
        };
        state
            .save(&dir)
            .expect("durable save with pre-existing .tmp symlink");
        assert_eq!(
            std::fs::read(&canary).expect("canary exists"),
            b"STATE-CANARY-KEEP",
            "state save must not write through a pre-existing fixed .tmp symlink"
        );
        assert!(
            std::fs::symlink_metadata(&fixed_tmp).is_ok(),
            "state save must not remove/rename a pre-existing fixed .tmp object"
        );
        let saved: R8bState =
            serde_json::from_slice(&std::fs::read(dir.join("r8b-state.json")).expect("state file"))
                .expect("state json");
        assert_eq!(saved.epochs.get("prod"), Some(&7));
    }

    #[test]
    fn state_save_failure_cleans_only_its_own_temp_file() {
        let fixture = Fixture::new("state-tmp-cleanup");
        let dir = fixture.root.join("state");
        std::fs::create_dir_all(dir.join("r8b-state.json")).expect("blocking directory");
        let state = R8bState {
            version: "r8b/1".to_string(),
            ..R8bState::default()
        };
        assert!(
            state.save(&dir).is_err(),
            "save must fail when the final target is a directory"
        );
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .expect("read state dir")
            .map(|entry| entry.expect("entry").file_name())
            .filter(|name| name != "r8b-state.json")
            .collect();
        assert!(
            leftovers.is_empty(),
            "failed save must clean its own unique temp file, leftovers: {leftovers:?}"
        );
    }

    #[tokio::test]
    async fn ssh_inner_read_line_bounds_oversized_frame_without_newline_and_keeps_normal_frame() {
        let fixture = Fixture::new("bounded-core-line");
        let max = MAX_FRAME_BYTES;
        let script = format!(
            "import sys, time\n\
             line = sys.stdin.readline()\n\
             if not line: sys.exit(3)\n\
             sys.stdout.write('{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"ok\":true}}}}\\n')\n\
             sys.stdout.flush()\n\
             line = sys.stdin.readline()\n\
             if not line: sys.exit(4)\n\
             sys.stdout.write('x' * {})\n\
             sys.stdout.flush()\n\
             time.sleep(30)\n",
            max + 1
        );
        let mut child = Command::new("/usr/bin/python3")
            .arg("-c")
            .arg(script)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn synthetic peer");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = stdout_from_child(&mut child).expect("stdout");
        let mut inner = SshInner {
            stdin,
            stdout: BufReader::new(stdout),
            next_id: 1,
            closed: false,
        };
        let normal = inner
            .call("ping", json!({}), None)
            .await
            .expect("normal frame");
        assert_eq!(normal["ok"], true);

        let bounded =
            tokio::time::timeout(Duration::from_secs(2), inner.call("ping", json!({}), None))
                .await
                .expect("oversized/no-newline frame must not wait for EOF or timeout");
        let error = bounded.expect_err("oversized frame must be rejected");
        assert_eq!(error.code, ErrorCode::EngineError);
        assert!(
            inner.closed,
            "oversized frame must close/invalidate the channel"
        );
        let _ = child.kill().await;
        drop(fixture);
    }

    #[tokio::test]
    async fn poll_events_revocation_during_await_returns_no_events_and_does_not_advance() {
        let fixture = Fixture::new("poll-revoke");
        let env = EnvironmentId::new("env-a").expect("env");
        let host = remote_host_config(&fixture.root, "env-a");
        let config = test_config(
            host.clone(),
            vec![
                env_grant(&env, "remote.host.read", 60_000),
                env_grant(&env, "remote.events.read", 60_000),
            ],
            Vec::new(),
            Vec::new(),
        );
        let manager = manager_with(&fixture, config.clone());
        let channel = Arc::new(GatedChannel::new(Ok(json!({
            "events": [remote_event_json("e1", "host", 6, 7, "env-a")],
            "next_cursor": 6,
            "journal_epoch": 7
        }))));
        install_online(&manager, "prod", 7, channel.clone(), 1);
        manager.state.lock().expect("state").streams.insert(
            "prod|host".to_string(),
            StreamCursor {
                cursor: 5,
                epoch: 7,
            },
        );
        manager.persist_state().expect("persist initial cursor");

        let task_manager = Arc::clone(&manager);
        let task = tokio::spawn(async move {
            task_manager
                .poll_events("prod", "host", None, None, 10)
                .await
        });
        channel.started.notified().await;
        let mut revoked = config.clone();
        revoked.grants = GrantStore::from(vec![env_grant(&env, "remote.host.read", 60_000)]);
        manager.set_config(revoked);
        channel.release.notify_one();

        let result = task.await.expect("poll task");
        assert!(
            result.is_err(),
            "poll must fail when events grant is revoked during await"
        );
        {
            let state = manager.state.lock().expect("state");
            assert_eq!(state.streams.get("prod|host").expect("cursor").cursor, 5);
            assert!(state.seen_events.is_empty());
        }
        let on_disk: R8bState = serde_json::from_slice(
            &std::fs::read(fixture.root.join("state-dir").join("r8b-state.json"))
                .expect("state file"),
        )
        .expect("state json");
        assert_eq!(on_disk.streams.get("prod|host").expect("cursor").cursor, 5);
        assert!(on_disk.seen_events.is_empty());
    }

    #[tokio::test]
    async fn poll_events_expiry_during_await_returns_no_events_and_does_not_advance() {
        let fixture = Fixture::new("poll-expiry");
        let env = EnvironmentId::new("env-a").expect("env");
        let host = remote_host_config(&fixture.root, "env-a");
        let config = test_config(
            host.clone(),
            vec![
                env_grant(&env, "remote.host.read", 60_000),
                env_grant(&env, "remote.events.read", 60_000),
            ],
            Vec::new(),
            Vec::new(),
        );
        let manager = manager_with(&fixture, config);
        let channel = Arc::new(GatedChannel::new(Ok(json!({
            "events": [remote_event_json("e1", "host", 6, 7, "env-a")],
            "next_cursor": 6,
            "journal_epoch": 7
        }))));
        install_online(&manager, "prod", 7, channel.clone(), 1);
        manager.state.lock().expect("state").streams.insert(
            "prod|host".to_string(),
            StreamCursor {
                cursor: 5,
                epoch: 7,
            },
        );
        manager.persist_state().expect("persist initial cursor");

        let task_manager = Arc::clone(&manager);
        let task = tokio::spawn(async move {
            task_manager
                .poll_events("prod", "host", None, None, 10)
                .await
        });
        channel.started.notified().await;
        // Expire the grant while the remote poll is in flight, without
        // changing config generation.
        manager
            .config
            .lock()
            .expect("config")
            .grants
            .expire_all_for_test();
        channel.release.notify_one();
        let result = task.await.expect("poll task");
        assert!(
            result.is_err(),
            "poll must fail when events grant expires during await"
        );
        let state = manager.state.lock().expect("state");
        assert_eq!(state.streams.get("prod|host").expect("cursor").cursor, 5);
        assert!(state.seen_events.is_empty());
    }

    #[tokio::test]
    async fn poll_events_reconnect_during_await_does_not_advance_cursor() {
        let fixture = Fixture::new("poll-reconnect");
        let env = EnvironmentId::new("env-a").expect("env");
        let host = remote_host_config(&fixture.root, "env-a");
        let config = test_config(
            host.clone(),
            vec![
                env_grant(&env, "remote.host.read", 60_000),
                env_grant(&env, "remote.events.read", 60_000),
            ],
            Vec::new(),
            Vec::new(),
        );
        let manager = manager_with(&fixture, config);
        let channel = Arc::new(GatedChannel::new(Ok(json!({
            "events": [remote_event_json("e1", "host", 6, 7, "env-a")],
            "next_cursor": 6,
            "journal_epoch": 7
        }))));
        install_online(&manager, "prod", 7, channel.clone(), 1);
        manager.state.lock().expect("state").streams.insert(
            "prod|host".to_string(),
            StreamCursor {
                cursor: 5,
                epoch: 7,
            },
        );
        manager.persist_state().expect("persist initial cursor");

        let task_manager = Arc::clone(&manager);
        let task = tokio::spawn(async move {
            task_manager
                .poll_events("prod", "host", None, None, 10)
                .await
        });
        channel.started.notified().await;
        replace_online_channel(&manager, "prod", Arc::new(ScriptedChannel::new()), 2);
        channel.release.notify_one();
        let result = task.await.expect("poll task");
        assert!(
            result.is_err(),
            "poll must fail when the channel is replaced during await"
        );
        assert_eq!(
            channel.calls(),
            1,
            "poll must issue exactly one channel call"
        );
        let state = manager.state.lock().expect("state");
        assert_eq!(state.streams.get("prod|host").expect("cursor").cursor, 5);
        assert!(state.seen_events.is_empty());
    }

    #[tokio::test]
    async fn refresh_inventory_fails_closed_on_config_change_and_does_not_cache_stale_data() {
        let fixture = Fixture::new("refresh-revoke");
        let env = EnvironmentId::new("env-a").expect("env");
        let host = remote_host_config(&fixture.root, "env-a");
        let config = test_config(
            host.clone(),
            vec![env_grant(&env, "remote.inventory.read", 60_000)],
            Vec::new(),
            Vec::new(),
        );
        let manager = manager_with(&fixture, config.clone());
        let channel = Arc::new(GatedChannel::new(Ok(json!({
            "inventory": inventory_json("env-a", "daemon-2", "container-x")
        }))));
        install_online(&manager, "prod", 7, channel.clone(), 1);
        let task_manager = Arc::clone(&manager);
        let task = tokio::spawn(async move { task_manager.refresh_inventory("prod").await });
        channel.started.notified().await;
        let revoked = test_config(host.clone(), Vec::new(), Vec::new(), Vec::new());
        manager.set_config(revoked);
        channel.release.notify_one();
        let result = task.await.expect("refresh task");
        assert!(
            result.is_err(),
            "refresh must fail when config changes during await"
        );
        let cached = manager
            .hosts
            .lock()
            .expect("hosts")
            .get("prod")
            .and_then(|runtime| runtime.inventory.clone());
        assert!(
            cached.is_none(),
            "stale inventory from the old generation must not be cached"
        );
    }

    #[tokio::test]
    async fn stale_adapter_transport_fails_closed_after_config_change_before_send() {
        let fixture = Fixture::new("stale-transport");
        let env = EnvironmentId::new("env-a").expect("env");
        let host = remote_host_config(&fixture.root, "env-a");
        let session = session_ref(&env);
        let binding = test_binding(&host, &env);
        let config = test_config(
            host.clone(),
            vec![send_grant(&env, &session, 60_000)],
            Vec::new(),
            vec![binding.clone()],
        );
        let manager = manager_with(&fixture, config.clone());
        let mut transport =
            RemoteAdapterTransport::new(Arc::clone(&manager), host.clone(), binding.clone());
        // Any operator config replacement invalidates transports opened under
        // the old config/generation, even if the new config shape is similar.
        manager.set_config(config);
        let channel = Arc::new(ScriptedChannel::new().with(
            "adapter.dispatch",
            json!({"accepted": true, "requestId": "req-1", "status": "completed", "sendCount": 1}),
        ));
        install_online(&manager, "prod", 7, channel.clone(), 2);
        let scope = RequestScope {
            environment_id: env.clone(),
            installation_id: Some("install-1".to_string()),
            session_ref: Some(session.clone()),
            task_id: None,
            request_id: Some("req-1".to_string()),
        };
        let params = json!({
            "sessionRef": serde_json::to_value(&session).expect("session"),
            "text": "hello",
            "requestId": "req-1"
        });
        let result = transport
            .call_scoped("sendMessage", params, Some(scope))
            .await;
        assert!(
            result.is_err(),
            "transport opened before config replacement must not dispatch"
        );
        assert!(
            channel.calls().is_empty(),
            "stale transport must not send through the replaced channel: {:?}",
            channel.calls()
        );
        assert!(
            manager.state.lock().expect("state").dispatches.is_empty(),
            "rejected stale transport must not create a dispatch claim"
        );
    }

    #[tokio::test]
    async fn dispatch_config_change_during_await_is_unknown_and_returns_no_result() {
        let fixture = Fixture::new("dispatch-revoke");
        let env = EnvironmentId::new("env-a").expect("env");
        let host = remote_host_config(&fixture.root, "env-a");
        let session = session_ref(&env);
        let binding = test_binding(&host, &env);
        let config = test_config(
            host.clone(),
            vec![send_grant(&env, &session, 60_000)],
            Vec::new(),
            vec![binding.clone()],
        );
        let manager = manager_with(&fixture, config.clone());
        let mut transport =
            RemoteAdapterTransport::new(Arc::clone(&manager), host.clone(), binding.clone());
        let channel = Arc::new(GatedChannel::new(Ok(json!({
            "accepted": true,
            "requestId": "req-1",
            "status": "completed",
            "sendCount": 1
        }))));
        install_online(&manager, "prod", 7, channel.clone(), 1);
        let scope = RequestScope {
            environment_id: env.clone(),
            installation_id: Some("install-1".to_string()),
            session_ref: Some(session.clone()),
            task_id: None,
            request_id: Some("req-1".to_string()),
        };
        let params = json!({
            "sessionRef": serde_json::to_value(&session).expect("session"),
            "text": "hello",
            "requestId": "req-1"
        });
        let task = tokio::spawn(async move {
            transport
                .call_scoped("sendMessage", params, Some(scope))
                .await
        });
        channel.started.notified().await;
        let mut revoked = config.clone();
        revoked.grants = GrantStore::new();
        manager.set_config(revoked);
        channel.release.notify_one();
        let result = task.await.expect("dispatch task");
        assert!(
            result.is_err(),
            "dispatch must not return success after config/grant change during await"
        );
        let state = manager.state.lock().expect("state");
        let record = state.dispatches.values().next().expect("dispatch record");
        assert_ne!(record.status, "completed");
        assert!(
            record.result.is_none(),
            "unauthorized/ambiguous response must not be stored as completed result"
        );
    }

    #[test]
    fn detach_without_daemon_id_fails_closed_when_multiple_daemons_match() {
        let fixture = Fixture::new("detach-ambiguous");
        let env = EnvironmentId::new("env-a").expect("env");
        let host = remote_host_config(&fixture.root, "env-a");
        let grants = vec![
            test_container_grant(&env, "container.attach", "daemon-1", "container-x", 60_000),
            test_container_grant(&env, "container.attach", "daemon-2", "container-x", 60_000),
        ];
        let manager = manager_with(&fixture, test_config(host, Vec::new(), grants, Vec::new()));
        {
            let mut state = manager.state.lock().expect("state");
            for daemon in ["daemon-1", "daemon-2"] {
                let key = attachment_key("prod", &env, RuntimeKind::Docker, daemon, "container-x");
                state
                    .attachments
                    .insert(key, attachment_record(&env, daemon, "container-x"));
            }
        }
        let result = manager.detach_container("prod", &env, RuntimeKind::Docker, "container-x");
        assert!(
            result.is_err(),
            "ambiguous detach without daemon_id must fail closed"
        );
        let state = manager.state.lock().expect("state");
        assert_eq!(state.attachments.len(), 2);
        assert!(
            state
                .attachments
                .values()
                .all(|record| record.detached_at.is_none())
        );
    }

    #[tokio::test]
    async fn refresh_inventory_invalidates_observe_attachments_on_daemon_change() {
        let fixture = Fixture::new("refresh-daemon");
        let env = EnvironmentId::new("env-a").expect("env");
        let host = remote_host_config(&fixture.root, "env-a");
        let grants = vec![env_grant(&env, "remote.inventory.read", 60_000)];
        let manager = manager_with(&fixture, test_config(host, grants, Vec::new(), Vec::new()));
        let key = attachment_key("prod", &env, RuntimeKind::Docker, "daemon-1", "container-x");
        manager.state.lock().expect("state").attachments.insert(
            key.clone(),
            attachment_record(&env, "daemon-1", "container-x"),
        );
        manager.persist_state().expect("persist attachment");
        let channel = Arc::new(ScriptedChannel::new().with(
            "runtime.inventory",
            json!({"inventory": inventory_json("env-a", "daemon-2", "container-x")}),
        ));
        install_online(&manager, "prod", 7, channel, 1);
        manager
            .refresh_inventory("prod")
            .await
            .expect("refresh inventory");
        let state = manager.state.lock().expect("state");
        assert!(
            state.attachments.get(&key).expect("attachment").interrupted,
            "observe attachment from the old daemon epoch must become inactive/interrupted"
        );
    }

    #[tokio::test]
    async fn attach_rejects_candidate_absent_from_latest_inventory() {
        let fixture = Fixture::new("attach-stale-inventory");
        let env = EnvironmentId::new("env-a").expect("env");
        let host = remote_host_config(&fixture.root, "env-a");
        let grants = vec![test_container_grant(
            &env,
            "container.attach",
            "daemon-2",
            "container-x",
            60_000,
        )];
        let manager = manager_with(&fixture, test_config(host, Vec::new(), grants, Vec::new()));
        let candidate = inventory_json("env-a", "daemon-2", "container-x")["containers"][0].clone();
        let channel = Arc::new(ScriptedChannel::new().with(
            "container.inspect",
            json!({"item": candidate, "runtime": {"kind": "docker", "daemon_id": "daemon-2"}}),
        ));
        install_online(&manager, "prod", 7, channel, 1);
        // Cached inventory still belongs to daemon-1, so a fresh inspect
        // reporting daemon-2 is not in the latest inventory snapshot.
        let stale_inventory: RuntimeInventory =
            serde_json::from_value(inventory_json("env-a", "daemon-1", "container-x"))
                .expect("inventory");
        manager
            .hosts
            .lock()
            .expect("hosts")
            .get_mut("prod")
            .expect("runtime")
            .inventory = Some(stale_inventory);
        let result = manager
            .attach_container("prod", &env, RuntimeKind::Docker, "container-x", None)
            .await;
        assert!(
            result.is_err(),
            "attach must reject a candidate that is absent from the latest inventory"
        );
        assert!(manager.state.lock().expect("state").attachments.is_empty());
    }

    #[test]
    fn dispatch_claim_cap_preserves_pending_unknown_and_terminal_tombstones() {
        let fixture = Fixture::new("dispatch-cap");
        let env = EnvironmentId::new("env-a").expect("env");
        let host = remote_host_config(&fixture.root, "env-a");
        let session = session_ref(&env);
        let binding = test_binding(&host, &env);
        let scope = dispatch_scope(&env, &session);
        let created = "2026-12-30T00:00:00Z";
        let state_dir = fixture.root.join("state-dir");
        std::fs::create_dir_all(&state_dir).expect("state dir");
        let mut dispatches = BTreeMap::new();
        for index in 0..4096usize {
            let (dispatch_id, status) = match index {
                0 => ("pending".to_string(), "dispatching"),
                1 => ("unknown".to_string(), "unknown"),
                2 => ("terminal".to_string(), "completed"),
                3 => ("failed".to_string(), "failed"),
                _ => (format!("dispatch-{index}"), "completed"),
            };
            let mut record = dispatch_record_for(
                &host,
                &binding,
                &session,
                &dispatch_id,
                "fp",
                status,
                created,
            );
            if status == "completed" {
                record.result = Some(json!({"accepted": true, "status": "completed"}));
            }
            if status == "failed" {
                record.error = Some(RemoteError {
                    code: ErrorCode::EngineError,
                    message: "failed".to_string(),
                });
            }
            dispatches.insert(dispatch_id, record);
        }
        let state = R8bState {
            version: R8B_PROTOCOL_VERSION.to_string(),
            dispatches,
            ..R8bState::default()
        };
        state.save(&state_dir).expect("seed full dispatch map");
        let config = test_config(
            host.clone(),
            vec![send_grant(&env, &session, 60_000)],
            Vec::new(),
            vec![binding.clone()],
        );
        let manager = manager_with(&fixture, config);
        let generation = manager.config_generation();

        // Same fingerprint duplicate is returned unchanged, never overwritten.
        let duplicate = dispatch_record_for(
            &host,
            &binding,
            &session,
            "pending",
            "fp",
            "dispatching",
            created,
        );
        match manager
            .claim_dispatch(duplicate, generation, &scope)
            .expect("duplicate")
        {
            DispatchClaim::Duplicate(existing) => {
                assert_eq!(existing.status, "dispatching");
                assert!(existing.result.is_none());
            }
            other => panic!("expected duplicate, got {other:?}"),
        }
        let terminal_duplicate = dispatch_record_for(
            &host,
            &binding,
            &session,
            "terminal",
            "fp",
            "dispatching",
            created,
        );
        match manager
            .claim_dispatch(terminal_duplicate, generation, &scope)
            .expect("terminal duplicate")
        {
            DispatchClaim::Duplicate(existing) => {
                assert_eq!(existing.status, "completed");
                assert!(existing.result.is_some());
            }
            other => panic!("expected terminal duplicate, got {other:?}"),
        }
        // Different fingerprint conflicts even for a pending record.
        let conflict = dispatch_record_for(
            &host,
            &binding,
            &session,
            "pending",
            "other-fp",
            "dispatching",
            created,
        );
        assert!(matches!(
            manager
                .claim_dispatch(conflict, generation, &scope)
                .expect("conflict"),
            DispatchClaim::Conflict
        ));
        // At the hard cap a new dispatch id fails closed: no eviction.
        let new_record = dispatch_record_for(
            &host,
            &binding,
            &session,
            "new-id",
            "fp-new",
            "dispatching",
            created,
        );
        let error = manager
            .claim_dispatch(new_record, generation, &scope)
            .expect_err("cap must fail closed");
        assert_eq!(error.code, ErrorCode::JournalUnavailable);
        {
            let state = manager.state.lock().expect("state");
            assert_eq!(state.dispatches.len(), 4096);
            assert_eq!(
                state.dispatches.get("pending").expect("pending").status,
                "dispatching"
            );
            assert_eq!(
                state.dispatches.get("unknown").expect("unknown").status,
                "unknown"
            );
            assert_eq!(
                state.dispatches.get("terminal").expect("terminal").status,
                "completed"
            );
            assert!(!state.dispatches.contains_key("new-id"));
        }
        let reloaded = R8bState::load(&state_dir).expect("reload full state");
        assert_eq!(reloaded.dispatches.len(), 4096);
        assert_eq!(
            reloaded
                .dispatches
                .get("pending")
                .expect("pending")
                .created_at,
            created
        );
        assert_eq!(
            reloaded.dispatches.get("pending").expect("pending").status,
            "dispatching"
        );
        assert_eq!(
            reloaded
                .dispatches
                .get("terminal")
                .expect("terminal")
                .status,
            "completed"
        );
        assert_eq!(
            reloaded.dispatches.get("unknown").expect("unknown").status,
            "unknown"
        );
    }

    /// P2-2: обрыв HTTP-клиента/вызывающего после durable claim не должен
    /// оставлять dispatch в `dispatching` и не должен заставлять повторять
    /// отправку. Проверяется без реального SSH через synthetic channel.
    #[tokio::test]
    async fn dispatch_client_drop_finishes_terminal_without_duplicate_send() {
        let fixture = Fixture::new("dispatch-client-drop");
        let env = EnvironmentId::new("env-a").expect("env");
        let host = remote_host_config(&fixture.root, "env-a");
        let session = session_ref(&env);
        let binding = test_binding(&host, &env);
        let config = test_config(
            host.clone(),
            vec![send_grant(&env, &session, 60_000)],
            Vec::new(),
            vec![binding.clone()],
        );
        let manager = manager_with(&fixture, config);
        let channel = Arc::new(GatedChannel::new(Ok(json!({
            "accepted": true,
            "requestId": "req-1",
            "status": "completed",
            "sendCount": 1
        }))));
        install_online(&manager, "prod", 7, channel.clone(), 1);
        let scope = RequestScope {
            environment_id: env.clone(),
            installation_id: Some("install-1".to_string()),
            session_ref: Some(session.clone()),
            task_id: None,
            request_id: Some("req-1".to_string()),
        };
        let params = json!({
            "sessionRef": serde_json::to_value(&session).expect("session"),
            "text": "drop",
            "requestId": "req-1"
        });
        let mut transport =
            RemoteAdapterTransport::new(manager.clone(), host.clone(), binding.clone());
        // Доводим durable claim и RPC до in-flight, затем роняем future handler
        // (аналог обрыва клиента) до ответа канала. Область видимости
        // завершает future без вызова drop() на Pin<&mut _>.
        {
            let call = transport.call_scoped("sendMessage", params.clone(), Some(scope.clone()));
            tokio::pin!(call);
            tokio::select! {
                _ = &mut call => panic!("RPC должен ждать release"),
                _ = channel.started.notified() => {}
            }
        }
        // Будущий вызов не видит вечного dispatching после завершения операции.
        channel.release.notify_one();
        let mut finished = false;
        for _ in 0..100 {
            let statuses: Vec<String> = manager
                .state
                .lock()
                .expect("state")
                .dispatches
                .values()
                .map(|record| record.status.clone())
                .collect();
            if statuses.iter().any(|status| status == "completed") {
                finished = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(
            finished,
            "detached dispatch обязан зафиксировать завершение"
        );
        assert_eq!(channel.calls(), 1, "повторной отправки быть не должно");
        // Повтор с тем же request_id возвращает durable результат, не шлёт снова.
        let mut again = RemoteAdapterTransport::new(manager.clone(), host.clone(), binding.clone());
        let duplicate = again
            .call_scoped("sendMessage", params, Some(scope))
            .await
            .expect("duplicate durable result");
        assert_eq!(duplicate["accepted"], true);
        assert_eq!(duplicate["requestId"], "req-1");
        assert_eq!(channel.calls(), 1, "дубликат не должен делать второй RPC");
    }

    #[tokio::test]
    async fn concurrent_dispatch_claims_send_at_most_one_channel_rpc() {
        let fixture = Fixture::new("dispatch-concurrent");
        let env = EnvironmentId::new("env-a").expect("env");
        let host = remote_host_config(&fixture.root, "env-a");
        let session = session_ref(&env);
        let binding = test_binding(&host, &env);
        let config = test_config(
            host.clone(),
            vec![send_grant(&env, &session, 60_000)],
            Vec::new(),
            vec![binding.clone()],
        );
        let manager = manager_with(&fixture, config);
        let channel = Arc::new(GatedChannel::new(Ok(json!({
            "accepted": true,
            "requestId": "req-1",
            "status": "completed",
            "sendCount": 1
        }))));
        install_online(&manager, "prod", 7, channel.clone(), 1);
        let scope = RequestScope {
            environment_id: env.clone(),
            installation_id: Some("install-1".to_string()),
            session_ref: Some(session.clone()),
            task_id: None,
            request_id: Some("req-1".to_string()),
        };
        let params = json!({
            "sessionRef": serde_json::to_value(&session).expect("session"),
            "text": "first",
            "requestId": "req-1"
        });
        let mut first = RemoteAdapterTransport::new(manager.clone(), host.clone(), binding.clone());
        let mut second =
            RemoteAdapterTransport::new(manager.clone(), host.clone(), binding.clone());
        let mut third = RemoteAdapterTransport::new(manager.clone(), host.clone(), binding.clone());
        let first_scope = scope.clone();
        let first_params = params.clone();
        let task = tokio::spawn(async move {
            first
                .call_scoped("sendMessage", first_params, Some(first_scope))
                .await
        });
        channel.started.notified().await;
        // The second independent transport sees the durable in-flight claim
        // and must not issue a second remote channel RPC.
        let duplicate = second
            .call_scoped("sendMessage", params.clone(), Some(scope.clone()))
            .await
            .expect("duplicate outcome");
        assert_eq!(duplicate["deduplicated"], true);
        assert_eq!(duplicate["status"], "outcome_unknown");
        assert_eq!(channel.calls(), 1);
        // A different payload fingerprint with the same dispatch id conflicts.
        let mut conflict_params = params.clone();
        conflict_params["text"] = json!("different");
        let conflict = third
            .call_scoped("sendMessage", conflict_params, Some(scope))
            .await
            .expect_err("different fingerprint must conflict");
        assert_eq!(conflict.code, ErrorCode::Conflict);
        assert_eq!(channel.calls(), 1);
        channel.release.notify_one();
        let result = task
            .await
            .expect("first task")
            .expect("first dispatch completes");
        assert_eq!(result["status"], "completed");
        assert_eq!(channel.calls(), 1);
        let state = manager.state.lock().expect("state");
        let record = state
            .dispatches
            .get("dispatch-1")
            .or_else(|| state.dispatches.values().next())
            .expect("dispatch record");
        assert_eq!(record.status, "completed");
        assert!(record.result.is_some());
    }

    #[tokio::test]
    async fn reconcile_commits_only_matching_proved_result_and_rejects_bad_entry_identity() {
        let (_fixture, manager, record, _scope) = setup_pending_dispatch("reconcile-proof");
        let mut wrong_entry = dispatch_status_entry(
            &record,
            "completed",
            Some(json!({"accepted": true, "status": "completed"})),
        );
        wrong_entry["entry"]["fingerprint"] = json!("wrong-fingerprint");
        let wrong_channel =
            Arc::new(ScriptedChannel::new().with("adapter.dispatch_status", wrong_entry));
        install_online(&manager, "prod", 7, wrong_channel.clone(), 1);
        manager.reconcile_dispatches("prod").await;
        {
            let state = manager.state.lock().expect("state");
            let current = state.dispatches.get("dispatch-1").expect("record");
            assert_eq!(current.status, "dispatching");
            assert!(current.result.is_none());
        }
        assert_eq!(wrong_channel.calls(), vec!["adapter.dispatch_status"]);
        let proof = json!({"accepted": true, "requestId": "req-1", "status": "completed"});
        let correct_channel = Arc::new(ScriptedChannel::new().with(
            "adapter.dispatch_status",
            dispatch_status_entry(&record, "completed", Some(proof.clone())),
        ));
        replace_online_channel(&manager, "prod", correct_channel.clone(), 1);
        manager.reconcile_dispatches("prod").await;
        let state = manager.state.lock().expect("state");
        let current = state.dispatches.get("dispatch-1").expect("record");
        assert_eq!(current.status, "completed");
        assert_eq!(current.result, Some(proof));
    }

    #[tokio::test]
    async fn reconcile_revoked_grant_does_not_commit_terminal_result() {
        let (fixture, manager, record, _scope) = setup_pending_dispatch("reconcile-grant");
        let channel = Arc::new(GatedChannel::new(Ok(dispatch_status_entry(
            &record,
            "completed",
            Some(json!({"accepted": true, "status": "completed"})),
        ))));
        install_online(&manager, "prod", 7, channel.clone(), 1);
        let reconcile_manager = manager.clone();
        let task = tokio::spawn(async move {
            reconcile_manager.reconcile_dispatches("prod").await;
        });
        channel.started.notified().await;
        // Revoke the scope grant without replacing the generation/channel.
        manager.config.lock().expect("r8b config").grants = GrantStore::new();
        channel.release.notify_one();
        task.await.expect("reconcile task");
        {
            let state = manager.state.lock().expect("state");
            let current = state.dispatches.get("dispatch-1").expect("record");
            assert_eq!(current.status, "dispatching");
            assert!(current.result.is_none());
            assert_eq!(current.updated_at, record.updated_at);
        }
        assert!(
            !fixture
                .root
                .join("state-dir")
                .join("r8b-state.commit")
                .exists(),
            "no terminal marker should be created on rejected reconciliation"
        );
    }

    #[tokio::test]
    async fn reconcile_replaced_binding_does_not_commit_terminal_result() {
        let (_fixture, manager, record, _scope) = setup_pending_dispatch("reconcile-binding");
        let channel = Arc::new(GatedChannel::new(Ok(dispatch_status_entry(
            &record,
            "completed",
            Some(json!({"accepted": true, "status": "completed"})),
        ))));
        install_online(&manager, "prod", 7, channel.clone(), 1);
        let reconcile_manager = manager.clone();
        let task = tokio::spawn(async move {
            reconcile_manager.reconcile_dispatches("prod").await;
        });
        channel.started.notified().await;
        replace_online_channel(&manager, "prod", Arc::new(ScriptedChannel::new()), 2);
        channel.release.notify_one();
        task.await.expect("reconcile task");
        let state = manager.state.lock().expect("state");
        let current = state.dispatches.get("dispatch-1").expect("record");
        assert_eq!(current.status, "dispatching");
        assert!(current.result.is_none());
    }

    #[tokio::test]
    async fn reconcile_does_not_overwrite_record_changed_after_await() {
        let (_fixture, manager, record, _scope) = setup_pending_dispatch("reconcile-changed");
        let channel = Arc::new(GatedChannel::new(Ok(dispatch_status_entry(
            &record,
            "completed",
            Some(json!({"accepted": true, "status": "completed"})),
        ))));
        install_online(&manager, "prod", 7, channel.clone(), 1);
        let reconcile_manager = manager.clone();
        let task = tokio::spawn(async move {
            reconcile_manager.reconcile_dispatches("prod").await;
        });
        channel.started.notified().await;
        {
            let mut state = manager.state.lock().expect("state");
            let current = state.dispatches.get_mut("dispatch-1").expect("record");
            current.status = "completed".to_string();
            current.result = Some(json!({"new": true}));
            current.updated_at = "2026-12-30T00:00:01Z".to_string();
        }
        channel.release.notify_one();
        task.await.expect("reconcile task");
        let state = manager.state.lock().expect("state");
        let current = state.dispatches.get("dispatch-1").expect("record");
        assert_eq!(current.result, Some(json!({"new": true})));
    }

    #[test]
    fn terminal_state_save_faults_never_survive_reload_as_completed() {
        for point in [3u8, 4, 11, 16] {
            let (fixture, manager, record, _scope) =
                setup_pending_dispatch(&format!("durable-fault-{point}"));
            let state_dir = fixture.root.join("state-dir");
            let state_path = state_dir.join("r8b-state.json");
            let marker_path = state_dir.join("r8b-state.commit");
            let fault = StateFaultGuard::set(point);
            let result = manager.update_dispatch_authorized(
                &record.dispatch_id,
                "completed",
                Some(json!({"accepted": true, "status": "completed"})),
                None,
                manager.config_generation(),
                record.grant_scope.as_ref().expect("grant scope"),
            );
            drop(fault);
            assert!(result.is_err(), "fault point {point} must propagate");
            {
                let state = manager.state.lock().expect("state");
                let current = state.dispatches.get("dispatch-1").expect("record");
                assert_eq!(current.status, "unknown", "fault point {point}");
                assert!(current.result.is_none(), "fault point {point}");
            }
            if point == 4 || point == 16 {
                let disk: R8bState = serde_json::from_slice(
                    &std::fs::read(&state_path).expect("disk state after rename"),
                )
                .expect("disk state json");
                let disk_record = disk.dispatches.get("dispatch-1").expect("disk record");
                assert_eq!(disk_record.status, "completed", "fault point {point}");
                assert!(marker_path.exists(), "commit marker for point {point}");
            } else if point == 3 {
                assert!(marker_path.exists(), "pre-rename failure keeps marker");
            } else {
                assert!(
                    !marker_path.exists(),
                    "marker write failure must not leave a marker"
                );
            }
            let reloaded = R8bState::load(&state_dir).expect("reload after fault");
            let current = reloaded
                .dispatches
                .get("dispatch-1")
                .expect("reloaded record");
            assert_ne!(current.status, "completed", "reload fault point {point}");
            assert!(
                matches!(current.status.as_str(), "dispatching" | "unknown"),
                "reload status for point {point}: {}",
                current.status
            );
            if point == 4 || point == 16 {
                assert_eq!(
                    current.status, "unknown",
                    "post-rename fault must downgrade on reload point {point}"
                );
            }
            assert!(current.result.is_none(), "reload fault point {point}");
            assert!(
                !marker_path.exists(),
                "marker must be cleared after recovery point {point}"
            );
            let reloaded_again = R8bState::load(&state_dir).expect("second reload");
            let current = reloaded_again
                .dispatches
                .get("dispatch-1")
                .expect("second record");
            assert_ne!(current.status, "completed", "second reload point {point}");
            assert!(current.result.is_none(), "second reload point {point}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn state_load_rejects_symlinked_dir_state_and_marker_without_following() {
        use std::os::unix::fs::symlink;
        let fixture = Fixture::new("state-symlinks");
        let real_dir = fixture.root.join("real-state");
        std::fs::create_dir_all(&real_dir).expect("real state dir");
        let link_dir = fixture.root.join("link-state");
        symlink(&real_dir, &link_dir).expect("symlink state dir");
        let error = R8bState::load(&link_dir).expect_err("symlink state dir");
        assert_eq!(error.code, ErrorCode::JournalUnavailable, "{error:?}");

        let state_dir = fixture.root.join("state-dir");
        std::fs::create_dir_all(&state_dir).expect("state dir");
        let state = R8bState {
            version: R8B_PROTOCOL_VERSION.to_string(),
            ..R8bState::default()
        };
        let outside_state = fixture.root.join("outside-state.json");
        std::fs::write(
            &outside_state,
            serde_json::to_vec(&state).expect("state json"),
        )
        .expect("outside state");
        let state_path = state_dir.join(STATE_FILE);
        symlink(&outside_state, &state_path).expect("symlink state file");
        let error = R8bState::load(&state_dir).expect_err("symlink state file");
        assert_eq!(error.code, ErrorCode::JournalUnavailable, "{error:?}");
        std::fs::remove_file(&state_path).expect("unlink state");

        std::fs::write(&state_path, serde_json::to_vec(&state).expect("state json"))
            .expect("regular state");
        let outside_marker = fixture.root.join("outside-marker.json");
        std::fs::write(
            &outside_marker,
            br#"{"version":"r8b-commit/1","dispatches":[]}"#,
        )
        .expect("outside marker");
        let marker_path = state_dir.join(COMMIT_MARKER_FILE);
        symlink(&outside_marker, &marker_path).expect("symlink marker");
        let error = R8bState::load(&state_dir).expect_err("symlink marker");
        assert_eq!(error.code, ErrorCode::JournalUnavailable, "{error:?}");
        assert_eq!(
            std::fs::read(&outside_marker).expect("outside marker still"),
            br#"{"version":"r8b-commit/1","dispatches":[]}"#,
            "symlink target не должен изменяться"
        );
        std::fs::remove_file(&marker_path).expect("unlink marker");
        let loaded = R8bState::load(&state_dir).expect("regular load");
        assert_eq!(loaded.version, R8B_PROTOCOL_VERSION);
        let _ = std::fs::remove_dir_all(&fixture.root);
    }

    #[test]
    fn state_load_marker_cleanup_failure_fails_closed_then_recovers() {
        let (fixture, manager, record, _scope) = setup_pending_dispatch("durable-cleanup");
        let state_dir = fixture.root.join("state-dir");
        let marker_path = state_dir.join("r8b-state.commit");
        {
            let _fault = StateFaultGuard::set(4);
            assert!(
                manager
                    .update_dispatch_authorized(
                        &record.dispatch_id,
                        "completed",
                        Some(json!({"accepted": true})),
                        None,
                        manager.config_generation(),
                        record.grant_scope.as_ref().expect("scope"),
                    )
                    .is_err()
            );
        }
        assert!(marker_path.exists());
        {
            let _cleanup_fault = StateFaultGuard::set(16);
            assert!(
                R8bState::load(&state_dir).is_err(),
                "marker cleanup failure must fail closed"
            );
        }
        assert!(marker_path.exists(), "marker survives failed cleanup");
        let loaded = R8bState::load(&state_dir).expect("recovered load");
        let current = loaded.dispatches.get("dispatch-1").expect("record");
        assert_eq!(current.status, "unknown");
        assert!(current.result.is_none());
        assert!(!marker_path.exists());
    }

    #[tokio::test]
    async fn connect_snapshot_rejects_config_change_during_launch() {
        let fixture = Fixture::new("connect-snapshot");
        let env = EnvironmentId::new("env-a").expect("env");
        let host = remote_host_config(&fixture.root, "env-a");
        let config = test_config(
            host.clone(),
            vec![env_grant(&env, "remote.connect", 60_000)],
            Vec::new(),
            Vec::new(),
        );
        let manager = manager_with(&fixture, config);
        let launcher = Arc::new(GatedLauncher::new());
        manager.set_launcher(launcher.clone());
        let connect_manager = manager.clone();
        let task = tokio::spawn(async move { connect_manager.connect("prod").await });
        launcher.started.notified().await;
        let seen = launcher
            .seen_host
            .lock()
            .expect("seen host")
            .clone()
            .expect("launcher host");
        assert_eq!(seen.environment_id.as_str(), "env-a");
        assert_eq!(seen.hostname, host.hostname);
        let mut new_host = remote_host_config(&fixture.root, "env-b");
        new_host.hostname = "new.example".to_string();
        manager.set_config(test_config(new_host, Vec::new(), Vec::new(), Vec::new()));
        launcher.release.notify_one();
        let result = task.await.expect("connect task");
        let error = result.expect_err("connect must not install a stale host snapshot");
        assert_eq!(error.code, ErrorCode::Disconnected);
        assert_eq!(
            manager.host_config("prod").expect("current host").hostname,
            "new.example"
        );
        let hosts = manager.hosts.lock().expect("hosts");
        let runtime = hosts.get("prod").expect("runtime");
        assert_ne!(runtime.status.state, RemoteHostState::Online);
        assert!(runtime.channel.is_none());
        assert!(
            !manager
                .state
                .lock()
                .expect("state")
                .epochs
                .contains_key("prod"),
            "cancelled connect must not persist the launched epoch"
        );
    }

    #[tokio::test]
    async fn connect_commit_rechecks_after_validation_for_replace_remove_disconnect() {
        for case in ["replace", "remove", "disconnect"] {
            let fixture = Fixture::new(&format!("connect-commit-{case}"));
            let env = EnvironmentId::new("env-a").expect("env");
            let host = remote_host_config(&fixture.root, "env-a");
            let config = test_config(
                host.clone(),
                vec![env_grant(&env, "remote.connect", 60_000)],
                Vec::new(),
                Vec::new(),
            );
            let manager = manager_with(&fixture, config);
            let launcher = Arc::new(GatedLauncher::new());
            manager.set_launcher(launcher.clone());
            let barrier = manager.arm_test_barrier(TestBarrierStage::BeforeLifecycleCommit);
            let connect_manager = manager.clone();
            let task = tokio::spawn(async move { connect_manager.connect("prod").await });
            launcher.started.notified().await;
            launcher.release.notify_one();
            barrier.reached.notified().await;
            match case {
                "replace" => {
                    let mut new_host = remote_host_config(&fixture.root, "env-b");
                    new_host.hostname = "new.example".to_string();
                    manager.set_config(test_config(new_host, Vec::new(), Vec::new(), Vec::new()));
                }
                "remove" => {
                    manager.set_config(R8bConfig {
                        generation: 0,
                        hosts: Vec::new(),
                        bindings: Vec::new(),
                        grants: GrantStore::new(),
                        container_grants: Vec::new(),
                    });
                }
                "disconnect" => {
                    manager.disconnect("prod").await.expect("disconnect");
                }
                _ => unreachable!(),
            }
            barrier.release.notify_one();
            let error = task
                .await
                .expect("connect task")
                .expect_err("stale connect must not commit");
            assert_eq!(error.code, ErrorCode::Disconnected, "case {case}");
            let state = manager.state.lock().expect("state");
            assert!(
                !state.epochs.contains_key("prod"),
                "case {case}: stale connect must not change pinned epoch"
            );
            drop(state);
            let hosts = manager.hosts.lock().expect("hosts");
            if let Some(runtime) = hosts.get("prod") {
                assert!(runtime.channel.is_none(), "case {case}: channel installed");
                assert_ne!(
                    runtime.status.state,
                    RemoteHostState::Online,
                    "case {case}: runtime online"
                );
                assert!(
                    !runtime.monitor_started,
                    "case {case}: monitor flag set on replaced runtime"
                );
            }
            drop(hosts);
            if case == "replace" {
                assert_eq!(
                    manager.host_config("prod").expect("new host").hostname,
                    "new.example"
                );
            }
        }
    }

    #[tokio::test]
    async fn postconnect_refresh_does_not_retarget_replaced_host() {
        let fixture = Fixture::new("postconnect-replace");
        let env = EnvironmentId::new("env-a").expect("env");
        let host = remote_host_config(&fixture.root, "env-a");
        let config = test_config(
            host.clone(),
            vec![env_grant(&env, "remote.inventory.read", 60_000)],
            Vec::new(),
            Vec::new(),
        );
        let manager = manager_with(&fixture, config);
        let channel = Arc::new(GatedChannel::new(Ok(json!({
            "inventory": inventory_json("env-a", "daemon-1", "container-x")
        }))));
        let launcher = Arc::new(GatedLauncher::with_channel(channel.clone()));
        manager.set_launcher(launcher.clone());
        let connect_manager = manager.clone();
        let task = tokio::spawn(async move { connect_manager.connect("prod").await });
        launcher.started.notified().await;
        launcher.release.notify_one();
        channel.started.notified().await;
        let mut new_host = remote_host_config(&fixture.root, "env-b");
        new_host.hostname = "new.example".to_string();
        manager.set_config(test_config(new_host, Vec::new(), Vec::new(), Vec::new()));
        channel.release.notify_one();
        let error = task
            .await
            .expect("connect task")
            .expect_err("connect must not return a replaced host status");
        assert_eq!(error.code, ErrorCode::Disconnected);
        let hosts = manager.hosts.lock().expect("hosts");
        let runtime = hosts.get("prod").expect("replacement runtime");
        assert!(runtime.channel.is_none(), "old connect installed a channel");
        assert!(
            !runtime.monitor_started,
            "stale connect set monitor_started on replacement"
        );
        assert_eq!(runtime.status.state, RemoteHostState::Configured);
        drop(hosts);
        assert_eq!(
            manager.host_config("prod").expect("new host").hostname,
            "new.example"
        );
    }

    #[tokio::test]
    async fn reconcile_uses_captured_binding_across_pending_records() {
        let fixture = Fixture::new("reconcile-captured-binding");
        let env = EnvironmentId::new("env-a").expect("env");
        let host = remote_host_config(&fixture.root, "env-a");
        let session = session_ref(&env);
        let binding = test_binding(&host, &env);
        let config = test_config(
            host.clone(),
            vec![send_grant(&env, &session, 60_000)],
            Vec::new(),
            vec![binding.clone()],
        );
        let manager = manager_with(&fixture, config);
        let scope = dispatch_scope(&env, &session);
        let created = "2026-12-30T00:00:00Z";
        let record1 = dispatch_record_for(
            &host,
            &binding,
            &session,
            "dispatch-1",
            "fingerprint-1",
            "dispatching",
            created,
        );
        let record2 = dispatch_record_for(
            &host,
            &binding,
            &session,
            "dispatch-2",
            "fingerprint-2",
            "dispatching",
            created,
        );
        let generation = manager.config_generation();
        assert!(matches!(
            manager
                .claim_dispatch(record1.clone(), generation, &scope)
                .expect("claim 1"),
            DispatchClaim::Claimed
        ));
        assert!(matches!(
            manager
                .claim_dispatch(record2.clone(), generation, &scope)
                .expect("claim 2"),
            DispatchClaim::Claimed
        ));
        let old_channel = Arc::new(GatedChannel::new(Ok(dispatch_status_entry(
            &record1,
            "completed",
            Some(json!({"dispatch": "one"})),
        ))));
        install_online(&manager, "prod", 7, old_channel.clone(), 1);
        let reconcile_manager = manager.clone();
        let task =
            tokio::spawn(async move { reconcile_manager.reconcile_dispatches("prod").await });
        old_channel.started.notified().await;
        manager.set_config(test_config(
            host.clone(),
            vec![send_grant(&env, &session, 60_000)],
            Vec::new(),
            vec![binding.clone()],
        ));
        let new_channel = Arc::new(ScriptedChannel::new().with(
            "adapter.dispatch_status",
            dispatch_status_entry(&record2, "completed", Some(json!({"dispatch": "two"}))),
        ));
        install_online(&manager, "prod", 7, new_channel.clone(), 2);
        old_channel.release.notify_one();
        task.await.expect("reconcile task");
        assert_eq!(
            new_channel.calls(),
            Vec::<String>::new(),
            "old reconcile must not retarget the replacement channel"
        );
        assert_eq!(
            old_channel.calls(),
            1,
            "only the original pending record may touch the old channel"
        );
        let state = manager.state.lock().expect("state");
        for id in ["dispatch-1", "dispatch-2"] {
            let current = state.dispatches.get(id).expect("record");
            assert_eq!(current.status, "dispatching", "{id}");
            assert!(current.result.is_none(), "{id}");
        }
    }

    #[tokio::test]
    async fn stale_authorized_dispatch_update_preserves_terminal_reconciliation() {
        let (_fixture, manager, _record, scope) = setup_pending_dispatch("stale-terminal");
        let terminal_result = json!({"accepted": true, "status": "completed"});
        let terminal_updated_at = "2026-12-30T00:00:01Z";
        {
            let mut state = manager.state.lock().expect("state");
            let current = state.dispatches.get_mut("dispatch-1").expect("record");
            current.status = "completed".to_string();
            current.result = Some(terminal_result.clone());
            current.updated_at = terminal_updated_at.to_string();
            state.save(&manager.state_dir).expect("persist terminal");
        }
        let error = manager
            .update_dispatch_authorized(
                "dispatch-1",
                "failed",
                None,
                Some(RemoteError {
                    code: ErrorCode::Disconnected,
                    message: "stale".to_string(),
                }),
                manager.config_generation(),
                &scope,
            )
            .expect_err("stale update must conflict with terminal reconciliation");
        assert_eq!(error.code, ErrorCode::Conflict);
        let state = manager.state.lock().expect("state");
        let current = state.dispatches.get("dispatch-1").expect("record");
        assert_eq!(current.status, "completed");
        assert_eq!(current.result, Some(terminal_result));
        assert_eq!(current.updated_at, terminal_updated_at);
        assert!(current.error.is_none());
    }

    #[test]
    fn marker_cleanup_after_unlink_is_durable_under_dir_sync_fault() {
        let (fixture, manager, record, _scope) = setup_pending_dispatch("durable-unlink");
        let state_dir = fixture.root.join("state-dir");
        let state_path = state_dir.join("r8b-state.json");
        let marker_path = state_dir.join("r8b-state.commit");
        let result = {
            let _fault = StateFaultGuard::set(17);
            manager.update_dispatch_authorized(
                &record.dispatch_id,
                "completed",
                Some(json!({"accepted": true, "status": "completed"})),
                None,
                manager.config_generation(),
                record.grant_scope.as_ref().expect("scope"),
            )
        };
        assert!(
            result.is_ok(),
            "post-unlink dir-sync fault must not turn a durable terminal outcome into error: {result:?}"
        );
        {
            let state = manager.state.lock().expect("state");
            let current = state.dispatches.get("dispatch-1").expect("record");
            assert_eq!(current.status, "completed");
            assert!(current.result.is_some());
        }
        let disk: R8bState =
            serde_json::from_slice(&std::fs::read(&state_path).expect("disk state")).expect("json");
        assert_eq!(
            disk.dispatches
                .get("dispatch-1")
                .expect("disk record")
                .status,
            "completed"
        );
        assert!(
            !marker_path.exists(),
            "marker unlinked before dir sync fault"
        );
        let loaded = R8bState::load(&state_dir).expect("reload durable terminal");
        assert_eq!(
            loaded
                .dispatches
                .get("dispatch-1")
                .expect("reloaded record")
                .status,
            "completed"
        );
        // If the unlink itself did not survive a crash, the resurrected marker
        // conservatively downgrades the terminal record before serving it.
        write_commit_marker(&state_dir, &["dispatch-1".to_string()]).expect("resurrect marker");
        let recovered = R8bState::load(&state_dir).expect("recover resurrected marker");
        let current = recovered
            .dispatches
            .get("dispatch-1")
            .expect("recovered record");
        assert_eq!(current.status, "unknown");
        assert!(current.result.is_none());
        assert!(!marker_path.exists());
    }

    #[tokio::test]
    async fn old_monitor_post_snapshot_does_not_clobber_replacement() {
        let fixture = Fixture::new("monitor-stale");
        let host = remote_host_config(&fixture.root, "env-a");
        let manager = manager_with(
            &fixture,
            test_config(host, Vec::new(), Vec::new(), Vec::new()),
        );
        let old_channel: Arc<dyn RemoteChannel> = Arc::new(ScriptedChannel::new());
        install_online(&manager, "prod", 7, old_channel.clone(), 1);
        let old_generation = manager.config_generation();
        let barrier = manager.arm_test_barrier(TestBarrierStage::MonitorAfterSnapshot);
        manager.spawn_monitor("prod", old_generation, 1);
        barrier.reached.notified().await;
        let mut new_host = remote_host_config(&fixture.root, "env-b");
        new_host.hostname = "new.example".to_string();
        manager.set_config(test_config(new_host, Vec::new(), Vec::new(), Vec::new()));
        let new_channel: Arc<dyn RemoteChannel> = Arc::new(ScriptedChannel::new());
        install_online(&manager, "prod", 7, new_channel.clone(), 1);
        old_channel.close().await;
        barrier.release.notify_one();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let hosts = manager.hosts.lock().expect("hosts");
        let runtime = hosts.get("prod").expect("replacement runtime");
        assert_eq!(
            runtime.status.state,
            RemoteHostState::Online,
            "stale monitor clobbered the replacement runtime"
        );
        assert!(
            runtime
                .channel
                .as_ref()
                .map(|channel| Arc::ptr_eq(channel, &new_channel))
                .unwrap_or(false),
            "replacement channel must remain installed"
        );
    }

    #[tokio::test]
    async fn spawn_monitor_requires_exact_generation_and_starts_for_current() {
        let fixture = Fixture::new("monitor-exact");
        let mut host = remote_host_config(&fixture.root, "env-a");
        host.reconnect.enabled = false;
        let manager = manager_with(
            &fixture,
            test_config(host, Vec::new(), Vec::new(), Vec::new()),
        );
        let old_generation = manager.config_generation();
        let mut new_host = remote_host_config(&fixture.root, "env-b");
        new_host.hostname = "new.example".to_string();
        new_host.reconnect.enabled = false;
        manager.set_config(test_config(new_host, Vec::new(), Vec::new(), Vec::new()));
        let generation = manager.config_generation();
        let channel: Arc<dyn RemoteChannel> = Arc::new(ScriptedChannel::new());
        install_online(&manager, "prod", 7, channel.clone(), 1);
        manager.spawn_monitor("prod", old_generation, 1);
        {
            let hosts = manager.hosts.lock().expect("hosts");
            assert!(
                !hosts.get("prod").expect("runtime").monitor_started,
                "stale generation must not claim the monitor slot"
            );
        }
        manager.spawn_monitor("prod", generation, 1);
        {
            let hosts = manager.hosts.lock().expect("hosts");
            assert!(
                hosts.get("prod").expect("runtime").monitor_started,
                "current monitor must start"
            );
        }
        channel.close().await;
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        loop {
            let status = manager.status("prod").expect("status");
            if status.state == RemoteHostState::Offline {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "monitor did not observe closed channel; state={:?}",
                status.state
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn automatic_reconnect_does_not_install_into_replacement_lifecycle() {
        let fixture = Fixture::new("reconnect-replacement");
        let mut host = remote_host_config(&fixture.root, "env-a");
        host.reconnect.base_ms = 10;
        host.reconnect.max_ms = 10;
        host.reconnect.max_attempts = 2;
        let old_config = test_config(host.clone(), Vec::new(), Vec::new(), Vec::new());
        let manager = manager_with(&fixture, old_config);
        let old_channel: Arc<dyn RemoteChannel> = Arc::new(ScriptedChannel::new());
        let old_launcher = Arc::new(GatedLauncher::with_channel(old_channel.clone()));
        manager.set_launcher(old_launcher.clone());
        let initial = {
            let connect_manager = manager.clone();
            let task = tokio::spawn(async move { connect_manager.connect("prod").await });
            old_launcher.started.notified().await;
            old_launcher.release.notify_one();
            task.await
                .expect("initial connect task")
                .expect("initial connect")
        };
        assert_eq!(initial.state, RemoteHostState::Online);
        old_channel.close().await;
        tokio::time::timeout(Duration::from_secs(3), old_launcher.started.notified())
            .await
            .expect("automatic reconnect launch");
        let mut new_host = remote_host_config(&fixture.root, "env-b");
        new_host.hostname = "new.example".to_string();
        new_host.reconnect.enabled = false;
        manager.set_config(test_config(new_host, Vec::new(), Vec::new(), Vec::new()));
        let new_channel: Arc<dyn RemoteChannel> = Arc::new(ScriptedChannel::new());
        let new_launcher = Arc::new(GatedLauncher::with_channel(new_channel.clone()));
        new_launcher.release.notify_one();
        manager.set_launcher(new_launcher);
        let replacement = manager.connect("prod").await.expect("replacement connect");
        assert_eq!(replacement.state, RemoteHostState::Online);
        let barrier = manager.arm_test_barrier(TestBarrierStage::BeforeLifecycleCommit);
        old_launcher.release.notify_one();
        tokio::time::timeout(Duration::from_secs(3), barrier.reached.notified())
            .await
            .expect("stale reconnect reaches commit barrier");
        barrier.release.notify_one();
        tokio::time::sleep(Duration::from_millis(100)).await;
        let hosts = manager.hosts.lock().expect("hosts");
        let runtime = hosts.get("prod").expect("replacement runtime");
        assert!(
            runtime
                .channel
                .as_ref()
                .map(|channel| Arc::ptr_eq(channel, &new_channel))
                .unwrap_or(false),
            "stale automatic reconnect installed into replacement lifecycle"
        );
        assert_eq!(
            runtime.status.state,
            RemoteHostState::Online,
            "stale automatic reconnect clobbered replacement state"
        );
        assert!(
            runtime.status.last_error.is_none(),
            "stale automatic reconnect left flags on replacement: {:?}",
            runtime.status.last_error
        );
    }

    #[tokio::test]
    async fn disconnect_removal_during_close_returns_typed_error_without_panic() {
        let fixture = Fixture::new("disconnect-remove");
        let host = remote_host_config(&fixture.root, "env-a");
        let manager = manager_with(
            &fixture,
            test_config(host, Vec::new(), Vec::new(), Vec::new()),
        );
        let gate = Arc::new(CloseGateChannel::new());
        install_online(&manager, "prod", 7, gate.clone(), 1);
        let disconnect_manager = manager.clone();
        let task = tokio::spawn(async move { disconnect_manager.disconnect("prod").await });
        tokio::time::timeout(Duration::from_secs(3), gate.started.notified())
            .await
            .expect("disconnect must start closing captured channel");
        manager.set_config(R8bConfig {
            generation: 0,
            hosts: Vec::new(),
            bindings: Vec::new(),
            grants: GrantStore::new(),
            container_grants: Vec::new(),
        });
        gate.release.notify_one();
        let error = task
            .await
            .expect("disconnect task must not panic on host removal")
            .expect_err("removed host must return a typed error");
        assert_eq!(error.code, ErrorCode::Disconnected);
        assert_eq!(gate.calls(), 0, "disconnect must not issue RPCs");
        assert!(gate.is_closed(), "captured channel close must complete");
        assert!(
            manager.host_config("prod").is_none(),
            "removed host must stay removed"
        );
    }

    #[tokio::test]
    async fn disconnect_replacement_during_close_does_not_return_new_host_status() {
        let fixture = Fixture::new("disconnect-replace");
        let host = remote_host_config(&fixture.root, "env-a");
        let manager = manager_with(
            &fixture,
            test_config(host, Vec::new(), Vec::new(), Vec::new()),
        );
        let gate = Arc::new(CloseGateChannel::new());
        install_online(&manager, "prod", 7, gate.clone(), 1);
        let disconnect_manager = manager.clone();
        let task = tokio::spawn(async move { disconnect_manager.disconnect("prod").await });
        tokio::time::timeout(Duration::from_secs(3), gate.started.notified())
            .await
            .expect("disconnect must start closing captured channel");
        let mut new_host = remote_host_config(&fixture.root, "env-b");
        new_host.hostname = "new.example".to_string();
        manager.set_config(test_config(new_host, Vec::new(), Vec::new(), Vec::new()));
        gate.release.notify_one();
        let error = task
            .await
            .expect("disconnect task must not panic on host replacement")
            .expect_err("replaced host must not return the new host status");
        assert_eq!(error.code, ErrorCode::Disconnected);
        assert_eq!(gate.calls(), 0, "disconnect must not issue RPCs");
        assert!(gate.is_closed(), "captured channel close must complete");
        let hosts = manager.hosts.lock().expect("hosts");
        let runtime = hosts.get("prod").expect("replacement runtime");
        assert!(
            runtime.channel.is_none(),
            "replacement must not receive captured channel"
        );
        assert_eq!(runtime.status.state, RemoteHostState::Configured);
    }

    #[tokio::test]
    async fn dispatch_grant_expiry_after_claim_before_rpc_is_refused_without_channel_call() {
        let fixture = Fixture::new("dispatch-grant-expiry");
        let env = EnvironmentId::new("env-a").expect("env");
        let host = remote_host_config(&fixture.root, "env-a");
        let session = session_ref(&env);
        let binding = test_binding(&host, &env);
        let config = test_config(
            host.clone(),
            vec![send_grant(&env, &session, 60_000)],
            Vec::new(),
            vec![binding.clone()],
        );
        let manager = manager_with(&fixture, config);
        let channel = Arc::new(ScriptedChannel::new().with(
            "adapter.dispatch",
            json!({
                "accepted": true,
                "requestId": "req-1",
                "status": "completed",
                "sendCount": 1
            }),
        ));
        install_online(&manager, "prod", 7, channel.clone(), 1);
        let scope = RequestScope {
            environment_id: env.clone(),
            installation_id: Some("install-1".to_string()),
            session_ref: Some(session.clone()),
            task_id: None,
            request_id: Some("req-1".to_string()),
        };
        let params = json!({
            "sessionRef": serde_json::to_value(&session).expect("session"),
            "text": "hello",
            "requestId": "req-1"
        });
        // Барьер BeforeDispatchRpc стоит ПОСЛЕ durable claim и ДО финальной
        // проверки grant/channel RPC: истекаем grant, не меняя generation,
        // затем отпускаем RPC-путь.
        let barrier = manager.arm_test_barrier(TestBarrierStage::BeforeDispatchRpc);
        let mut transport =
            RemoteAdapterTransport::new(Arc::clone(&manager), host.clone(), binding.clone());
        let task = tokio::spawn(async move {
            transport
                .call_scoped("sendMessage", params, Some(scope))
                .await
        });
        tokio::time::timeout(Duration::from_secs(3), barrier.reached.notified())
            .await
            .expect("dispatch reaches pre-RPC barrier");
        manager
            .config
            .lock()
            .expect("config")
            .grants
            .expire_all_for_test();
        barrier.release.notify_one();
        let error = task
            .await
            .expect("dispatch task")
            .expect_err("истёкший grant обязан отклонить RPC");
        assert_eq!(error.code, ErrorCode::PermissionRequired, "{error:?}");
        assert!(
            channel.calls().is_empty(),
            "истёкший grant не должен делать adapter.dispatch RPC"
        );
        {
            let state = manager.state.lock().expect("state");
            let record = state.dispatches.values().next().expect("dispatch record");
            assert_eq!(record.status, "unknown", "{record:?}");
            assert!(record.result.is_none(), "{record:?}");
        }

        // Повтор с тем же payload — outcome_unknown без повторного RPC.
        // Восстанавливаем живой grant без смены generation: duplicate обязан
        // найти уже существующую unknown-запись и не повторять RPC.
        manager.config.lock().expect("config").grants =
            GrantStore::from(vec![send_grant(&env, &session, 60_000)]);
        let env_dup = env.clone();
        let session_dup = session.clone();
        let mut duplicate_transport =
            RemoteAdapterTransport::new(Arc::clone(&manager), host, binding);
        let duplicate = duplicate_transport
            .call_scoped(
                "sendMessage",
                json!({
                    "sessionRef": serde_json::to_value(&session).expect("session"),
                    "text": "hello",
                    "requestId": "req-1"
                }),
                Some(RequestScope {
                    environment_id: env_dup,
                    installation_id: Some("install-1".to_string()),
                    session_ref: Some(session_dup),
                    task_id: None,
                    request_id: Some("req-1".to_string()),
                }),
            )
            .await
            .expect("duplicate lookup is not an error");
        assert_eq!(
            duplicate.get("deduplicated").and_then(Value::as_bool),
            Some(true),
            "{duplicate:?}"
        );
        assert_eq!(
            duplicate.get("status").and_then(Value::as_str),
            Some("outcome_unknown"),
            "{duplicate:?}"
        );
        assert!(
            channel.calls().is_empty(),
            "duplicate после unknown не должен повторять RPC"
        );
    }

    fn stdout_from_child(child: &mut Child) -> Option<ChildStdout> {
        child.stdout.take()
    }
}
