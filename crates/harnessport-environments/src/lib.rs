//! R2: контракт Environment Layer и общий discovery.
//!
//! Крейт не запускает движки и не меняет состояние сред. Discovery только
//! читает метаданные и перечисляет кандидатов.

pub mod command;
pub mod linux;
pub mod local;
pub mod macos;
pub mod paths;
pub mod windows;
pub mod wsl;

pub use command::{CommandOutput, CommandRunner, SystemCommandRunner};
pub use local::{EngineCandidate, ExecutableProbe, FsProbe, LocalProvider};
pub use paths::{ScopedPath, normalize_environment_path};
pub use wsl::{
    ConnectorSession, ConnectorSpawner, WslDistro, WslProvider, decode_wsl_output,
    parse_wsl_verbose,
};

use async_trait::async_trait;
use harnessport_protocol::errors::{ErrorCode, PortError};
use harnessport_protocol::identity::{
    EnvironmentDescriptor, EnvironmentId, EnvironmentKind, EnvironmentState, HostOs,
};
use sha2::{Digest, Sha256};
use std::path::PathBuf;

/// Явные границы discovery. Пустой список хостов означает отказ.
#[derive(Debug, Clone, Default)]
pub struct DiscoveryScope {
    /// Хосты, которые разрешено опрашивать.
    pub permitted_hosts: Vec<HostOs>,
    /// Корни, внутри которых разрешено искать кандидатов.
    pub permitted_roots: Vec<PathBuf>,
    /// Включать остановленные среды и контейнеры.
    pub include_stopped: bool,
}

impl DiscoveryScope {
    /// Проверяет границы без обращения к ФС.
    pub fn validate(&self) -> Result<(), PortError> {
        for root in &self.permitted_roots {
            if !root.is_absolute() {
                return Err(PortError::new(
                    ErrorCode::EngineError,
                    "permitted_roots: путь должен быть абсолютным",
                ));
            }
            if root
                .components()
                .any(|part| matches!(part, std::path::Component::ParentDir))
            {
                return Err(PortError::new(
                    ErrorCode::EngineError,
                    "permitted_roots: traversal запрещён",
                ));
            }
        }
        Ok(())
    }

    /// Разрешён ли хост.
    pub fn allows_host(&self, host: HostOs) -> bool {
        self.permitted_hosts.contains(&host)
    }
}

/// Провайдер окружений. Реализации обязаны быть read-only.
#[async_trait]
pub trait EnvironmentProvider: Send + Sync {
    /// Перечисляет окружения в заданных границах.
    async fn discover(
        &self,
        scope: &DiscoveryScope,
    ) -> Result<Vec<EnvironmentDescriptor>, PortError>;
}

fn host_tag(host: HostOs) -> &'static str {
    match host {
        HostOs::Windows => "windows",
        HostOs::Linux => "linux",
        HostOs::MacOs => "macos",
    }
}

/// Локатор host-среды: ОС + стабильный instance hint (имя хоста хэшируется).
pub fn host_locator(host: HostOs) -> String {
    let instance = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "unknown".to_string());
    let mut hasher = Sha256::new();
    hasher.update(b"harnessport-host-instance-v1");
    hasher.update(host_tag(host).as_bytes());
    hasher.update(instance.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(16);
    for byte in &digest[..8] {
        hex.push_str(&format!("{byte:02x}"));
    }
    format!("host://{}-{hex}", host_tag(host))
}

fn kind_tag(kind: EnvironmentKind) -> &'static str {
    match kind {
        EnvironmentKind::Host => "host",
        EnvironmentKind::WslDistro => "wsl",
        EnvironmentKind::Container => "container",
        EnvironmentKind::RemoteHost => "remote_host",
    }
}

/// Детерминированный идентификатор среды: SHA-256 от length-prefixed полей.
pub fn stable_environment_id(
    host: HostOs,
    kind: EnvironmentKind,
    locator: &str,
) -> Result<EnvironmentId, PortError> {
    if locator.trim().is_empty() {
        return Err(PortError::new(ErrorCode::EngineError, "locator пуст"));
    }
    let mut hasher = Sha256::new();
    hasher.update(b"harnessport-environment-v1");
    for value in [host_tag(host), kind_tag(kind), locator] {
        hasher.update((value.len() as u64).to_le_bytes());
        hasher.update(value.as_bytes());
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(32);
    for byte in &digest[..16] {
        hex.push_str(&format!("{byte:02x}"));
    }
    EnvironmentId::new(format!("env-{hex}"))
        .map_err(|error| PortError::new(ErrorCode::EngineError, format!("environment id: {error}")))
}

/// Описание текущего хоста, если он разрешён scope.
pub fn host_descriptor(scope: &DiscoveryScope) -> Result<Option<EnvironmentDescriptor>, PortError> {
    scope.validate()?;
    let host = current_host();
    if !scope.allows_host(host) {
        return Ok(None);
    }
    let locator = host_locator(host);
    let id = stable_environment_id(host, EnvironmentKind::Host, &locator)?;
    Ok(Some(EnvironmentDescriptor {
        id,
        host_os: host,
        kind: EnvironmentKind::Host,
        locator,
        state: EnvironmentState::Online,
    }))
}

/// ОС, на которой собран бинарь.
pub fn current_host() -> HostOs {
    #[cfg(target_os = "windows")]
    {
        HostOs::Windows
    }
    #[cfg(target_os = "linux")]
    {
        HostOs::Linux
    }
    #[cfg(target_os = "macos")]
    {
        HostOs::MacOs
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        HostOs::Linux
    }
}

/// Копирует host descriptor в список.
pub fn discover_host(scope: &DiscoveryScope) -> Result<Vec<EnvironmentDescriptor>, PortError> {
    Ok(host_descriptor(scope)?.into_iter().collect())
}
