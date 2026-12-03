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
///
/// `Debug` намеренно не печатает значение токена: объект попадает в структуры
/// состояния, которые могут быть отформатированы в лог.
pub struct CoreAuth {
    token: String,
    path: PathBuf,
}

impl std::fmt::Debug for CoreAuth {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CoreAuth")
            .field("path", &self.path)
            .field("token", &"<скрыт>")
            .finish()
    }
}

impl Clone for CoreAuth {
    fn clone(&self) -> Self {
        Self {
            token: self.token.clone(),
            path: self.path.clone(),
        }
    }
}

impl CoreAuth {
    /// Каталог состояния по умолчанию.
    ///
    /// Не cwd: относительный `.harnessport` легко попадает в git или чужой
    /// каталог. Unix — `HOME/.local/state/harnessport`, Windows —
    /// `LOCALAPPDATA/harnessport`.
    pub fn default_state_dir() -> Result<PathBuf, PortError> {
        #[cfg(unix)]
        {
            let home = std::env::var_os("HOME").ok_or_else(|| {
                PortError::new(
                    ErrorCode::EngineError,
                    "HOME не задан: укажите --state явно",
                )
            })?;
            Ok(PathBuf::from(home)
                .join(".local")
                .join("state")
                .join("harnessport"))
        }
        #[cfg(windows)]
        {
            let base = std::env::var_os("LOCALAPPDATA").ok_or_else(|| {
                PortError::new(
                    ErrorCode::EngineError,
                    "LOCALAPPDATA не задан: укажите --state явно",
                )
            })?;
            Ok(PathBuf::from(base).join("harnessport"))
        }
    }

    /// Загружает токен или создаёт новый с правами только для владельца.
    ///
    /// На Unix каталог состояния открывается без следования симлинкам, а файл
    /// токена читается и создаётся относительно закреплённого дескриптора.
    pub fn load_or_create(state_dir: &Path) -> Result<Self, PortError> {
        #[cfg(unix)]
        {
            load_or_create_unix(state_dir)
        }
        #[cfg(windows)]
        {
            load_or_create_windows(state_dir)
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = state_dir;
            Err(PortError::new(
                ErrorCode::EngineError,
                "ОС не поддержана для хранения токена (fail-closed)",
            ))
        }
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

/// Загружает или создаёт токен относительно закреплённого дескриптора каталога.
#[cfg(unix)]
fn load_or_create_unix(state_dir: &Path) -> Result<CoreAuth, PortError> {
    use std::os::unix::io::FromRawFd;

    let directory = crate::state_dir::StateDir::open(state_dir)?;
    let path = state_dir.join("api-token");

    match directory.open_file("api-token", libc::O_RDONLY, 0) {
        Ok(fd) => {
            // SAFETY: fd только что открыт и принадлежит нам.
            let file = unsafe { fs::File::from_raw_fd(fd) };
            let metadata = file
                .metadata()
                .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?;
            verify_file_metadata(&metadata)?;
            let mut token = String::new();
            use std::io::Read as _;
            let mut file = file;
            file.read_to_string(&mut token)
                .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?;
            let token = token.trim().to_string();
            if token.len() < 32 {
                return Err(PortError::new(
                    ErrorCode::EngineError,
                    "файл токена слишком короткий: удалите его и перезапустите Core",
                ));
            }
            Ok(CoreAuth { token, path })
        }
        Err(error) if error.raw_os_error() == Some(libc::ENOENT) => {
            let mut bytes = [0u8; TOKEN_BYTES];
            getrandom::fill(&mut bytes)
                .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?;
            let mut token = String::with_capacity(TOKEN_BYTES * 2);
            for byte in bytes {
                let _ = write!(token, "{byte:02x}");
            }
            create_token_file_checked(&directory, "api-token", verify_file_metadata, |file| {
                use std::io::Write as _;
                file.write_all(token.as_bytes())
                    .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))
            })
            .map_err(|error| {
                PortError::new(
                    ErrorCode::EngineError,
                    format!(
                        "каталог состояния не поддерживает права 0600 ({}). \
                         Укажите --state на POSIX-ФС, например ~/.local/state/harnessport",
                        error.message
                    ),
                )
            })?;
            Ok(CoreAuth { token, path })
        }
        Err(error) => Err(PortError::new(
            ErrorCode::EngineError,
            format!(
                "файл токена {} не открывается безопасно: {error}",
                path.display()
            ),
        )),
    }
}

