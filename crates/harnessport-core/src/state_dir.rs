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
        // Уже существующий каталог нормализуем до owner-only: посторонние не
        // должны читать метаданные сессий и не могут подменить файлы.
        if stat.st_mode & 0o077 != 0 {
            if unsafe { libc::fchmod(fd, 0o700) } != 0 {
                let error = std::io::Error::last_os_error();
                unsafe { libc::close(fd) };
                return Err(PortError::new(
                    ErrorCode::EngineError,
                    format!("fchmod 0700: {error}"),
                ));
            }
            let mut updated: libc::stat = unsafe { std::mem::zeroed() };
            if unsafe { libc::fstat(fd, &mut updated) } != 0 || updated.st_mode & 0o077 != 0 {
                unsafe { libc::close(fd) };
                return Err(PortError::new(
                    ErrorCode::EngineError,
                    "каталог состояния не удалось сделать owner-only (0700)",
                ));
            }
        }
        Ok(Self { fd })
    }

    /// Путь к файлу через закреплённый дескриптор каталога (Linux).
    ///
    /// Открытие через `/proc/self/fd/<fd>/...` резолвится от уже проверенного
    /// каталога, а не от строкового пути: подмена entry в родителе не работает.
    pub fn anchored_path(&self, name: &str) -> std::path::PathBuf {
        #[cfg(target_os = "linux")]
        {
            std::path::PathBuf::from(format!("/proc/self/fd/{}/{}", self.fd, name))
        }
        #[cfg(not(target_os = "linux"))]
        {
            std::path::PathBuf::from(name)
        }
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
