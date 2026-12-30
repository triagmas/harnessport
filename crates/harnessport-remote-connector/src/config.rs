//! Strict server-side connector configuration.

use harnessport_protocol::errors::{ErrorCode, PortError};
use harnessport_protocol::identity::HostOs;
use harnessport_protocol::remote::R8B_PROTOCOL_VERSION;
use serde::Deserialize;
use std::path::{Path, PathBuf};

pub const DEFAULT_CALL_TIMEOUT_MS: u64 = 10_000;
pub const DEFAULT_EVENT_CAPACITY: usize = 64;
pub const DEFAULT_MAX_DISPATCH_ENTRIES: usize = 4096;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorConfig {
    pub version: String,
    pub environment_id: String,
    pub connector_id: String,
    pub host_os: HostOs,
    pub state_dir: PathBuf,
    #[serde(default)]
    pub adapters: Vec<AdapterConfig>,
    #[serde(default)]
    pub runtimes: RuntimesConfig,
    #[serde(default)]
    pub limits: LimitsConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdapterConfig {
    pub id: String,
    pub engine_id: String,
    pub manifest: PathBuf,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimesConfig {
    pub docker: Option<RuntimeConfig>,
    pub podman: Option<RuntimeConfig>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeConfig {
    /// Optional explicit absolute executable; default is `docker`/`podman` on PATH.
    pub executable: Option<PathBuf>,
    #[serde(default)]
    pub docker_endpoint: Option<String>,
    #[serde(default)]
    pub podman_socket: Option<PathBuf>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LimitsConfig {
    #[serde(default = "default_timeout")]
    pub call_timeout_ms: u64,
    #[serde(default = "default_event_capacity")]
    pub event_journal_capacity: usize,
    #[serde(default = "default_max_dispatch")]
    pub max_dispatch_entries: usize,
}

impl Default for LimitsConfig {
    fn default() -> Self {
        Self {
            call_timeout_ms: DEFAULT_CALL_TIMEOUT_MS,
            event_journal_capacity: DEFAULT_EVENT_CAPACITY,
            max_dispatch_entries: DEFAULT_MAX_DISPATCH_ENTRIES,
        }
    }
}

fn default_timeout() -> u64 {
    DEFAULT_CALL_TIMEOUT_MS
}
fn default_event_capacity() -> usize {
    DEFAULT_EVENT_CAPACITY
}
fn default_max_dispatch() -> usize {
    DEFAULT_MAX_DISPATCH_ENTRIES
}

impl ConnectorConfig {
    pub fn load(path: &Path) -> Result<Self, PortError> {
        if !path.is_absolute() {
            return Err(PortError::invalid_input(
                "remote config path должен быть абсолютным",
            ));
        }
        let metadata = std::fs::symlink_metadata(path).map_err(|error| {
            PortError::new(ErrorCode::EngineError, format!("remote config: {error}"))
        })?;
        if !metadata.file_type().is_file() {
            return Err(PortError::invalid_input(
                "remote config должен быть обычным файлом",
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if unix_mode_enforced(path) && metadata.permissions().mode() & 0o022 != 0 {
                return Err(PortError::new(
                    ErrorCode::PermissionRequired,
                    "remote config не должен быть group/world-writable",
                ));
            }
        }
        let bytes = std::fs::read(path).map_err(|error| {
            PortError::new(ErrorCode::EngineError, format!("remote config: {error}"))
        })?;
        let config: Self = serde_json::from_slice(&bytes)
            .map_err(|error| PortError::invalid_input(format!("remote config JSON: {error}")))?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), PortError> {
        if self.version != R8B_PROTOCOL_VERSION {
            return Err(PortError::new(
                ErrorCode::IncompatibleVersion,
                "remote config version несовместим",
            ));
        }
        validate_token("environment_id", &self.environment_id)?;
        validate_token("connector_id", &self.connector_id)?;
        if !self.state_dir.is_absolute() {
            return Err(PortError::invalid_input("state_dir должен быть абсолютным"));
        }
        if self.state_dir.components().any(|part| {
            matches!(
                part,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        }) {
            return Err(PortError::invalid_input(
                "state_dir не должен содержать . или ..",
            ));
        }
        if self.limits.call_timeout_ms == 0 || self.limits.call_timeout_ms > 120_000 {
            return Err(PortError::invalid_input("call_timeout_ms вне границ"));
        }
        if self.limits.event_journal_capacity == 0 || self.limits.event_journal_capacity > 4096 {
            return Err(PortError::invalid_input(
                "event_journal_capacity вне границ",
            ));
        }
        if self.limits.max_dispatch_entries == 0 || self.limits.max_dispatch_entries > 1_000_000 {
            return Err(PortError::invalid_input("max_dispatch_entries вне границ"));
        }
        let mut ids = std::collections::BTreeSet::new();
        for adapter in &self.adapters {
            validate_token("adapter id", &adapter.id)?;
            validate_token("adapter engine_id", &adapter.engine_id)?;
            if !ids.insert(adapter.id.clone()) {
                return Err(PortError::invalid_input("duplicate adapter id"));
            }
            if !adapter.manifest.is_absolute() || !adapter.manifest.is_file() {
                return Err(PortError::invalid_input(
                    "adapter manifest должен быть абсолютным существующим файлом",
                ));
            }
        }
        for runtime in [self.runtimes.docker.as_ref(), self.runtimes.podman.as_ref()]
            .into_iter()
            .flatten()
        {
            if let Some(executable) = &runtime.executable {
                if !executable.is_absolute() || !executable.is_file() {
                    return Err(PortError::invalid_input(
                        "runtime executable должен быть абсолютным существующим файлом",
                    ));
                }
            }
        }
        Ok(())
    }

    pub fn adapter(&self, id: &str) -> Option<&AdapterConfig> {
        self.adapters.iter().find(|adapter| adapter.id == id)
    }
}

/// Probes whether POSIX mode bits are enforced (drvfs reports 0777); on such
/// filesystems ACL enforcement is NOT VERIFIED here.
#[cfg(unix)]
fn unix_mode_enforced(path: &Path) -> bool {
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

pub fn validate_token(name: &str, value: &str) -> Result<(), PortError> {
    if value.is_empty()
        || value.len() > 128
        || !value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
    {
        return Err(PortError::invalid_input(format!(
            "{name}: недопустимый идентификатор"
        )));
    }
    Ok(())
}