/// Проверяет, что это обычный файл 0600, принадлежащий текущему процессу.
#[cfg(unix)]
fn verify_file_metadata(metadata: &fs::Metadata) -> Result<(), PortError> {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt};
    if !metadata.file_type().is_file() {
        return Err(PortError::new(
            ErrorCode::EngineError,
            "файл токена не обычный файл (symlink/устройство запрещены)",
        ));
    }
    let mode = metadata.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        return Err(PortError::new(
            ErrorCode::EngineError,
            format!("файл токена открыт с правами {mode:o}: нужно 600"),
        ));
    }
    if metadata.uid() != libc_uid() {
        return Err(PortError::new(
            ErrorCode::EngineError,
            "файл токена принадлежит другому пользователю",
        ));
    }
    Ok(())
}

/// Создаёт файл токена в закреплённом каталоге и вызывает писателя только
/// после успешной проверки прав.
///
/// Проверка подставляется замыканием, чтобы тест мог доказать порядок
/// «проверка → запись» детерминированно, без реальной DrvFs.
#[cfg(unix)]
pub(crate) fn create_token_file_checked<F, V>(
    directory: &crate::state_dir::StateDir,
    name: &str,
    verify: V,
    write: F,
) -> Result<(), PortError>
where
    F: FnOnce(&mut fs::File) -> Result<(), PortError>,
    V: FnOnce(&fs::Metadata) -> Result<(), PortError>,
{
    use std::os::unix::io::FromRawFd;

    let fd = directory
        .open_file(name, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL, 0o600)
        .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?;
    // SAFETY: fd только что открыт и принадлежит нам.
    let mut file = unsafe { fs::File::from_raw_fd(fd) };
    let metadata = file
        .metadata()
        .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?;
    if let Err(error) = verify(&metadata) {
        drop(file);
        let _ = directory.unlink(name);
        return Err(error);
    }
    write(&mut file)?;
    file.sync_all()
        .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))
}

/// UID текущего процесса без внешних зависимостей.
#[cfg(unix)]
fn libc_uid() -> u32 {
    // getuid всегда успешен и не требует errno-обработки.
    unsafe { getuid() }
}

#[cfg(unix)]
unsafe extern "C" {
    fn getuid() -> u32;
}

