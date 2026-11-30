//! Локальная авторизация Core API (R1.7).
//!
//! Токен создаётся при первом старте в каталоге состояния, хранится отдельным
//! файлом только для владельца (0600 на Unix) и никогда не попадает в argv,
//! журнал или ответы API. Небезопасный существующий файл отклоняется.

use harnessport_protocol::errors::{ErrorCode, PortError};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

/// Длина токена в байтах (32 случайных байта → 64 hex-символа).
pub const TOKEN_BYTES: usize = 32;

/// Авторизация локального API.
#[derive(Debug, Clone)]
pub struct CoreAuth {
    token: String,
    path: PathBuf,
}

impl CoreAuth {
    /// Загружает токен или создаёт новый с правами только для владельца.
    pub fn load_or_create(state_dir: &Path) -> Result<Self, PortError> {
        fs::create_dir_all(state_dir)
            .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?;
        let path = state_dir.join("api-token");
        if path.exists() {
            check_owner_only(&path)?;
            let token = fs::read_to_string(&path)
                .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?
                .trim()
                .to_string();
            if token.len() < 32 {
                return Err(PortError::new(
                    ErrorCode::EngineError,
                    "файл токена слишком короткий: удалите его и перезапустите Core",
                ));
            }
            return Ok(Self { token, path });
        }

        let mut bytes = [0u8; TOKEN_BYTES];
        getrandom::fill(&mut bytes)
            .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?;
        let mut token = String::with_capacity(TOKEN_BYTES * 2);
        for byte in bytes {
            let _ = write!(token, "{byte:02x}");
        }
        fs::write(&path, &token)
            .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?;
        restrict_to_owner(&path)?;
        Ok(Self { token, path })
    }

    /// Проверяет предъявленный токен (сравнение без раннего выхода).
    pub fn accepts(&self, presented: &str) -> bool {
        let expected = self.token.as_bytes();
        let actual = presented.as_bytes();
        if expected.len() != actual.len() {
            return false;
        }
        let mut difference = 0u8;
        for (left, right) in expected.iter().zip(actual) {
            difference |= left ^ right;
        }
        difference == 0
    }

    /// Путь к файлу токена (без значения).
    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(unix)]
fn restrict_to_owner(path: &Path) -> Result<(), PortError> {
    use std::os::unix::fs::PermissionsExt;
    let mut permissions = fs::metadata(path)
        .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?
        .permissions();
    permissions.set_mode(0o600);
    fs::set_permissions(path, permissions)
        .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))
}

#[cfg(not(unix))]
fn restrict_to_owner(_path: &Path) -> Result<(), PortError> {
    Ok(())
}

/// Отклоняет файл токена, доступный группе или всем.
#[cfg(unix)]
fn check_owner_only(path: &Path) -> Result<(), PortError> {
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(path)
        .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?
        .permissions()
        .mode()
        & 0o777;
    if mode & 0o077 != 0 {
        return Err(PortError::new(
            ErrorCode::EngineError,
            format!(
                "файл токена {} имеет права {mode:o}: нужно 600, исправьте или удалите его",
                path.display()
            ),
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_owner_only(_path: &Path) -> Result<(), PortError> {
    Ok(())
}
