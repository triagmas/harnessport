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
    pub fn load_or_create(state_dir: &Path) -> Result<Self, PortError> {
        #[cfg(windows)]
        {
            // ACL owner-only не реализован: на Windows не пишем секрет вовсе,
            // вместо «записали и предупредили».
            let _ = state_dir;
            return Err(PortError::new(
                ErrorCode::EngineError,
                "Windows: ACL для файла токена не реализован, Core не запускается (fail-closed)",
            ));
        }
        #[cfg(not(windows))]
        fs::create_dir_all(state_dir)
            .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?;
        let path = state_dir.join("api-token");
        if path.exists() {
            // Переоткрытие без symlink и TOCTOU: права проверяются на том же
            // дескрипторе, с которого потом читается токен.
            let token = read_existing_owner_only(&path)?;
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
        // Права проверяются на открытом дескрипторе ДО записи байтов токена:
        // иначе на DrvFs секрет успел бы попасть в файл с правами 0777.
        write_new_owner_only(&path, &token).map_err(|error| {
            PortError::new(
                ErrorCode::EngineError,
                format!(
                    "каталог состояния не поддерживает права 0600 ({}). \
                     Укажите --state на POSIX-ФС, например ~/.local/state/harnessport",
                    error.message
                ),
            )
        })?;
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

/// Читает существующий токен без symlink и TOCTOU.
///
/// Файл открывается с `O_NOFOLLOW` (symlink отвергается ядром), права и
/// владелец проверяются на том же дескрипторе (`fstat`), с которого затем
/// читаются байты: подменить файл между проверкой и чтением нельзя.
#[cfg(unix)]
pub(crate) fn read_existing_owner_only(path: &Path) -> Result<String, PortError> {
    use std::io::Read as _;
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt, PermissionsExt};

    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(no_follow_flag())
        .open(path)
        .map_err(|error| {
            PortError::new(
                ErrorCode::EngineError,
                format!(
                    "файл токена {} не открывается безопасно: {error}",
                    path.display()
                ),
            )
        })?;

    let metadata = file
        .metadata()
        .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?;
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
            format!("файл токена имеет права {mode:o}: нужно 600, исправьте или удалите его"),
        ));
    }
    if metadata.uid() != libc_uid() {
        return Err(PortError::new(
            ErrorCode::EngineError,
            "файл токена принадлежит другому пользователю",
        ));
    }

    let mut token = String::new();
    file.read_to_string(&mut token)
        .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?;
    Ok(token.trim().to_string())
}

/// `O_NOFOLLOW` для платформы (0 = «не поддерживаем защиту», см. ниже).
#[cfg(unix)]
fn no_follow_flag() -> i32 {
    #[cfg(target_os = "linux")]
    {
        0o400000
    }
    #[cfg(any(target_os = "macos", target_os = "freebsd", target_os = "openbsd"))]
    {
        0x100
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd"
    )))]
    {
        0
    }
}

#[cfg(not(unix))]
fn read_existing_owner_only(_path: &Path) -> Result<String, PortError> {
    Err(PortError::new(
        ErrorCode::EngineError,
        "чтение токена не поддержано на этой ОС (fail-closed)",
    ))
}

/// Создаёт файл токена и отдаёт его писателю только после проверки прав.
///
/// На DrvFs `mode(0o600)` игнорируется и файл открывается как 0777, поэтому
/// единственный безопасный порядок — открыть, проверить `fstat`/владельца и
/// лишь затем вызвать писателя. Пустой файл при отказе удаляется.
///
/// Писатель передаётся замыканием, чтобы тест мог доказать, что при
/// недостижимых правах он не вызывается ни разу (а не «вызван и откачен»).
#[cfg(unix)]
pub(crate) fn create_owner_only_file<F>(path: &Path, write: F) -> Result<(), PortError>
where
    F: FnOnce(&mut fs::File) -> Result<(), PortError>,
{
    create_owner_only_file_checked(path, verify_owner_only, write)
}

/// Та же запись, но проверка прав подставляется.
///
/// Нужна, чтобы порядок «проверка → запись» проверялся детерминированно на
/// любой Unix-ФС: тест подставляет заведомо отрицательную проверку и требует,
/// чтобы писатель не был вызван. DrvFs-тест остаётся для реальной ФС.
pub(crate) fn create_owner_only_file_checked<F, V>(
    path: &Path,
    verify: V,
    write: F,
) -> Result<(), PortError>
where
    F: FnOnce(&mut fs::File) -> Result<(), PortError>,
    V: FnOnce(&fs::Metadata) -> Result<(), PortError>,
{
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?;

    let metadata = file
        .metadata()
        .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?;
    // Проверка вызывается ДО писателя: при отказе байты токена не пишутся.
    if let Err(error) = verify(&metadata) {
        drop(file);
        let _ = fs::remove_file(path);
        return Err(error);
    }
    write(&mut file)?;
    file.sync_all()
        .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))
}

/// Проверяет права дескриптора и владельца.
#[cfg(unix)]
pub(crate) fn verify_owner_only(metadata: &fs::Metadata) -> Result<(), PortError> {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt};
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

/// Создаёт новый файл токена с правами владельца.
#[cfg(unix)]
fn write_new_owner_only(path: &Path, token: &str) -> Result<(), PortError> {
    use std::io::Write as _;
    create_owner_only_file(path, |file| {
        file.write_all(token.as_bytes())
            .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))
    })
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

#[cfg(test)]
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
        let path = directory.join("api-token");

        let mut writer_called = false;
        let error = create_owner_only_file_checked(
            &path,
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
        assert!(!path.exists(), "файл удалён после отказа");

        // Контроль: при успешной проверке писатель вызывается ровно один раз.
        let mut ok_writer_called = false;
        create_owner_only_file_checked(
            &path,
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
        let _ = std::fs::remove_file(&path);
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

        let mut writer_called = false;
        let error = create_owner_only_file(&directory.join("api-token"), |_file| {
            writer_called = true;
            Ok(())
        })
        .expect_err("старт должен упасть до записи");

        assert!(
            !writer_called,
            "писатель не должен вызываться до проверки прав"
        );
        assert!(error.message.contains("нужно 600"), "{}", error.message);
        assert!(
            !directory.join("api-token").exists(),
            "пустой файл удалён, токен не записан"
        );
        eprintln!("ВЫПОЛНЕНО: писатель не вызван, файл удалён");
        let _ = std::fs::remove_dir_all(&directory);
    }
}
