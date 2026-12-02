//! Открытие каталога состояния без следования по симлинкам (A3, Unix).
//!
//! `--state` может указывать на каталог, который атакующий подменил симлинком
//! (включая промежуточные компоненты пути). Поэтому путь открывается покомпонентно
//! через `openat(..., O_NOFOLLOW | O_DIRECTORY)`, отсутствующие компоненты
//! создаются `mkdirat`, а файл токена затем открывается и читается относительно
//! закреплённого дескриптора каталога.

use harnessport_protocol::errors::{ErrorCode, PortError};
use std::ffi::CString;
use std::os::unix::io::RawFd;
use std::path::{Component, Path};

/// Закреплённый дескриптор каталога состояния.
#[derive(Debug)]
pub struct StateDir {
    fd: RawFd,
    path: std::path::PathBuf,
}

impl StateDir {
    /// Открывает (создавая при необходимости) каталог без симлинков по пути.
    pub fn open(path: &Path) -> Result<Self, PortError> {
        if !path.is_absolute() {
            return Err(PortError::new(
                ErrorCode::EngineError,
                "каталог состояния должен быть абсолютным путём",
            ));
        }
        let mut fd = unsafe { libc::open(cstr("/")?.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY) };
        if fd < 0 {
            return Err(os_error("открыть /"));
        }
        for component in path.components() {
            // `..` запрещён: иначе открытый каталог может не совпасть с тем,
            // чей путь потом используется для SQLite.
            if matches!(component, Component::ParentDir) {
                unsafe { libc::close(fd) };
                return Err(PortError::new(
                    ErrorCode::EngineError,
                    "каталог состояния не должен содержать '..'",
                ));
            }
            let Component::Normal(name) = component else {
                continue;
            };
            let name = cstr(&name.to_string_lossy())?;
            let next = unsafe {
                libc::openat(
                    fd,
                    name.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if next < 0 {
                let errno = std::io::Error::last_os_error();
                if errno.raw_os_error() == Some(libc::ENOENT) {
                    // Каталога нет — создаём с правами владельца и повторяем.
                    if unsafe { libc::mkdirat(fd, name.as_ptr(), 0o700) } != 0 {
                        let create_error = std::io::Error::last_os_error();
                        if create_error.raw_os_error() != Some(libc::EEXIST) {
                            unsafe { libc::close(fd) };
                            return Err(PortError::new(
                                ErrorCode::EngineError,
                                format!("mkdirat: {create_error}"),
                            ));
                        }
                    }
                    let reopened = unsafe {
                        libc::openat(
                            fd,
                            name.as_ptr(),
                            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                        )
                    };
                    if reopened < 0 {
                        unsafe { libc::close(fd) };
                        return Err(PortError::new(
                            ErrorCode::EngineError,
                            format!(
                                "каталог состояния отклонён: {}",
                                std::io::Error::last_os_error()
                            ),
                        ));
                    }
                    unsafe { libc::close(fd) };
                    fd = reopened;
                } else {
                    unsafe { libc::close(fd) };
                    return Err(PortError::new(
                        ErrorCode::EngineError,
                        format!(
                            "каталог состояния {} отклонён (symlink или не каталог): {errno}",
                            path.display()
                        ),
                    ));
                }
            } else {
                unsafe { libc::close(fd) };
                fd = next;
            }
        }
        // Существующий каталог тоже проверяем: 0700 создаём только для новых
        // компонентов, а чужой/мир-записываемый каталог ломает threat model.
        let mut stat: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut stat) } != 0 {
            let error = std::io::Error::last_os_error();
            unsafe { libc::close(fd) };
            return Err(PortError::new(
                ErrorCode::EngineError,
                format!("fstat: {error}"),
            ));
        }
        if stat.st_uid != unsafe { libc::geteuid() } {
            unsafe { libc::close(fd) };
            return Err(PortError::new(
                ErrorCode::EngineError,
                "каталог состояния принадлежит другому пользователю",
            ));
        }
        // Существующий каталог не «лечим» молча: auto-chmod менял бы права
        // пользовательского каталога (вплоть до $HOME или /). Небезопасный
        // путь — отказ; 0700 выставляется только при создании компонентов.
        if stat.st_mode & 0o077 != 0 {
            unsafe { libc::close(fd) };
            return Err(PortError::new(
                ErrorCode::EngineError,
                "небезопасные права каталога состояния: нужен доступ только владельцу (0700)",
            ));
        }
        Ok(Self {
            fd,
            path: path.to_path_buf(),
        })
    }

    /// Путь к файлу через закреплённый дескриптор каталога (Linux).
    ///
    /// Открытие через `/proc/self/fd/<fd>/...` резолвится от уже проверенного
    /// каталога, а не от строкового пути: подмена entry в родителе не работает.
    pub fn anchored_path(&self, name: &str) -> std::path::PathBuf {
        // На Linux путь каталога не нужен (есть /proc/self/fd), но поле
        // хранится для macOS/BSD-ветки.
        let _ = &self.path;
        #[cfg(target_os = "linux")]
        {
            std::path::PathBuf::from(format!("/proc/self/fd/{}/{}", self.fd, name))
        }
        // macOS/BSD: /dev/fd/<dirfd>/<name> не открывает файл (ENOENT), поэтому
        // используем путь каталога. TOCTOU здесь закрыт проверкой прав/владельца
        // и lstat-проверкой листа; полностью — только на Linux (/proc/self/fd).
        #[cfg(not(target_os = "linux"))]
        {
            let _ = self.fd;
            self.path.join(name)
        }
    }