#[cfg(not(unix))]
fn write_new_owner_only(path: &Path, token: &str) -> Result<(), PortError> {
    fs::write(path, token)
        .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    /// Каталог на DrvFs, если он есть в этой среде.
    fn drvfs_dir() -> Option<PathBuf> {
        let base = Path::new("/mnt/f/_tmp");
        if !base.is_dir() {
            return None;
        }
        let path = base.join(format!("harnessport-order-{}", std::process::id()));
        std::fs::create_dir_all(&path).ok()?;
        Some(path)
    }

    /// Действует ли chmod именно в этом каталоге.
    fn chmod_enforced(directory: &Path) -> bool {
        use std::os::unix::fs::PermissionsExt;
        let probe = directory.join(".probe");
        if std::fs::write(&probe, b"x").is_err() {
            return true;
        }
        let ok = std::fs::set_permissions(&probe, std::fs::Permissions::from_mode(0o600)).is_ok()
            && std::fs::metadata(&probe)
                .map(|meta| meta.permissions().mode() & 0o777 == 0o600)
                .unwrap_or(true);
        let _ = std::fs::remove_file(&probe);
        ok
    }

    #[test]
    fn writer_is_never_called_when_verification_rejects() {
        // Детерминированный тест порядка для обычного CI: проверка подставлена
        // и всегда отказывает, писатель обязан остаться невызванным.
        let directory = std::env::temp_dir().join(format!(
            "harnessport-order-deterministic-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&directory).expect("tmp");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))
                .expect("0700");
        }
        let state = crate::state_dir::StateDir::open(&directory).expect("state dir");

        let mut writer_called = false;
        let error = create_token_file_checked(
            &state,
            "api-token",
            |_metadata| {
                Err(PortError::new(
                    ErrorCode::EngineError,
                    "подставной отказ проверки прав",
                ))
            },
            |_file| {
                writer_called = true;
                Ok(())
            },
        )
        .expect_err("проверка отказала");

        assert!(!writer_called, "писатель не должен вызываться");
        assert!(
            error.message.contains("подставной отказ"),
            "{}",
            error.message
        );
        assert!(
            !directory.join("api-token").exists(),
            "файл удалён после отказа"
        );

        // Контроль: при успешной проверке писатель вызывается ровно один раз.
        let mut ok_writer_called = false;
        create_token_file_checked(
            &state,
            "api-token",
            |_metadata| Ok(()),
            |_file| {
                ok_writer_called = true;
                Ok(())
            },
        )
        .expect("проверка прошла");
        assert!(
            ok_writer_called,
            "при успешной проверке писатель вызывается"
        );
        let _ = std::fs::remove_file(directory.join("api-token"));
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn writer_is_never_called_when_0600_cannot_be_enforced() {
        let Some(directory) = drvfs_dir() else {
            eprintln!("SKIP: /mnt/f/_tmp недоступен");
            return;
        };
        if chmod_enforced(&directory) {
            eprintln!("SKIP: каталог обеспечивает 0600");
            let _ = std::fs::remove_dir_all(&directory);
            return;
        }

        // DrvFs игнорирует chmod: каталог выглядит мир-записываемым, и новая
        // проверка прав его отвергает — этот сценарий здесь не воспроизводим.
        let Ok(state) = crate::state_dir::StateDir::open(&directory) else {
            eprintln!("SKIP: каталог не проходит проверку владельца/прав");
            let _ = std::fs::remove_dir_all(&directory);
            return;
        };
        let mut writer_called = false;
        let error = create_token_file_checked(&state, "api-token", verify_file_metadata, |_file| {
            writer_called = true;
            Ok(())
        })
        .expect_err("старт должен упасть до записи");

        assert!(
            !writer_called,
            "писатель не должен вызываться до проверки прав"
        );
        assert!(error.message.contains("нужно 600"), "{}", error.message);
        assert!(!directory.join("api-token").exists(), "пустой файл удалён");
        eprintln!("ВЫПОЛНЕНО: писатель не вызван, файл удалён");
        let _ = std::fs::remove_dir_all(&directory);
    }
}

#[cfg(windows)]
fn load_or_create_windows(state_dir: &Path) -> Result<CoreAuth, PortError> {
    use harnessport_protocol::errors::ErrorCode;

    crate::win_acl::ensure_secure_dir(state_dir).map_err(|error| {
        PortError::new(ErrorCode::EngineError, format!("state dir ACL: {error}"))
    })?;
    let path = state_dir.join("api-token");
    if path.exists() {
        crate::win_acl::reject_reparse(&path).map_err(|error| {
            PortError::new(ErrorCode::EngineError, format!("token reparse: {error}"))
        })?;
        crate::win_acl::verify_secure(&path).map_err(|error| {
            PortError::new(ErrorCode::EngineError, format!("token ACL: {error}"))
        })?;
        let token = fs::read_to_string(&path)
            .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?;
        let token = token.trim().to_string();
        if token.len() != TOKEN_BYTES * 2 || !token.chars().all(|symbol| symbol.is_ascii_hexdigit())
        {
            return Err(PortError::new(ErrorCode::EngineError, "невалидный токен"));
        }
        return Ok(CoreAuth { token, path });
    }
    let mut bytes = [0u8; TOKEN_BYTES];
    getrandom::fill(&mut bytes)
        .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?;
    let mut token = String::with_capacity(TOKEN_BYTES * 2);
    for byte in bytes {
        let _ = write!(token, "{byte:02x}");
    }
    crate::win_acl::write_secure_new(&path, token.as_bytes()).map_err(|error| {
        PortError::new(ErrorCode::EngineError, format!("token create: {error}"))
    })?;
    Ok(CoreAuth { token, path })
}
