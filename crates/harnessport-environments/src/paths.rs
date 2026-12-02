//! Scoped paths: нормализация без доступа к ФС и без смешения платформ.

use harnessport_protocol::errors::{ErrorCode, PortError};
use harnessport_protocol::identity::{EnvironmentId, EnvironmentKind};
use std::path::{Component, Path, PathBuf};

/// Путь, привязанный к среде. Одинаковый текст в разных средах — разные пути.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedPath {
    /// Среда, в которой действует путь.
    pub environment_id: EnvironmentId,
    /// Тип среды.
    pub kind: EnvironmentKind,
    /// Лексически нормализованный абсолютный путь.
    pub path: PathBuf,
}

/// Нормализует путь. Не читает ФС и не выдаёт доступ: это только проверка.
pub fn normalize_environment_path(
    environment_id: &EnvironmentId,
    kind: EnvironmentKind,
    native_path: &str,
) -> Result<ScopedPath, PortError> {
    let raw = native_path.trim();
    if raw.is_empty() {
        return Err(PortError::new(ErrorCode::EngineError, "путь пуст"));
    }
    if raw.contains('\0') {
        return Err(PortError::new(ErrorCode::EngineError, "NUL в пути"));
    }
    let path = Path::new(raw);
    if !path.is_absolute() {
        return Err(PortError::new(
            ErrorCode::EngineError,
            "путь должен быть абсолютным",
        ));
    }
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                return Err(PortError::new(
                    ErrorCode::EngineError,
                    "traversal в пути запрещён",
                ));
            }
            Component::CurDir => {}
            other => normalized.push(other.as_os_str()),
        }
    }
    if normalized.as_os_str().is_empty() {
        return Err(PortError::new(ErrorCode::EngineError, "путь пуст"));
    }
    Ok(ScopedPath {
        environment_id: environment_id.clone(),
        kind,
        path: normalized,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use harnessport_protocol::identity::HostOs;

    fn env() -> EnvironmentId {
        EnvironmentId::new("env-test").expect("id")
    }

    #[test]
    fn rejects_relative_and_traversal() {
        assert!(
            normalize_environment_path(&env(), EnvironmentKind::Host, "relative/path").is_err()
        );
        assert!(normalize_environment_path(&env(), EnvironmentKind::Host, "/tmp/../etc").is_err());
        assert!(normalize_environment_path(&env(), EnvironmentKind::Host, "").is_err());
        assert!(normalize_environment_path(&env(), EnvironmentKind::Host, "/tmp/\0x").is_err());
    }

    #[test]
    fn same_text_different_hosts_has_different_ids() {
        let windows =
            crate::stable_environment_id(HostOs::Windows, EnvironmentKind::Host, "C:\\work")
                .expect("win");
        let wsl = crate::stable_environment_id(HostOs::Linux, EnvironmentKind::WslDistro, "/work")
            .expect("wsl");
        assert_ne!(windows, wsl);
        let other_distro =
            crate::stable_environment_id(HostOs::Linux, EnvironmentKind::WslDistro, "/work")
                .expect("same");
        assert_eq!(wsl, other_distro, "id зависит от locator, а не от ФС");
    }

    #[test]
    fn normalizes_curdir_only() {
        let base = std::env::temp_dir();
        let raw = base.join(".").join("x").to_string_lossy().into_owned();
        let scoped = normalize_environment_path(&env(), EnvironmentKind::Host, &raw).expect("path");
        assert_eq!(scoped.path, base.join("x"));
        assert_eq!(scoped.kind, EnvironmentKind::Host);
    }
}
