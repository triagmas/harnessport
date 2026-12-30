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
use harnessport_protocol::identity::{EnvironmentId, HostOs};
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
use std::path::{Component, Path as FsPath, PathBuf};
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

const R8B_GRANT_PERMISSIONS: [&str; 12] = [
    "remote.host.read",
    "remote.connect",
    "remote.inventory.read",
    "remote.events.read",
    "container.inspect",
    "container.attach",
    "session.read",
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
    let ssh_program = absolute_regular_file(&raw.ssh_program, "ssh_program")?;
    let identity_file = absolute_regular_file(&raw.identity_file, "identity_file")?;
    let known_hosts = absolute_regular_file(&raw.known_hosts, "known_hosts")?;
    #[cfg(unix)]
    {
        if unix_mode_enforced(&ssh_program) {
            use std::os::unix::fs::PermissionsExt;
            let exec = std::fs::metadata(&ssh_program)
                .map_err(|error| PortError::invalid_input(error.to_string()))?
                .permissions()
                .mode();
            if exec & 0o111 == 0 {
                return Err(PortError::invalid_input(
                    "ssh_program должен быть исполняемым",
                ));
            }
        }
        if unix_mode_enforced(&identity_file) {
            use std::os::unix::fs::PermissionsExt;
            let key_mode = std::fs::metadata(&identity_file)
                .map_err(|error| PortError::invalid_input(error.to_string()))?
                .permissions()
                .mode();
            if key_mode & 0o077 != 0 {
                return Err(PortError::new(
                    ErrorCode::PermissionRequired,
                    "identity_file должен быть доступен только владельцу (0600)",
                ));
            }
        }
    }
    check_not_group_world_writable(&known_hosts, "known_hosts")?;
    let ssh_config = match &raw.ssh_config {
        Some(path) => {
            let path = absolute_regular_file(path, "ssh_config")?;
            check_not_group_world_writable(&path, "ssh_config")?;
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

fn absolute_regular_file(path: &FsPath, name: &str) -> Result<PathBuf, PortError> {
    if !path.is_absolute() {
        return Err(PortError::invalid_input(format!(
            "{name} должен быть абсолютным"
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
    let meta = std::fs::symlink_metadata(path)
        .map_err(|error| PortError::invalid_input(format!("{name}: {error}")))?;
    if !meta.file_type().is_file() {
        return Err(PortError::invalid_input(format!(
            "{name} должен быть обычным файлом"
        )));
    }
    Ok(path.to_path_buf())
}

/// Probes whether POSIX mode bits are actually enforced on this filesystem
/// (drvfs on `/mnt/f` reports 0777 for everything). On such mounts the mode
/// check cannot distinguish safe files; ACL enforcement is NOT VERIFIED by
/// hermetic tests, matching the approved plan.
#[cfg(unix)]
fn unix_mode_enforced(path: &FsPath) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let Some(parent) = path.parent() else {
        return true;
    };
    let probe = parent.join(format!(".r8b-mode-probe-{}", std::process::id()));
    if std::fs::write(&probe, b"x").is_err() {
        return true;
    }
    let enforced = std::fs::set_permissions(&probe, std::fs::Permissions::from_mode(0o600)).is_ok()
        && std::fs::metadata(&probe)
            .map(|meta| meta.permissions().mode() & 0o777 == 0o600)
            .unwrap_or(true);
    let _ = std::fs::remove_file(&probe);
    enforced
}

fn check_not_group_world_writable(path: &FsPath, name: &str) -> Result<(), PortError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if unix_mode_enforced(path) {
            let mode = std::fs::metadata(path)
                .map_err(|error| PortError::invalid_input(format!("{name}: {error}")))?
                .permissions()
                .mode();
            if mode & 0o022 != 0 {
                return Err(PortError::new(
                    ErrorCode::PermissionRequired,
                    format!("{name} не должен быть group/world-writable"),
                ));
            }
        }
    }
    #[cfg(not(unix))]
    let _ = (path, name);
    Ok(())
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
    if !host.ssh_program.is_absolute() || !host.ssh_program.is_file() {
        return Err(PortError::invalid_input("ssh_program недоступен"));
    }
    validate_hostname(&host.hostname)?;
    validate_user(&host.user)?;
    validate_remote_path(&host.remote_connector, "remote_connector")?;
    validate_remote_path(&host.remote_config, "remote_config")?;
    validate_known_hosts(
        &host.known_hosts,
        &host.hostname,
        host.port,
        &host.host_key_fingerprint,
    )?;
    if host
        .identity_file
        .components()
        .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
        || !host.identity_file.is_absolute()
    {
        return Err(PortError::invalid_input(
            "identity_file должен быть абсолютным без . и ..",
        ));
    }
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
        self.stdout
            .read_until(b'\n', &mut line)
            .await
            .map_err(|_| {
                PortError::new(ErrorCode::Disconnected, "ssh transport чтение не удалось")
            })?;
        if line.is_empty() {
            return Err(PortError::new(
                ErrorCode::Disconnected,
                "ssh transport закрыт",
            ));
        }
        if line.len() > MAX_FRAME_BYTES {
            return Err(PortError::new(
                ErrorCode::EngineError,
                "ssh frame превышает лимит",
            ));
        }
        String::from_utf8(line)
            .map(|line| line.trim_end_matches(['\r', '\n']).to_string())
            .map_err(|_| PortError::new(ErrorCode::EngineError, "ssh frame не UTF-8"))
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
            PortError::new(ErrorCode::Disconnected, "ssh transport запись не удалась")
        })?;
        self.stdin.flush().await.map_err(|_| {
            PortError::new(ErrorCode::Disconnected, "ssh transport flush не удался")
        })?;
        let response_line = self.read_line().await?;
        if response_line.len() > MAX_FRAME_BYTES {
            return Err(PortError::new(
                ErrorCode::EngineError,
                "ssh frame превышает лимит",
            ));
        }
        let response: WireResponse = serde_json::from_str(&response_line).map_err(|_| {
            PortError::new(
                ErrorCode::EngineError,
                "malformed JSON-RPC ответ ssh transport",
            )
        })?;
        if response.jsonrpc != "2.0" || response.id != id {
            return Err(PortError::new(
                ErrorCode::IncompatibleVersion,
                "ssh transport ответ не соответствует запросу",
            ));
        }
        if let Some(error) = response.error {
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
                if let Err(error) = &result {
                    if matches!(error.code, ErrorCode::Disconnected | ErrorCode::EngineError) {
                        inner.closed = true;
                        self.atomic_closed
                            .store(true, std::sync::atomic::Ordering::Relaxed);
                    }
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
            .await
            .map_err(|error| {
                // Before a verified handshake a closed ssh channel means ssh
                // failed to authenticate/connect; keep that explicit instead
                // of retrying a credential failure.
                if error.code == ErrorCode::Disconnected {
                    PortError::new(
                        ErrorCode::NotAuthenticated,
                        "ssh transport завершился до handshake",
                    )
                } else {
                    error
                }
            })?;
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
const SEEN_EVENT_LIMIT: usize = 512;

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
    pub created_at: String,
    pub updated_at: String,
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
        let path = directory.join(STATE_FILE);
        let mut state: Self = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| {
                PortError::new(
                    ErrorCode::JournalUnavailable,
                    format!("r8b-state.json повреждён: {error}"),
                )
            })?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Self {
                version: R8B_PROTOCOL_VERSION.to_string(),
                ..Self::default()
            },
            Err(error) => {
                return Err(PortError::new(
                    ErrorCode::JournalUnavailable,
                    format!("r8b-state.json: {error}"),
                ));
            }
        };
        if state.version != R8B_PROTOCOL_VERSION {
            return Err(PortError::new(
                ErrorCode::IncompatibleVersion,
                "r8b-state.json version несовместим",
            ));
        }
        // In-flight attachments are not alive across Core restart.
        for attachment in state.attachments.values_mut() {
            if attachment.detached_at.is_none() {
                attachment.interrupted = true;
            }
        }
        state.save(directory)?;
        Ok(state)
    }

    pub fn save(&self, directory: &FsPath) -> Result<(), PortError> {
        let path = directory.join(STATE_FILE);
        let temporary = directory.join(format!("{STATE_FILE}.tmp"));
        let bytes = serde_json::to_vec_pretty(self).map_err(|error| {
            PortError::new(
                ErrorCode::JournalUnavailable,
                format!("r8b-state.json: {error}"),
            )
        })?;
        std::fs::write(&temporary, bytes).map_err(|error| {
            PortError::new(
                ErrorCode::JournalUnavailable,
                format!("r8b-state.json: {error}"),
            )
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&temporary, &path).map_err(|error| {
            PortError::new(
                ErrorCode::JournalUnavailable,
                format!("r8b-state.json: {error}"),
            )
        })?;
        Ok(())
    }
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

/// Owns R8b configuration, live host sessions, durable metadata and grants.
pub struct R8bManager {
    config: Mutex<R8bConfig>,
    hosts: Mutex<HashMap<String, HostRuntime>>,
    state: Mutex<R8bState>,
    state_dir: PathBuf,
    launcher: Mutex<Arc<dyn RemoteLauncher>>,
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
        })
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

    /// Replaces config, drops stale sessions and resets runtime states.
    pub fn set_config(&self, mut config: R8bConfig) {
        let generation = self
            .config
            .lock()
            .expect("r8b config")
            .generation
            .wrapping_add(1);
        config.generation = generation;
        let mut hosts = self.hosts.lock().expect("r8b hosts");
        // Close channels for hosts whose config changed or disappeared.
        let existing: Vec<(String, Option<Arc<dyn RemoteChannel>>)> = hosts
            .iter_mut()
            .map(|(id, runtime)| {
                let channel = runtime.channel.take();
                runtime.generation = 0;
                (id.clone(), channel)
            })
            .collect();
        *self.config.lock().expect("r8b config") = config.clone();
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
        drop(hosts);
        for (_, channel) in existing {
            if let Some(channel) = channel {
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    handle.spawn(async move { channel.close().await });
                }
            }
        }
    }

    fn persist_state(&self) -> Result<(), PortError> {
        let state = self.state.lock().expect("r8b state");
        state.save(&self.state_dir)
    }

    pub fn statuses(&self) -> Vec<RemoteHostStatus> {
        let config = self.config.lock().expect("r8b config");
        let hosts = self.hosts.lock().expect("r8b hosts");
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
        let host = self
            .host_config(host_id)
            .ok_or_else(|| PortError::new(ErrorCode::NotFound, "remote host не сконфигурирован"))?;
        let generation = self.config_generation();
        let seq = {
            let mut hosts = self.hosts.lock().expect("r8b hosts");
            let runtime = hosts.get_mut(host_id).ok_or_else(|| {
                PortError::new(ErrorCode::NotFound, "remote host не сконфигурирован")
            })?;
            runtime.desired_online = true;
            runtime.connect_seq = runtime.connect_seq.wrapping_add(1);
            runtime.status.state = RemoteHostState::Connecting;
            runtime.status.last_error = None;
            runtime.status.attempt = 0;
            runtime.status.next_retry_at = None;
            runtime.channel = None;
            runtime.inventory = None;
            runtime.connect_seq
        };
        let expected_epoch = self
            .state
            .lock()
            .expect("r8b state")
            .epochs
            .get(host_id)
            .copied();
        let launcher = Arc::clone(&*self.launcher.lock().expect("launcher"));
        let outcome = launcher.launch(&host, expected_epoch).await;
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
        {
            let mut hosts = self.hosts.lock().expect("r8b hosts");
            let allowed = hosts
                .get(host_id)
                .map(|runtime| {
                    runtime.connect_seq == seq
                        && runtime.generation == generation
                        && runtime.desired_online
                })
                .unwrap_or(false);
            if !allowed {
                drop(hosts);
                return Err(PortError::new(
                    ErrorCode::Disconnected,
                    "connect отменён сменой конфигурации/disconnect",
                ));
            }
            if let Some(runtime) = hosts.get_mut(host_id) {
                runtime.status.state = RemoteHostState::Authenticating;
            }
        }
        if let Err(error) = validate_handshake(&host, &session.handshake, expected_epoch) {
            session.channel.close().await;
            let failure_state = classify_connect_error(&error);
            let mut hosts = self.hosts.lock().expect("r8b hosts");
            if let Some(runtime) = hosts.get_mut(host_id) {
                if runtime.connect_seq == seq {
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
        let save_result = {
            let mut state = self.state.lock().expect("r8b state");
            state.epochs.insert(host_id.to_string(), epoch);
            state.save(&self.state_dir)
        };
        if let Err(error) = save_result {
            session.channel.close().await;
            return Err(error);
        }
        let now = now_rfc3339();
        let channel = Arc::clone(&session.channel);
        {
            let mut hosts = self.hosts.lock().expect("r8b hosts");
            let allowed = hosts
                .get(host_id)
                .map(|runtime| {
                    runtime.connect_seq == seq
                        && runtime.generation == generation
                        && runtime.desired_online
                })
                .unwrap_or(false);
            if !allowed {
                drop(hosts);
                return Err(PortError::new(
                    ErrorCode::Disconnected,
                    "connect отменён сменой конфигурации/disconnect",
                ));
            }
            let runtime = hosts.get_mut(host_id).expect("checked");
            runtime.status.state = RemoteHostState::Online;
            runtime.status.last_seen_at = Some(now.clone());
            runtime.status.connected_since = Some(now);
            runtime.status.attempt = 0;
            runtime.status.next_retry_at = None;
            runtime.status.last_error = None;
            runtime.journal_epoch = Some(epoch);
            runtime.channel = Some(channel);
            runtime.inventory = None;
            runtime.monitor_started = false;
        }
        // Best-effort re-subscribe of persisted streams; Core keeps its own
        // confirmed cursor and resumes polling from it.
        let _ = self.resubscribe_streams(host_id).await;
        // Reconcile unresolved dispatches read-only; never resend.
        let _ = self.reconcile_dispatches(host_id).await;
        // Best-effort initial read-only inventory refresh.
        let _ = self.refresh_inventory(host_id).await;
        self.spawn_monitor(host_id, generation, seq);
        Ok(self.status(host_id).expect("status"))
    }

    pub async fn disconnect(
        self: &Arc<Self>,
        host_id: &str,
    ) -> Result<RemoteHostStatus, PortError> {
        let channel = {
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
            runtime.channel.take()
        };
        if let Some(channel) = channel {
            channel.close().await;
        }
        Ok(self.status(host_id).expect("status"))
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

    fn channel(&self, host_id: &str) -> Result<Arc<dyn RemoteChannel>, PortError> {
        self.ensure_online(host_id)?;
        self.hosts
            .lock()
            .expect("r8b hosts")
            .get(host_id)
            .and_then(|runtime| runtime.channel.clone())
            .ok_or_else(|| PortError::new(ErrorCode::RemoteUnavailable, "remote host не online"))
    }

    /// Performs a scoped channel call and tracks transport loss.
    pub(crate) async fn channel_call(
        self: &Arc<Self>,
        host_id: &str,
        method: &str,
        params: Value,
        scope: Option<RequestScope>,
    ) -> Result<Value, PortError> {
        let channel = self.channel(host_id)?;
        let result = channel.call(method, params, scope).await;
        if let Err(error) = &result {
            if matches!(
                error.code,
                ErrorCode::Disconnected | ErrorCode::RemoteUnavailable | ErrorCode::Timeout
            ) || channel.is_closed()
            {
                self.mark_reconnecting(host_id);
            }
        }
        result
    }

    /// Synchronously marks an online host as reconnecting. The per-host
    /// monitor task drives bounded backoff, keeping async future types
    /// acyclic across the reconnect/refresh path.
    fn mark_reconnecting(&self, host_id: &str) {
        let mut hosts = self.hosts.lock().expect("r8b hosts");
        if let Some(runtime) = hosts.get_mut(host_id) {
            if runtime.status.state == RemoteHostState::Online {
                runtime.status.state = RemoteHostState::Reconnecting;
                runtime.status.connected_since = None;
                runtime.status.last_error = Some(RemoteError {
                    code: ErrorCode::RemoteUnavailable,
                    message: sanitize_error(ErrorCode::RemoteUnavailable),
                });
                runtime.inventory = None;
                runtime.status.attempt = 0;
            }
        }
        drop(hosts);
        // In-flight observe attachments become interrupted on session loss.
        let mut changed = false;
        {
            let mut state = self.state.lock().expect("r8b state");
            for attachment in state.attachments.values_mut() {
                if attachment.host_id == host_id
                    && attachment.detached_at.is_none()
                    && !attachment.interrupted
                {
                    attachment.interrupted = true;
                    changed = true;
                }
            }
        }
        if changed {
            let _ = self.persist_state();
        }
    }

    async fn reconnect_once(
        self: &Arc<Self>,
        host_id: &str,
        host: &RemoteHostConfig,
        seq: u64,
    ) -> Result<(), PortError> {
        let expected_epoch = self
            .state
            .lock()
            .expect("r8b state")
            .epochs
            .get(host_id)
            .copied();
        let launcher = Arc::clone(&*self.launcher.lock().expect("launcher"));
        let session = launcher.launch(host, expected_epoch).await?;
        if let Err(error) = validate_handshake(host, &session.handshake, expected_epoch) {
            session.channel.close().await;
            return Err(error);
        }
        let generation = self.config_generation();
        let allowed = {
            let hosts = self.hosts.lock().expect("r8b hosts");
            hosts
                .get(host_id)
                .map(|runtime| {
                    runtime.connect_seq == seq
                        && runtime.generation == generation
                        && runtime.desired_online
                })
                .unwrap_or(false)
        };
        if !allowed {
            session.channel.close().await;
            return Err(PortError::new(ErrorCode::Disconnected, "reconnect отменён"));
        }
        {
            let mut hosts = self.hosts.lock().expect("r8b hosts");
            let runtime = hosts.get_mut(host_id).expect("checked");
            let now = now_rfc3339();
            runtime.status.state = RemoteHostState::Online;
            runtime.status.last_seen_at = Some(now.clone());
            runtime.status.connected_since = Some(now);
            runtime.status.attempt = 0;
            runtime.status.next_retry_at = None;
            runtime.status.last_error = None;
            runtime.journal_epoch = Some(session.handshake.journal_epoch);
            runtime.channel = Some(Arc::clone(&session.channel));
            runtime.inventory = None;
        }
        let _ = self.resubscribe_streams(host_id).await;
        let _ = self.reconcile_dispatches(host_id).await;
        let _ = self.refresh_inventory(host_id).await;
        self.spawn_monitor(host_id, generation, seq);
        Ok(())
    }

    /// Re-registers persisted event streams after connect/reconnect without
    /// overwriting Core's confirmed cursor: the connector subscribe response
    /// reports its latest cursor, while replay must continue after the last
    /// cursor Core actually delivered.
    async fn resubscribe_streams(self: &Arc<Self>, host_id: &str) -> Result<(), PortError> {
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
                .channel_call(host_id, "events.subscribe", json!({"stream": stream}), None)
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
        {
            let mut hosts = self.hosts.lock().expect("r8b hosts");
            if let Some(runtime) = hosts.get_mut(host_id) {
                if runtime.monitor_started {
                    return;
                }
                runtime.monitor_started = true;
            }
        }
        let weak = Arc::downgrade(self);
        let host_id = host_id.to_string();
        tokio::spawn(async move {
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
                    if runtime.generation != generation
                        || runtime.connect_seq != seq
                        || !runtime.desired_online
                    {
                        return;
                    }
                    (
                        runtime.status.state,
                        runtime.status.attempt,
                        runtime.channel.clone(),
                    )
                };
                let (state, attempt, channel) = snapshot;
                match state {
                    RemoteHostState::Online => {
                        if channel.map(|channel| channel.is_closed()).unwrap_or(true) {
                            manager.mark_reconnecting(&host_id);
                        }
                    }
                    RemoteHostState::Reconnecting => {
                        let Some(host) = manager.host_config(&host_id) else {
                            return;
                        };
                        if !host.reconnect.enabled {
                            let mut hosts = manager.hosts.lock().expect("r8b hosts");
                            if let Some(runtime) = hosts.get_mut(&host_id) {
                                if runtime.status.state == RemoteHostState::Reconnecting {
                                    runtime.status.state = RemoteHostState::Offline;
                                    runtime.status.next_retry_at = None;
                                }
                            }
                            return;
                        }
                        if attempt >= host.reconnect.max_attempts {
                            let mut hosts = manager.hosts.lock().expect("r8b hosts");
                            if let Some(runtime) = hosts.get_mut(&host_id) {
                                if runtime.status.state == RemoteHostState::Reconnecting {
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
                            if runtime.status.state != RemoteHostState::Reconnecting
                                || !runtime.desired_online
                                || runtime.connect_seq != seq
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
                                    runtime.desired_online
                                        && runtime.connect_seq == seq
                                        && runtime.status.state == RemoteHostState::Reconnecting
                                })
                                .unwrap_or(false)
                        };
                        if !still_wanted {
                            return;
                        }
                        match manager.reconnect_once(&host_id, &host, seq).await {
                            Ok(()) => {}
                            Err(error) if !retryable(&error) => {
                                let mut hosts = manager.hosts.lock().expect("r8b hosts");
                                if let Some(runtime) = hosts.get_mut(&host_id) {
                                    if runtime.connect_seq == seq {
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
                                    if runtime.connect_seq == seq {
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
        let host = self
            .host_config(host_id)
            .ok_or_else(|| PortError::new(ErrorCode::NotFound, "remote host не сконфигурирован"))?;
        let value = self
            .channel_call(host_id, "runtime.inventory", json!({}), None)
            .await?;
        let inventory: RuntimeInventory =
            serde_json::from_value(value.get("inventory").cloned().unwrap_or(Value::Null))
                .map_err(|_| {
                    PortError::new(ErrorCode::NotVerified, "remote inventory shape невалиден")
                })?;
        validate_remote_inventory(&host, &inventory)?;
        let mut hosts = self.hosts.lock().expect("r8b hosts");
        if let Some(runtime) = hosts.get_mut(host_id) {
            runtime.inventory = Some(inventory.clone());
            runtime.status.last_seen_at = Some(now_rfc3339());
        }
        Ok(inventory)
    }

    pub async fn inventory(self: &Arc<Self>, host_id: &str) -> Result<RuntimeInventory, PortError> {
        self.ensure_online(host_id)?;
        let cached = self
            .hosts
            .lock()
            .expect("r8b hosts")
            .get(host_id)
            .and_then(|runtime| runtime.inventory.clone());
        match cached {
            Some(inventory) => Ok(inventory),
            None => self.refresh_inventory(host_id).await,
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
        if self.config_generation() != expected_generation {
            return Err(PortError::permission_required(
                "R8b конфигурация изменилась во время вызова",
            ));
        }
        let result = self.channel_call(host_id, method, params, scope).await?;
        if self.config_generation() != expected_generation {
            return Err(PortError::permission_required(
                "R8b grant отозван во время вызова",
            ));
        }
        Ok(result)
    }

    async fn reconcile_dispatches(self: &Arc<Self>, host_id: &str) {
        let pending: Vec<(String, String)> = {
            let state = self.state.lock().expect("r8b state");
            state
                .dispatches
                .values()
                .filter(|record| {
                    record.host_id == host_id
                        && matches!(record.status.as_str(), "dispatching" | "unknown")
                })
                .map(|record| (record.dispatch_id.clone(), record.adapter_id.clone()))
                .collect()
        };
        for (dispatch_id, adapter_id) in pending {
            let result = self
                .channel_call(
                    host_id,
                    "adapter.dispatch_status",
                    json!({"adapter_id": adapter_id, "dispatch_id": dispatch_id}),
                    None,
                )
                .await;
            let Ok(value) = result else {
                continue;
            };
            let Some(entry) = value.get("entry").filter(|entry| !entry.is_null()) else {
                continue;
            };
            let status = entry
                .get("state")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let mut state = self.state.lock().expect("r8b state");
            let Some(record) = state.dispatches.get_mut(&dispatch_id) else {
                continue;
            };
            match status {
                "completed" => {
                    record.status = "completed".to_string();
                    record.result = entry.get("response").cloned();
                }
                "failed" => {
                    record.status = "failed".to_string();
                    record.error = entry
                        .get("error")
                        .and_then(|value| serde_json::from_value::<PortError>(value.clone()).ok())
                        .map(|error| RemoteError {
                            code: error.code,
                            message: sanitize_error(error.code),
                        });
                }
                _ => {}
            }
            record.updated_at = now_rfc3339();
            drop(state);
            let _ = self.persist_state();
        }
    }

    // ------------------------------------------------------------------
    // Container observe (no remote mutation)
    // ------------------------------------------------------------------

    async fn inspect_container(
        self: &Arc<Self>,
        host_id: &str,
        kind: RuntimeKind,
        container_id: &str,
    ) -> Result<(ContainerCandidate, String), PortError> {
        let host = self
            .host_config(host_id)
            .ok_or_else(|| PortError::new(ErrorCode::NotFound, "remote host не сконфигурирован"))?;
        let value = self
            .channel_call(
                host_id,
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
    fn find_container_grant(
        &self,
        permission: &str,
        host_id: &str,
        environment: &EnvironmentId,
        runtime: RuntimeKind,
        daemon_id: Option<&str>,
        container_id: &str,
        task_id: Option<&str>,
    ) -> Result<RemoteContainerGrant, PortError> {
        let generation = self.config_generation();
        let config = self.config.lock().expect("r8b config");
        if config.generation != generation {
            return Err(PortError::permission_required("R8b config изменился"));
        }
        let now = SystemTime::now();
        config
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
            })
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
        self.find_container_grant(
            "container.attach",
            host_id,
            environment,
            kind,
            None,
            container_id,
            task_id,
        )?;
        let generation = self.config_generation();
        let (candidate, daemon_id) = self.inspect_container(host_id, kind, container_id).await?;
        // Recheck after await and with full identity before local mutation.
        if self.config_generation() != generation {
            return Err(PortError::permission_required(
                "R8b config изменился во время inspect",
            ));
        }
        self.find_container_grant(
            "container.attach",
            host_id,
            environment,
            kind,
            Some(&daemon_id),
            &candidate.id,
            task_id,
        )?;
        let key = attachment_key(host_id, environment, kind, &daemon_id, &candidate.id);
        let now = now_rfc3339();
        let record = RemoteContainerAttachment {
            host_id: host_id.to_string(),
            environment_id: environment.clone(),
            runtime: runtime_label(kind).to_string(),
            daemon_id,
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
            state.attachments.insert(key, record.clone());
        }
        self.persist_state()?;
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
        let host = self
            .host_config(host_id)
            .ok_or_else(|| PortError::new(ErrorCode::NotFound, "remote host не сконфигурирован"))?;
        if &host.environment_id != environment {
            return Err(PortError::permission_required(
                "host/environment не совпадает с remote конфигурацией",
            ));
        }
        let mut state = self.state.lock().expect("r8b state");
        let key = state
            .attachments
            .iter()
            .find(|(_, record)| {
                record.host_id == host_id
                    && &record.environment_id == environment
                    && record.runtime == runtime_label(kind)
                    && record.container_id == container_id
                    && record.detached_at.is_none()
            })
            .map(|(key, _)| key.clone())
            .ok_or_else(|| PortError::new(ErrorCode::NotFound, "attachment не найден"))?;
        let record = state.attachments.get_mut(&key).expect("attachment");
        // Grant must still match the stored daemon/full id.
        let grant = self.find_container_grant(
            "container.attach",
            host_id,
            environment,
            kind,
            Some(&record.daemon_id),
            &record.container_id,
            record.task_id.as_deref(),
        )?;
        let _ = grant;
        record.detached_at = Some(now_rfc3339());
        let removed = record.clone();
        state.attachments.remove(&key);
        drop(state);
        self.persist_state()?;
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
        let value = self
            .channel_call(host_id, "events.subscribe", json!({"stream": stream}), None)
            .await?;
        let cursor = value
            .get("cursor")
            .and_then(Value::as_u64)
            .unwrap_or_default();
        let epoch = value
            .get("journal_epoch")
            .and_then(Value::as_u64)
            .unwrap_or_default();
        let epoch = self.verify_epoch(host_id, epoch)?;
        let _ = self.subscribe_events_bind_cursor(host_id, stream, cursor, epoch);
        Ok((cursor, epoch))
    }

    fn subscribe_events_bind_cursor(
        &self,
        host_id: &str,
        stream: &str,
        cursor: u64,
        epoch: u64,
    ) -> Result<(), PortError> {
        let mut state = self.state.lock().expect("r8b state");
        state.streams.insert(
            format!("{host_id}|{stream}"),
            StreamCursor { cursor, epoch },
        );
        drop(state);
        self.persist_state()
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
        self.ensure_online(host_id)?;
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
            .channel_call(
                host_id,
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
                format!("{host_id}|{stream}"),
                StreamCursor {
                    cursor: next_cursor,
                    epoch: journal_epoch,
                },
            );
            drop(state);
            self.persist_state()?;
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
        let (host, binding) = {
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
            (host, binding)
        };
        Ok(crate::remote_adapter::RemoteAdapterTransport::new(
            Arc::clone(self),
            host,
            binding,
        ))
    }

    /// Binds or checks dispatch metadata in durable Core state.
    pub(crate) fn record_dispatch(&self, record: DispatchRecord) -> Result<(), PortError> {
        let mut state = self.state.lock().expect("r8b state");
        if let Some(existing) = state.dispatches.get(&record.dispatch_id) {
            if existing.fingerprint != record.fingerprint {
                return Err(PortError::new(
                    ErrorCode::Conflict,
                    "dispatch_id уже использован с другим payload fingerprint",
                ));
            }
            if existing.status == "completed" {
                return Err(PortError::new(
                    ErrorCode::NotVerified,
                    "dispatch уже завершён в durable журнале",
                ));
            }
        }
        state.dispatches.insert(record.dispatch_id.clone(), record);
        if state.dispatches.len() > 4096 {
            if let Some(oldest) = state
                .dispatches
                .values()
                .filter(|record| matches!(record.status.as_str(), "completed" | "failed"))
                .map(|record| record.created_at.clone())
                .min()
            {
                if let Some(key) = state
                    .dispatches
                    .iter()
                    .find(|(_, record)| record.created_at == oldest)
                    .map(|(key, _)| key.clone())
                {
                    state.dispatches.remove(&key);
                }
            }
        }
        drop(state);
        self.persist_state()
    }

    pub(crate) fn update_dispatch(
        &self,
        dispatch_id: &str,
        status: &str,
        result: Option<Value>,
        error: Option<RemoteError>,
    ) {
        {
            let mut state = self.state.lock().expect("r8b state");
            if let Some(record) = state.dispatches.get_mut(dispatch_id) {
                record.status = status.to_string();
                if result.is_some() {
                    record.result = result;
                }
                if error.is_some() {
                    record.error = error;
                }
                record.updated_at = now_rfc3339();
            }
        }
        let _ = self.persist_state();
    }

    pub(crate) fn dispatch_record(&self, dispatch_id: &str) -> Option<DispatchRecord> {
        self.state
            .lock()
            .expect("r8b state")
            .dispatches
            .get(dispatch_id)
            .cloned()
    }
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

fn require_grant(
    state: &CoreState,
    permission: &str,
    env: &EnvironmentId,
) -> Result<(), PortError> {
    let config = state.r8b.config_snapshot();
    let now = SystemTime::now();
    let scope = GrantScope {
        environment_id: env.clone(),
        installation_id: None,
        engine_id: None,
        session_ref: None,
        task_id: None,
    };
    if config.grants.expiry_for(permission, &scope, now).is_some() {
        Ok(())
    } else {
        // Session/task scoped grants do not authorize host-level routes.
        Err(PortError::permission_required(format!(
            "нет действующего R8b grant {permission} для environment"
        )))
    }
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
    if let Err(error) = require_grant(&state, "remote.connect", &host.environment_id) {
        return fail(error);
    }
    match state.r8b.connect(&host_id).await {
        Ok(status) => Json(json!({"host": status})).into_response(),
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
    if let Err(error) = require_grant(&state, "remote.connect", &host.environment_id) {
        return fail(error);
    }
    match state.r8b.disconnect(&host_id).await {
        Ok(status) => Json(json!({"host": status})).into_response(),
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
    if let Err(error) = require_grant(&state, "remote.inventory.read", &host.environment_id) {
        return fail(error);
    }
    match state.r8b.inventory(&host_id).await {
        Ok(inventory) => Json(json!({
            "host_id": host_id,
            "environment_id": host.environment_id,
            "runtimes": inventory.runtimes,
            "containers": inventory.containers.len(),
            "origin": "external",
            "control": "observe",
        }))
        .into_response(),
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
    if let Err(error) = require_grant(&state, "remote.inventory.read", &host.environment_id) {
        return fail(error);
    }
    match state.r8b.refresh_inventory(&host_id).await {
        Ok(inventory) => Json(json!({
            "host_id": host_id,
            "environment_id": host.environment_id,
            "runtimes": inventory.runtimes,
            "containers": inventory.containers,
            "origin": "external",
            "control": "observe",
        }))
        .into_response(),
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
    if let Err(error) = require_grant(&state, "remote.inventory.read", &host.environment_id) {
        return fail(error);
    }
    let kind = match parse_kind(&kind) {
        Ok(kind) => kind,
        Err(error) => return fail(error),
    };
    match state.r8b.inventory(&host_id).await {
        Ok(inventory) => {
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
    // Grant is checked before any remote RPC.
    let grant = match state.r8b.find_container_grant(
        "container.inspect",
        &host_id,
        &host.environment_id,
        kind,
        None,
        &container_id,
        query.task_id.as_deref(),
    ) {
        Ok(grant) => grant,
        Err(error) => return fail(error),
    };
    let generation = state.r8b.config_generation();
    match state
        .r8b
        .inspect_container(&host_id, kind, &container_id)
        .await
    {
        Ok((candidate, daemon_id)) => {
            // Full identity is rechecked after await.
            if state.r8b.config_generation() != generation
                || state
                    .r8b
                    .find_container_grant(
                        "container.inspect",
                        &host_id,
                        &host.environment_id,
                        kind,
                        Some(&daemon_id),
                        &candidate.id,
                        query.task_id.as_deref(),
                    )
                    .is_err()
            {
                return fail(PortError::permission_required(
                    "container grant/config изменился во время inspect",
                ));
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
        Ok(record) => Json(json!({
            "attached": true,
            "observation": record,
            "lifecycle_untouched": true,
            "origin": "external",
            "control": "observe",
        }))
        .into_response(),
        Err(error) => fail(error),
    }
}

async fn detach_container(
    State(state): State<CoreState>,
    headers: HeaderMap,
    Path((host_id, kind, container_id)): Path<(String, String, String)>,
) -> Response {
    if let Err(response) = auth(&state, &headers) {
        return response;
    }
    let host = match state.r8b.host_config(&host_id) {
        Some(host) => host,
        None => return fail(PortError::new(ErrorCode::NotFound, "remote host не найден")),
    };
    if let Err(error) = require_grant(&state, "container.attach", &host.environment_id) {
        return fail(error);
    }
    let kind = match parse_kind(&kind) {
        Ok(kind) => kind,
        Err(error) => return fail(error),
    };
    match state
        .r8b
        .detach_container(&host_id, &host.environment_id, kind, &container_id)
    {
        Ok(record) => Json(json!({
            "detached": true,
            "observation": record,
            "lifecycle_untouched": true,
            "remote_mutation": false,
        }))
        .into_response(),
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
    if let Err(error) = require_grant(&state, "session.read", &host.environment_id) {
        return fail(error);
    }
    if let Err(error) = state.r8b.ensure_online(&host_id) {
        return fail(error);
    }
    let value = match state.r7_engines_for_environment(&host.environment_id) {
        Ok(value) => value,
        Err(error) => return fail(error),
    };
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
    if let Err(error) = require_grant(&state, "remote.host.read", &host.environment_id) {
        return fail(error);
    }
    if let Err(error) = require_grant(&state, "remote.events.read", &host.environment_id) {
        return fail(error);
    }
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
    pub fn set_r8b_config(&self, config: R8bConfig) {
        self.r8b.set_config(config.clone());
        let mut r7 = self.r7_config.lock().expect("r7 config");
        r7.remote_bindings = config
            .bindings
            .iter()
            .map(|binding| binding.watch_binding.clone())
            .collect();
        r7.remote_grants = config.grants.clone();
        r7.generation = r7.generation.wrapping_add(1);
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
            return crate::plugin_process::ProcessAdapter::from_transport(
                manifest,
                Box::new(transport),
                self.idempotency_ledger(),
                Some(Arc::clone(&self.registry)),
            )
            .await;
        }
        self.start_adapter_from_manifest_path(&binding.manifest)
            .await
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
}
