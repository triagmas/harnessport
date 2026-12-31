//! Strict server-side connector configuration.

use harnessport_protocol::errors::{ErrorCode, PortError};
use harnessport_protocol::identity::HostOs;
use harnessport_protocol::remote::R8B_PROTOCOL_VERSION;
use serde::Deserialize;
use std::io::Read;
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
            // Fail closed on POSIX permission bits: if the filesystem does not
            // enforce them, owner/group/world checks below cannot prove safety
            // and must reject rather than waive enforcement.
            if metadata.permissions().mode() & 0o022 != 0 {
                return Err(PortError::new(
                    ErrorCode::PermissionRequired,
                    "remote config не должен быть group/world-writable",
                ));
            }
        }
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW);
        }
        let mut file = options.open(path).map_err(|error| {
            PortError::new(ErrorCode::EngineError, format!("remote config: {error}"))
        })?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).map_err(|error| {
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
            if !adapter.manifest.is_absolute() || !regular_file_no_symlink(&adapter.manifest) {
                return Err(PortError::invalid_input(
                    "adapter manifest должен быть абсолютным обычным файлом (не symlink)",
                ));
            }
        }
        for runtime in [self.runtimes.docker.as_ref(), self.runtimes.podman.as_ref()]
            .into_iter()
            .flatten()
        {
            if let Some(executable) = &runtime.executable {
                if !executable.is_absolute() || !regular_file_no_symlink(executable) {
                    return Err(PortError::invalid_input(
                        "runtime executable должен быть абсолютным обычным файлом (не symlink)",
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

fn regular_file_no_symlink(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|metadata| metadata.file_type().is_file())
        .unwrap_or(false)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn config_for(root: &Path) -> ConnectorConfig {
        ConnectorConfig {
            version: R8B_PROTOCOL_VERSION.to_string(),
            environment_id: "env-a".to_string(),
            connector_id: "connector-1".to_string(),
            host_os: HostOs::Linux,
            state_dir: root.join("state"),
            adapters: Vec::new(),
            runtimes: RuntimesConfig::default(),
            limits: LimitsConfig::default(),
        }
    }

    #[cfg(unix)]
    #[test]
    fn validate_rejects_symlink_manifest_and_runtime_executable() {
        use std::os::unix::fs::symlink;
        let root = std::env::temp_dir().join(format!(
            "harnessport-config-symlink-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|value| value.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&root).expect("root");
        let real = root.join("real.json");
        std::fs::write(&real, b"{}").expect("real");
        let link = root.join("link.json");
        symlink(&real, &link).expect("symlink");

        let mut config = config_for(&root);
        config.adapters.push(AdapterConfig {
            id: "fake".to_string(),
            engine_id: "dsh".to_string(),
            manifest: link.clone(),
        });
        let error = config.validate().expect_err("symlink manifest");
        assert_eq!(error.code, ErrorCode::InvalidInput, "{error:?}");

        let mut config = config_for(&root);
        config.adapters.push(AdapterConfig {
            id: "fake".to_string(),
            engine_id: "dsh".to_string(),
            manifest: real.clone(),
        });
        config.runtimes.docker = Some(RuntimeConfig {
            executable: Some(link.clone()),
            docker_endpoint: None,
            podman_socket: None,
        });
        let error = config.validate().expect_err("symlink executable");
        assert_eq!(error.code, ErrorCode::InvalidInput, "{error:?}");

        let mut config = config_for(&root);
        config.adapters.push(AdapterConfig {
            id: "fake".to_string(),
            engine_id: "dsh".to_string(),
            manifest: real.clone(),
        });
        config.runtimes.docker = Some(RuntimeConfig {
            executable: Some(real.clone()),
            docker_endpoint: None,
            podman_socket: None,
        });
        config.validate().expect("regular files accepted");

        // Config-файл-симлинк отвергается до чтения и до проверки mode.
        let target_config = root.join("target-config.json");
        std::fs::write(&target_config, b"{}").expect("target config");
        let config_link = root.join("config-link.json");
        symlink(&target_config, &config_link).expect("config symlink");
        let error = ConnectorConfig::load(&config_link).expect_err("symlink config");
        assert_eq!(error.code, ErrorCode::InvalidInput, "{error:?}");

        let _ = std::fs::remove_dir_all(&root);
    }
}