    /// Открывает (или создаёт) файл внутри проверенного каталога без symlink.
    ///
    /// Возвращает дескриптор для последующей сверки inode. Пригодится там, где
    /// нет `/proc/self/fd`: SQLite откроет путь сам, и мы проверим, что это тот
    /// же файл, который создали мы.
    pub fn open_file_anchored(&self, name: &str) -> Result<std::fs::File, PortError> {
        let c_name = std::ffi::CString::new(name)
            .map_err(|_| PortError::new(ErrorCode::EngineError, "имя файла состояния с NUL"))?;
        let fd = unsafe {
            libc::openat(
                self.fd,
                c_name.as_ptr(),
                libc::O_RDWR | libc::O_CREAT | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600,
            )
        };
        if fd < 0 {
            return Err(PortError::new(
                ErrorCode::EngineError,
                format!("openat {}: {}", name, std::io::Error::last_os_error()),
            ));
        }
        use std::os::unix::io::FromRawFd;
        Ok(unsafe { std::fs::File::from_raw_fd(fd) })
    }

    /// Сверяет inode файла, который SQLite открыл по пути, с нашим fd.
    pub fn verify_file_same_inode(
        &self,
        file: &std::fs::File,
        name: &str,
    ) -> Result<(), PortError> {
        use std::os::unix::fs::MetadataExt;
        let ours = file.metadata().map_err(|error| {
            PortError::new(ErrorCode::EngineError, format!("fstat {name}: {error}"))
        })?;
        let at_path = std::fs::metadata(self.path.join(name)).map_err(|error| {
            PortError::new(
                ErrorCode::EngineError,
                format!("{name} недоступен по пути: {error}"),
            )
        })?;
        if ours.dev() != at_path.dev() || ours.ino() != at_path.ino() {
            return Err(PortError::new(
                ErrorCode::EngineError,
                format!("{name} подменён после открытия"),
            ));
        }
        Ok(())
    }

    /// Проверяет, что путь всё ещё указывает на открытый каталог.
    ///
    /// Нужно там, где нет `/proc/self/fd` (macOS/BSD): путь резолвится заново,
    /// и подмена предка после `open` иначе осталась бы незамеченной. Сверяем
    /// dev+ino открытого fd и текущего пути.
    pub fn verify_same_inode(&self) -> Result<(), PortError> {
        let mut by_fd: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(self.fd, &mut by_fd) } != 0 {
            return Err(PortError::new(
                ErrorCode::EngineError,
                "fstat каталога состояния",
            ));
        }
        let metadata = std::fs::metadata(&self.path).map_err(|error| {
            PortError::new(
                ErrorCode::EngineError,
                format!("каталог состояния недоступен по пути: {error}"),
            )
        })?;
        use std::os::unix::fs::MetadataExt;
        // dev_t/ino_t имеют разную ширину на Linux и Apple: приводим к u64.
        // На Linux приведение тождественно, поэтому clippy его не любит.
        #[allow(clippy::unnecessary_cast)]
        let fd_dev = by_fd.st_dev as u64;
        #[allow(clippy::unnecessary_cast)]
        let fd_ino = by_fd.st_ino as u64;
        if metadata.dev() != fd_dev || metadata.ino() != fd_ino {
            return Err(PortError::new(
                ErrorCode::EngineError,
                "каталог состояния подменён после открытия",
            ));
        }
        Ok(())
    }

    /// Дескриптор каталога.
    pub fn as_raw_fd(&self) -> RawFd {
        self.fd
    }

    /// Открывает файл внутри каталога без следования симлинкам.
    pub fn open_file(&self, name: &str, flags: i32, mode: u32) -> std::io::Result<RawFd> {
        let name = cstr(name)
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "нулевой байт"))?;
        let fd = unsafe {
            libc::openat(
                self.fd,
                name.as_ptr(),
                flags | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                mode,
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(fd)
    }

    /// Удаляет файл внутри каталога по имени.
    pub fn unlink(&self, name: &str) -> std::io::Result<()> {
        let name = cstr(name)
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "нулевой байт"))?;
        if unsafe { libc::unlinkat(self.fd, name.as_ptr(), 0) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for StateDir {
    fn drop(&mut self) {
        unsafe { libc::close(self.fd) };
    }
}

fn cstr(value: &str) -> Result<CString, PortError> {
    CString::new(value)
        .map_err(|_| PortError::new(ErrorCode::EngineError, "путь содержит нулевой байт"))
}

fn os_error(context: &str) -> PortError {
    PortError::new(
        ErrorCode::EngineError,
        format!("{context}: {}", std::io::Error::last_os_error()),
    )
}
