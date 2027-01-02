//! Локальный host discovery: только чтение метаданных, без запуска движков.

use crate::{DiscoveryScope, current_host, stable_environment_id};
use async_trait::async_trait;
use harnessport_protocol::errors::{ErrorCode, PortError};
use harnessport_protocol::identity::{
    EnvironmentDescriptor, EnvironmentId, EnvironmentKind, EnvironmentState, HostOs,
};
use std::path::{Path, PathBuf};

/// Известные имена установок движков. Это кандидаты, не live attach.
pub const KNOWN_ENGINES: [&str; 4] = ["dsh", "pi", "opencode", "codex"];

/// Проверка существования исполняемого файла. Fakeable, без запуска процесса.
#[async_trait]
pub trait ExecutableProbe: Send + Sync {
    /// Существует ли исполняемый файл.
    async fn is_executable(&self, path: &Path) -> bool;
}

/// Файловая проверка.
#[derive(Debug, Clone, Copy, Default)]
pub struct FsProbe;

#[async_trait]
impl ExecutableProbe for FsProbe {
    async fn is_executable(&self, path: &Path) -> bool {
        // Проверяем лист: обычный файл или leaf-симлинк (так ставят движки
        // Homebrew/npm). Цель обязана существовать и быть обычным исполняемым
        // файлом; битый симлинк, каталог и неисполняемая цель отклоняются.
        // Симлинки корней/предков отклоняет discover_candidates до обхода.
        let Ok(leaf) = std::fs::symlink_metadata(path) else {
            return false;
        };
        let metadata = if leaf.file_type().is_symlink() {
            let Ok(target) = std::fs::metadata(path) else {
                return false;
            };
            target
        } else {
            leaf
        };
        if !metadata.is_file() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            metadata.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        {
            true
        }
    }
}

/// Кандидат установки движка.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EngineCandidate {
    /// Среда.
    pub environment_id: EnvironmentId,
    /// Идентификатор движка.
    pub engine_id: String,
    /// Путь к исполняемому файлу.
    pub path: PathBuf,
    /// Кандидат проверен как файл, но не запускался.
    pub executable: bool,
}

/// Провайдер локального хоста.
pub struct LocalProvider<P: ExecutableProbe> {
    probe: P,
    host_os: HostOs,
}

impl<P: ExecutableProbe> LocalProvider<P> {
    /// Создаёт провайдер для указанной ОС.
    pub fn new(probe: P, host_os: HostOs) -> Self {
        Self { probe, host_os }
    }

    /// Провайдер текущего хоста.
    pub fn for_current_host(probe: P) -> Self {
        Self::new(probe, current_host())
    }

    /// Перечисляет кандидатов в разрешённых корнях.
    pub async fn discover_candidates(
        &self,
        scope: &DiscoveryScope,
    ) -> Result<Vec<EngineCandidate>, PortError> {
        scope.validate()?;
        if !scope.allows_host(self.host_os) {
            return Ok(Vec::new());
        }
        let id = host_environment_id(self.host_os)?;
        let mut candidates = Vec::new();
        for root in &scope.permitted_roots {
            // symlink/junction-корень: кандидаты вне доверенного каталога.
            let Ok(canonical_root) = std::fs::canonicalize(root) else {
                continue;
            };
            let absolute_root = if root.is_absolute() {
                root.clone()
            } else {
                std::env::current_dir()
                    .map(|directory| directory.join(root))
                    .unwrap_or_else(|_| root.clone())
            };
            if !same_path(&canonical_root, &absolute_root) {
                continue;
            }
            for engine in KNOWN_ENGINES {
                let mut found = None;
                for file in engine_candidates(engine) {
                    let path = root.join(&file);
                    if self.probe.is_executable(&path).await {
                        found = Some(path);
                        break;
                    }
                }
                if let Some(path) = found {
                    candidates.push(EngineCandidate {
                        environment_id: id.clone(),
                        engine_id: engine.to_string(),
                        path,
                        executable: true,
                    });
                }
            }
        }
        Ok(candidates)
    }
}

#[async_trait]
impl<P: ExecutableProbe> crate::EnvironmentProvider for LocalProvider<P> {
    async fn discover(
        &self,
        scope: &DiscoveryScope,
    ) -> Result<Vec<EnvironmentDescriptor>, PortError> {
        scope.validate()?;
        if !scope.allows_host(self.host_os) {
            return Ok(Vec::new());
        }
        let id = host_environment_id(self.host_os)?;
        Ok(vec![EnvironmentDescriptor {
            id,
            host_os: self.host_os,
            kind: EnvironmentKind::Host,
            locator: format!(
                "host://{}",
                match self.host_os {
                    HostOs::Windows => "windows",
                    HostOs::Linux => "linux",
                    HostOs::MacOs => "macos",
                }
            ),
            state: EnvironmentState::Online,
        }])
    }
}

/// Идентификатор host environment.
pub fn host_environment_id(host_os: HostOs) -> Result<EnvironmentId, PortError> {
    stable_environment_id(
        host_os,
        EnvironmentKind::Host,
        &crate::host_locator(host_os),
    )
}

/// Отказ, если кандидат вне разрешённых корней.
/// Windows: CLI-шим может быть .cmd/.exe/.bat; порядок предпочтения явный.
fn engine_candidates(engine: &str) -> Vec<String> {
    #[cfg(windows)]
    {
        vec![
            format!("{engine}.cmd"),
            format!("{engine}.exe"),
            format!("{engine}.bat"),
            engine.to_string(),
        ]
    }
    #[cfg(not(windows))]
    {
        vec![engine.to_string()]
    }
}

fn same_path(left: &Path, right: &Path) -> bool {
    #[cfg(windows)]
    {
        let clean = |path: &Path| {
            path.to_string_lossy()
                .trim_start_matches(r"\\?\")
                .to_ascii_lowercase()
        };
        clean(left) == clean(right)
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

pub fn ensure_under_roots(path: &Path, roots: &[PathBuf]) -> Result<(), PortError> {
    if roots.is_empty() {
        return Err(PortError::new(
            ErrorCode::PermissionRequired,
            "нет разрешённых корней",
        ));
    }
    if roots.iter().any(|root| path.starts_with(root)) {
        Ok(())
    } else {
        Err(PortError::new(
            ErrorCode::PermissionRequired,
            "путь вне разрешённых корней",
        ))
    }
}
