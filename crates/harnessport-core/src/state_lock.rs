//! Эксклюзивная OS-блокировка каталога состояния (`--state`).
//!
//! Блокировка берётся до создания/чтения token и registry, живёт столько же,
//! сколько процесс Core, и снимается ядром при его завершении (fd закрыт).
//! Это именно OS-lock, а не PID-файл: PID можно переиспользовать, а flock /
//! LockFileEx привязан к открытому объекту ядра. На платформах без реализации
//! блокировка fail-closed: Core не стартует без взаимного исключения.

use harnessport_protocol::errors::{ErrorCode, PortError};

#[derive(Debug)]
pub struct StateLock {
    // Поле не читается: удерживает fd/handle и снимает блокировку в Drop.
    #[cfg(any(unix, windows))]
    #[allow(dead_code)]
    file: std::fs::File,
}

#[cfg(unix)]
pub fn lock_unix(directory: &crate::state_dir::StateDir) -> Result<StateLock, PortError> {
    use std::os::unix::io::FromRawFd;
    let fd = directory
        .open_file("core.lock", libc::O_RDWR | libc::O_CREAT, 0o600)
        .map_err(|error| PortError::new(ErrorCode::EngineError, format!("core.lock: {error}")))?;
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut stat) } != 0 {
        let error = std::io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(PortError::new(
            ErrorCode::EngineError,
            format!("fstat core.lock: {error}"),
        ));
    }
    if stat.st_mode & libc::S_IFMT != libc::S_IFREG || stat.st_uid != unsafe { libc::geteuid() } {
        unsafe { libc::close(fd) };
        return Err(PortError::new(
            ErrorCode::EngineError,
            "core.lock должен быть обычным файлом владельца",
        ));
    }
    if unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let error = std::io::Error::last_os_error();
        unsafe { libc::close(fd) };
        if error.raw_os_error() == Some(libc::EWOULDBLOCK)
            || error.raw_os_error() == Some(libc::EAGAIN)
        {
            return Err(PortError::new(
                ErrorCode::Conflict,
                "каталог состояния уже используется другим Core",
            ));
        }
        return Err(PortError::new(
            ErrorCode::EngineError,
            format!("flock core.lock: {error}"),
        ));
    }
    // SAFETY: fd валиден и передан во владение File; Drop закроет его и снимет flock.
    let file = unsafe { std::fs::File::from_raw_fd(fd) };
    Ok(StateLock { file })
}

#[cfg(unix)]
impl Drop for StateLock {
    fn drop(&mut self) {
        use std::os::unix::io::AsRawFd;
        // Снимаем блокировку явно, как и на Windows. Одного close(fd) не
        // достаточно: если другой поток в этот момент делает fork для запуска
        // дочернего процесса, fork копирует fd до того, как O_CLOEXEC закроет
        // его при exec. flock привязан к открытому описанию файла, поэтому
        // закрытие fd в Core не освободит блокировку, пока копия в child жива.
        // LOCK_UN снимает её для всего открытого описания сразу.
        unsafe {
            libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

#[cfg(windows)]
pub fn lock_windows(path: &std::path::Path) -> Result<StateLock, PortError> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx,
    };
    use windows_sys::Win32::System::IO::OVERLAPPED;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|error| PortError::new(ErrorCode::EngineError, format!("core.lock: {error}")))?;
    let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
    let locked = unsafe {
        LockFileEx(
            file.as_raw_handle() as _,
            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
            0,
            u32::MAX,
            u32::MAX,
            &mut overlapped,
        )
    };
    if locked == 0 {
        let error = std::io::Error::last_os_error();
        return Err(PortError::new(
            ErrorCode::Conflict,
            format!("каталог состояния уже используется другим Core: {error}"),
        ));
    }
    Ok(StateLock { file })
}

#[cfg(windows)]
impl Drop for StateLock {
    fn drop(&mut self) {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::UnlockFileEx;
        use windows_sys::Win32::System::IO::OVERLAPPED;
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        // SAFETY: handle принадлежит file; снимаем ту же блокировку диапазона.
        unsafe {
            UnlockFileEx(
                self.file.as_raw_handle() as _,
                0,
                u32::MAX,
                u32::MAX,
                &mut overlapped,
            );
        }
    }
}

#[cfg(not(any(unix, windows)))]
pub fn lock_unsupported() -> Result<StateLock, PortError> {
    Err(PortError::new(
        ErrorCode::Unsupported,
        "платформа не поддерживает эксклюзивную блокировку каталога состояния",
    ))
}
