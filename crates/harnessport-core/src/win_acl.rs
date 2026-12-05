//! Windows: безопасное создание state dir/token с owner-only DACL.
//!
//! DACL задаётся атомарно при создании через SDDL и `SECURITY_ATTRIBUTES`, а не
//! «создать и потом ужесточить».

#![cfg(windows)]

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
    ConvertStringSidToSidW, GetNamedSecurityInfoW, GetSecurityInfo, SDDL_REVISION_1,
    SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, GetAce, GetLengthSid,
    GetTokenInformation, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SE_DACL_PROTECTED,
    SECURITY_DESCRIPTOR, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CREATE_NEW, CreateDirectoryW, CreateFileW, FILE_ATTRIBUTE_NORMAL,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ,
    FILE_GENERIC_WRITE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    GetFileInformationByHandle, OPEN_EXISTING, ReadFile, WriteFile,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

fn wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain(std::iter::once(0)).collect()
}

fn current_user_sid_string() -> Result<String, String> {
    let mut token = std::ptr::null_mut();
    // SAFETY: псевдо-handle процесса.
    let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
    if ok == 0 {
        return Err("OpenProcessToken для SDDL".to_string());
    }
    let mut size = 0u32;
    // SAFETY: получение размера.
    unsafe { GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut size) };
    let mut buffer = vec![0u8; size as usize];
    // SAFETY: буфер достаточен.
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            size,
            &mut size,
        )
    };
    // SAFETY: закрываем handle.
    unsafe { CloseHandle(token) };
    if ok == 0 {
        return Err("TokenUser для SDDL".to_string());
    }
    let user: &TOKEN_USER = unsafe { &*buffer.as_ptr().cast() };
    let mut string_ptr: *mut u16 = std::ptr::null_mut();
    // SAFETY: SID из TOKEN_USER; строка освобождается LocalFree.
    let ok = unsafe { ConvertSidToStringSidW(user.User.Sid, &mut string_ptr) };
    if ok == 0 || string_ptr.is_null() {
        return Err("ConvertSidToStringSidW".to_string());
    }
    let mut length = 0usize;
    // SAFETY: строка с NUL.
    while unsafe { *string_ptr.add(length) } != 0 {
        length += 1;
    }
    let slice = unsafe { std::slice::from_raw_parts(string_ptr, length) };
    let value = String::from_utf16_lossy(slice);
    // SAFETY: строка выделена ConvertSidToStringSidW.
    unsafe { LocalFree(string_ptr as *mut std::ffi::c_void) };
    Ok(value)
}

fn sddl(value: &str) -> Result<PSECURITY_DESCRIPTOR, String> {
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    let source = wide(OsStr::new(value));
    // SAFETY: валидная строка SDDL и выходной указатель.
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            source.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err("SDDL не разобран".to_string());
    }
    Ok(descriptor)
}

struct Descriptor(PSECURITY_DESCRIPTOR);

impl Drop for Descriptor {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: дескриптор создан ConvertStringSecurityDescriptorToSecurityDescriptorW.
            unsafe { LocalFree(self.0) };
        }
    }
}

fn security_attributes(
    descriptor: &Descriptor,
) -> windows_sys::Win32::Security::SECURITY_ATTRIBUTES {
    windows_sys::Win32::Security::SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<windows_sys::Win32::Security::SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    }
}

/// Отклоняет reparse point (symlink/junction) до открытия.
pub fn reject_reparse(path: &Path) -> Result<(), String> {
    use std::os::windows::fs::MetadataExt;
    let metadata =
        std::fs::symlink_metadata(path).map_err(|error| format!("symlink_metadata: {error}"))?;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err("reparse point запрещён".to_string());
    }
    Ok(())
}

/// Отклоняет reparse point у любого существующего предка (ancestor swap).
pub fn reject_reparse_ancestors(path: &Path) -> Result<(), String> {
    for ancestor in path.ancestors().skip(1) {
        if ancestor.as_os_str().is_empty() || !ancestor.exists() {
            continue;
        }
        reject_reparse(ancestor)?;
    }
    Ok(())
}

/// Создаёт каталог с protected owner-only DACL или проверяет существующий.
pub fn ensure_secure_dir(path: &Path) -> Result<(), String> {
    reject_reparse_ancestors(path)?;
    if path.exists() {
        reject_reparse(path)?;
    }
    if !path.exists() {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("родитель state dir: {error}"))?;
        }
    }
    let sid = current_user_sid_string()?;
    let descriptor = Descriptor(sddl(&format!("O:{sid}D:P(A;OICI;FA;;;{sid})"))?);
    let mut attributes = security_attributes(&descriptor);
    let wide_path = wide(path.as_os_str());
    // SAFETY: путь и SECURITY_ATTRIBUTES валидны на время вызова.
    let ok = unsafe { CreateDirectoryW(wide_path.as_ptr(), &mut attributes) };
    if ok == 0 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_ALREADY_EXISTS as i32) {
            verify_secure(path)?;
            return verify_dir_inheritance_flags(path);
        }
        return Err(format!("создание state dir: {error}"));
    }
    verify_dir_inheritance_flags(path)
}

/// Каталог должен распространять owner-only ACE на потомков (OI|CI).
fn verify_dir_inheritance_flags(path: &Path) -> Result<(), String> {
    let handle = open_handle(
        path,
        0x0002_0000, // READ_CONTROL
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
    )?;
    let guard = FileGuard(handle);
    verify_handle_not_reparse_attribute(guard.0)?;
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: handle валиден; дескриптор освобождается LocalFree.
    let status = unsafe {
        GetSecurityInfo(
            guard.0,
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    if status != 0 {
        return Err(format!("GetSecurityInfo(dir flags): {status}"));
    }
    let result = (|| {
        if dacl.is_null() || unsafe { (*dacl).AceCount } != 1 {
            return Err("ожидался один ACE каталога".to_string());
        }
        let mut ace: *mut std::ffi::c_void = std::ptr::null_mut();
        if unsafe { GetAce(dacl, 0, &mut ace) } == 0 || ace.is_null() {
            return Err("GetAce(dir) не удался".to_string());
        }
        let flags = unsafe { (*(ace as *const ACE_HEADER)).AceFlags };
        const OBJECT_INHERIT_ACE: u8 = 0x1;
        const CONTAINER_INHERIT_ACE: u8 = 0x2;
        if flags & (OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE)
            != (OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE)
        {
            return Err("ACE каталога не наследуется на файлы и каталоги".to_string());
        }
        Ok(())
    })();
    // SAFETY: дескриптор выделен GetSecurityInfo.
    unsafe { LocalFree(descriptor) };
    result
}

/// Создаёт новый файл с owner-only DACL. Существующий файл — ошибка.
pub fn write_secure_new(path: &Path, contents: &[u8]) -> Result<(), String> {
    if path.exists() {
        reject_reparse(path)?;
    }
    let sid = current_user_sid_string()?;
    let descriptor = Descriptor(sddl(&format!("O:{sid}D:P(A;;FA;;;{sid})"))?);
    let mut attributes = security_attributes(&descriptor);
    let wide_path = wide(path.as_os_str());
    // SAFETY: валидные путь/атрибуты; handle закрывается ниже.
    let handle = unsafe {
        CreateFileW(
            wide_path.as_ptr(),
            FILE_GENERIC_WRITE,
            0,
            &mut attributes,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };
    if handle == -1isize as *mut std::ffi::c_void {
        return Err(format!(
            "создание файла: {}",
            std::io::Error::last_os_error()
        ));
    }
    let mut written = 0u32;
    // SAFETY: handle валиден, буфер живёт дольше вызова.
    let ok = unsafe {
        WriteFile(
            handle,
            contents.as_ptr(),
            contents.len() as u32,
            &mut written,
            std::ptr::null_mut(),
        )
    };
    // SAFETY: закрываем собственный handle.
    unsafe { CloseHandle(handle) };
    if ok == 0 || written as usize != contents.len() {
        return Err("запись токена неполна".to_string());
    }
    Ok(())
}

/// Handle, живущий до drop: блокирует rename/delete объекта на время работы.
pub struct FileGuard(windows_sys::Win32::Foundation::HANDLE);

// HANDLE можно использовать из любого потока; доступ регулируется ядром.
unsafe impl Send for FileGuard {}
unsafe impl Sync for FileGuard {}

impl std::fmt::Debug for FileGuard {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("FileGuard")
    }
}

impl Drop for FileGuard {
    fn drop(&mut self) {
        // SAFETY: handle открыт этим модулем.
        unsafe { CloseHandle(self.0) };
    }
}

fn open_handle(
    path: &Path,
    access: u32,
    share: u32,
    flags: u32,
) -> Result<windows_sys::Win32::Foundation::HANDLE, String> {
    let wide_path = wide(path.as_os_str());
    // SAFETY: валидный путь и параметры.
    let handle = unsafe {
        CreateFileW(
            wide_path.as_ptr(),
            access,
            share,
            std::ptr::null_mut(),
            OPEN_EXISTING,
            flags,
            std::ptr::null_mut(),
        )
    };
    if handle == -1isize as *mut std::ffi::c_void {
        return Err(format!("CreateFileW: {}", std::io::Error::last_os_error()));
    }
    Ok(handle)
}

/// verify+read token по одному handle: DACL проверяется на том же handle.
pub fn read_verified(path: &Path) -> Result<(FileGuard, Vec<u8>), String> {
    let handle = open_handle(
        path,
        FILE_GENERIC_READ,
        FILE_SHARE_READ,
        FILE_FLAG_OPEN_REPARSE_POINT,
    )?;
    // RAII сразу после open: любая ошибка ниже закрывает handle.
    let guard = FileGuard(handle);
    verify_handle_not_reparse_attribute(guard.0)?;
    verify_handle(guard.0, false)?;
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let mut read = 0u32;
        // SAFETY: handle валиден, буфер принадлежит нам.
        let ok = unsafe {
            ReadFile(
                guard.0,
                chunk.as_mut_ptr(),
                chunk.len() as u32,
                &mut read,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            // guard закроет handle при выходе из функции.
            return Err(format!("ReadFile: {}", std::io::Error::last_os_error()));
        }
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..read as usize]);
        if bytes.len() > 64 * 1024 {
            return Err("token слишком велик".to_string());
        }
    }
    Ok((guard, bytes))
}

/// Проверяет DACL по handle (verify-only, share all не мешает SQLite).
pub fn verify_path_handle(path: &Path) -> Result<(), String> {
    let flags = FILE_FLAG_OPEN_REPARSE_POINT
        | if path.is_dir() {
            FILE_FLAG_BACKUP_SEMANTICS
        } else {
            0
        };
    let handle = open_handle(
        path,
        0x0002_0000, // READ_CONTROL
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        flags,
    )?;
    let guard = FileGuard(handle);
    verify_handle_not_reparse_attribute(guard.0)?;
    verify_handle(guard.0, !path.is_dir())
}

/// Открывает и проверяет каталог; handle держится до drop (rename/delete блокируются).
pub fn open_verified_dir(path: &Path) -> Result<FileGuard, String> {
    let handle = open_handle(
        path,
        0x0002_0000, // READ_CONTROL
        FILE_SHARE_READ | FILE_SHARE_WRITE,
        FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
    )?;
    match verify_handle(handle, true) {
        Ok(()) => Ok(FileGuard(handle)),
        Err(error) => {
            // SAFETY: закрываем handle при отказе.
            unsafe { CloseHandle(handle) };
            Err(error)
        }
    }
}

/// Граница доверия — корень профиля пользователя: выше него ACL задаёт ОС.
fn trusted_boundary_contains(ancestor: &Path) -> bool {
    std::env::var_os("USERPROFILE")
        .map(std::path::PathBuf::from)
        .map(|profile| profile.starts_with(ancestor))
        .unwrap_or(false)
}

/// Разбирает строковый SID (например, S-1-5-18) в байты.
fn sid_from_string(text: &str) -> Result<Vec<u8>, String> {
    let wide_text = wide(OsStr::new(text));
    let mut pointer: *mut std::ffi::c_void = std::ptr::null_mut();
    // SAFETY: строка NUL-terminated, память освобождается LocalFree.
    let ok = unsafe { ConvertStringSidToSidW(wide_text.as_ptr(), &mut pointer) };
    if ok == 0 || pointer.is_null() {
        return Err(format!("ConvertStringSidToSidW({text})"));
    }
    let length = unsafe { GetLengthSid(pointer) } as usize;
    // SAFETY: SID валиден, длина получена из API.
    let bytes = unsafe { std::slice::from_raw_parts(pointer as *const u8, length) }.to_vec();
    unsafe { LocalFree(pointer) };
    Ok(bytes)
}

/// В DACL предка запрещены write-ACE для SID вне доверенного списка.
fn verify_ancestor_dacl(
    handle: windows_sys::Win32::Foundation::HANDLE,
    trusted: &[Vec<u8>],
    ancestor: &Path,
) -> Result<(), String> {
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: handle валиден; дескриптор освобождается LocalFree.
    let status = unsafe {
        GetSecurityInfo(
            handle,
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    if status != 0 {
        return Err(format!("GetSecurityInfo(ancestor dacl): {status}"));
    }
    let result = (|| {
        if dacl.is_null() {
            return Err("DACL предка отсутствует".to_string());
        }
        let count = unsafe { (*dacl).AceCount } as usize;
        eprintln!("DBG dacl ancestor={} count={}", ancestor.display(), count);
        for index in 0..count {
            let mut ace: *mut std::ffi::c_void = std::ptr::null_mut();
            if unsafe { GetAce(dacl, index as u32, &mut ace) } == 0 || ace.is_null() {
                return Err("GetAce(ancestor) не удался".to_string());
            }
            let header = unsafe { &*(ace as *const ACE_HEADER) };
            let bytes =
                unsafe { std::slice::from_raw_parts(ace as *const u8, header.AceSize as usize) };
            // Проверяются все разрешающие типы; deny не выдаёт доступ.
            let allowed_type = matches!(bytes[0], 0 | 5 | 9 | 11);
            if !allowed_type {
                continue;
            }
            let mask = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
            // Опасны generic-all/write, delete, delete-child, DACL/owner и
            // write-data/attributes: они дают контроль над entry state dir.
            // Create/add (0x2/0x4) не даёт контролировать существующий entry;
            // опасны generic-all/write, delete, delete-child, DACL/owner,
            // write-data/attributes.
            const WRITE_BITS: u32 =
                0x1000_0000 | 0x4000_0000 | 0x10 | 0x100 | 0x40 | 0x1_0000 | 0x4_0000 | 0x8_0000;
            if mask & WRITE_BITS == 0 {
                continue;
            }
            let base = std::mem::size_of::<ACE_HEADER>() + 4;
            if bytes.len() < base + 8 {
                return Err("ACE предка короче минимального".to_string());
            }
            // Object ACE: после mask идёт flags + optional GUID'ы.
            let mut sid_offset = base;
            if matches!(bytes[0], 5 | 11) {
                let flags = u32::from_le_bytes([
                    bytes[base],
                    bytes[base + 1],
                    bytes[base + 2],
                    bytes[base + 3],
                ]);
                sid_offset += 4;
                if flags & 0x1 != 0 {
                    sid_offset += 16;
                }
                if flags & 0x2 != 0 {
                    sid_offset += 16;
                }
            }
            if bytes.len() < sid_offset + 8 {
                return Err("SID предка выходит за границы ACE".to_string());
            }
            let sid_count = bytes[sid_offset + 1] as usize;
            let sid_len = 8 + sid_count * 4;
            if sid_offset + sid_len > bytes.len() {
                return Err("SID предка выходит за границы ACE".to_string());
            }
            let sid = &bytes[sid_offset..sid_offset + sid_len];
            if !trusted.iter().any(|allowed| allowed.as_slice() == sid) {
                let mut text: *mut u16 = std::ptr::null_mut();
                let ok = unsafe { ConvertSidToStringSidW(sid as *const _ as *mut _, &mut text) };
                let name = if ok != 0 && !text.is_null() {
                    let mut length = 0usize;
                    while unsafe { *text.add(length) } != 0 {
                        length += 1;
                    }
                    let slice = unsafe { std::slice::from_raw_parts(text, length) };
                    let value = String::from_utf16_lossy(slice);
                    unsafe { LocalFree(text as *mut _) };
                    value
                } else {
                    "unknown".to_string()
                };
                return Err(format!(
                    "write-ACE предка {} выдан недоверенному SID {name}",
                    ancestor.display()
                ));
            }
        }
        Ok(())
    })();
    // SAFETY: дескриптор выделен GetSecurityInfo.
    unsafe { LocalFree(descriptor) };
    result
}

/// Граница доверия: предок либо принадлежит текущему пользователю, либо
/// системному SID (SYSTEM/Administrators/TrustedInstaller). Иначе fail-closed.
fn verify_ancestor_owner(
    handle: windows_sys::Win32::Foundation::HANDLE,
    ancestor: &Path,
    check_dacl: bool,
) -> Result<(), String> {
    let mut owner: *mut std::ffi::c_void = std::ptr::null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: handle валиден; дескриптор освобождается LocalFree.
    let status = unsafe {
        GetSecurityInfo(
            handle,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    if status != 0 {
        return Err(format!("GetSecurityInfo(ancestor owner): {status}"));
    }
    let result = (|| {
        if owner.is_null() {
            return Err("owner предка отсутствует".to_string());
        }
        let current = current_user_sid()?;
        let actual = sid_bytes(owner);
        if actual == current {
            return Ok(());
        }
        let mut trusted = vec![current.clone()];
        for text in [
            "S-1-5-18",
            "S-1-5-32-544",
            "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464",
        ] {
            trusted.push(sid_from_string(text)?);
        }
        if trusted.iter().any(|sid| sid == &actual) {
            if check_dacl {
                verify_ancestor_dacl(handle, &trusted, ancestor)?;
            }
            return Ok(());
        }
        Err("предок state dir принадлежит недоверенному owner".to_string())
    })();
    // SAFETY: дескриптор выделен GetSecurityInfo.
    unsafe { LocalFree(descriptor) };
    result
}

/// Удерживает state dir и всех существующих предков без FILE_SHARE_DELETE.
/// Пока живы handles, rename/delete любого элемента цепочки заблокирован.
pub fn hold_ancestor_chain(state_dir: &Path) -> Result<Vec<FileGuard>, String> {
    // От корня к листу: каждый handle проверяется до проверок файлов.
    let mut chain: Vec<&Path> = state_dir
        .ancestors()
        .filter(|ancestor| !ancestor.as_os_str().is_empty() && ancestor.exists())
        .collect();
    chain.reverse();
    let mut guards = Vec::new();
    let last = chain.len().saturating_sub(1);
    for (index, ancestor) in chain.iter().enumerate() {
        let handle = open_handle(
            ancestor,
            0x0002_0000,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
        )?;
        if let Err(error) = verify_handle_not_reparse(handle) {
            unsafe { CloseHandle(handle) };
            return Err(error);
        }
        if index == last {
            if let Err(error) = verify_handle(handle, true) {
                unsafe { CloseHandle(handle) };
                return Err(error);
            }
        } else if let Err(error) = {
            eprintln!(
                "DBG ancestor={} check={}",
                ancestor.display(),
                !trusted_boundary_contains(ancestor)
            );
            verify_ancestor_owner(handle, ancestor, !trusted_boundary_contains(ancestor))
        } {
            unsafe { CloseHandle(handle) };
            return Err(error);
        }
        guards.push(FileGuard(handle));
    }
    Ok(guards)
}

/// Reparse по атрибутам handle для файла (без требования DIRECTORY).
fn verify_handle_not_reparse_attribute(
    handle: windows_sys::Win32::Foundation::HANDLE,
) -> Result<(), String> {
    let mut info = unsafe { std::mem::zeroed::<BY_HANDLE_FILE_INFORMATION>() };
    let ok = unsafe { GetFileInformationByHandle(handle, &mut info) };
    if ok == 0 {
        return Err("GetFileInformationByHandle не удался".to_string());
    }
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err("reparse point на handle запрещён".to_string());
    }
    Ok(())
}

/// Reparse проверяется по атрибутам открытого handle, не по пути.
fn verify_handle_not_reparse(handle: windows_sys::Win32::Foundation::HANDLE) -> Result<(), String> {
    let mut info = unsafe { std::mem::zeroed::<BY_HANDLE_FILE_INFORMATION>() };
    let ok = unsafe { GetFileInformationByHandle(handle, &mut info) };
    if ok == 0 {
        return Err("GetFileInformationByHandle не удался".to_string());
    }
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err("reparse point на handle запрещён".to_string());
    }
    if info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
        return Err("ожидался каталог".to_string());
    }
    Ok(())
}

/// Создаёт пустой файл с owner-only DACL до открытия SQLite.
pub fn create_secure_empty_file(path: &Path) -> Result<(), String> {
    if path.exists() {
        return verify_path_handle(path);
    }
    let sid = current_user_sid_string()?;
    let descriptor = Descriptor(sddl(&format!("O:{sid}D:P(A;;FA;;;{sid})"))?);
    let mut attributes = security_attributes(&descriptor);
    let wide_path = wide(path.as_os_str());
    // SAFETY: валидные путь и атрибуты.
    let handle = unsafe {
        CreateFileW(
            wide_path.as_ptr(),
            FILE_GENERIC_WRITE,
            0,
            &mut attributes,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };
    if handle == -1isize as *mut std::ffi::c_void {
        return Err(format!(
            "создание registry: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: закрываем собственный handle.
    unsafe { CloseHandle(handle) };
    Ok(())
}

fn verify_handle(
    handle: windows_sys::Win32::Foundation::HANDLE,
    require_protected: bool,
) -> Result<(), String> {
    let mut owner: *mut std::ffi::c_void = std::ptr::null_mut();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: handle валиден; память освобождается LocalFree.
    let status = unsafe {
        GetSecurityInfo(
            handle,
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | OWNER_SECURITY_INFORMATION,
            &mut owner,
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    if status != 0 {
        return Err(format!("GetSecurityInfo: {status}"));
    }
    let result = validate_descriptor(owner, dacl, descriptor, require_protected);
    // SAFETY: дескриптор выделен GetSecurityInfo.
    unsafe { LocalFree(descriptor) };
    result
}

fn validate_descriptor(
    owner: *mut std::ffi::c_void,
    dacl: *mut ACL,
    descriptor: PSECURITY_DESCRIPTOR,
    require_protected: bool,
) -> Result<(), String> {
    let owner_expected = current_user_sid()?;
    if sid_bytes(owner) != owner_expected {
        return Err("владелец не текущий пользователь".to_string());
    }
    if dacl.is_null() {
        return Err("DACL отсутствует".to_string());
    }
    let control = unsafe { (*(descriptor as *const SECURITY_DESCRIPTOR)).Control };
    if require_protected && control & SE_DACL_PROTECTED as u16 == 0 {
        return Err("DACL наследуется (не protected)".to_string());
    }
    let ace_count = unsafe { (*dacl).AceCount } as usize;
    if ace_count != 1 {
        return Err(format!("ожидался один ACE, найдено {ace_count}"));
    }
    let mut ace: *mut std::ffi::c_void = std::ptr::null_mut();
    let got = unsafe { GetAce(dacl, 0, &mut ace) };
    if got == 0 || ace.is_null() {
        return Err("GetAce(0) не удался".to_string());
    }
    let dacl_len = unsafe { (*dacl).AclSize } as usize;
    let dacl_start = dacl as usize;
    let offset = (ace as usize).saturating_sub(dacl_start);
    let header = unsafe { &*(ace as *const ACE_HEADER) };
    check_ace_bounds(offset, header.AceSize as usize, dacl_len)?;
    let bytes = unsafe { std::slice::from_raw_parts(ace as *const u8, header.AceSize as usize) };
    validate_allowed_ace(bytes, &owner_expected)
}

fn current_user_sid() -> Result<Vec<u8>, String> {
    let mut token = std::ptr::null_mut();
    // SAFETY: псевдо-handle текущего процесса.
    let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
    if ok == 0 {
        return Err(format!(
            "OpenProcessToken: {}",
            std::io::Error::last_os_error()
        ));
    }
    let mut size = 0u32;
    // SAFETY: первый вызов получает размер.
    unsafe { GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut size) };
    let mut buffer = vec![0u8; size as usize];
    // SAFETY: буфер достаточного размера.
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            size,
            &mut size,
        )
    };
    // SAFETY: закрываем собственный token handle.
    unsafe { CloseHandle(token) };
    if ok == 0 {
        return Err("GetTokenInformation(TokenUser) не удался".to_string());
    }
    let user: &TOKEN_USER = unsafe { &*buffer.as_ptr().cast() };
    let sid = user.User.Sid as *const u8;
    // SID: revision(1)+count(1)+authority(6)+subauth(count*4)
    let count = unsafe { *sid.add(1) } as usize;
    let length = 8 + count * 4;
    let slice = unsafe { std::slice::from_raw_parts(sid, length) };
    Ok(slice.to_vec())
}

fn sid_bytes(sid: *const std::ffi::c_void) -> Vec<u8> {
    let sid = sid as *const u8;
    // SAFETY: SID из системного API.
    let count = unsafe { *sid.add(1) } as usize;
    let length = 8 + count * 4;
    unsafe { std::slice::from_raw_parts(sid, length) }.to_vec()
}

/// Проверяет, что ACE с заголовком и полной длиной помещается в DACL.
fn check_ace_bounds(offset: usize, ace_size: usize, dacl_len: usize) -> Result<(), String> {
    let header = std::mem::size_of::<ACE_HEADER>();
    if offset < std::mem::size_of::<ACL>() || offset + header > dacl_len {
        return Err("заголовок ACE вне DACL".to_string());
    }
    if ace_size < header || offset + ace_size > dacl_len {
        return Err("ACE выходит за границы DACL".to_string());
    }
    Ok(())
}

/// Проверяет ровно один ACCESS_ALLOWED ACE: тип, маску, длину SID и owner.
/// Все чтения начинаются только после проверки минимального размера.
fn validate_allowed_ace(ace: &[u8], owner: &[u8]) -> Result<(), String> {
    const HEADER: usize = std::mem::size_of::<ACE_HEADER>() + 4;
    if ace.len() < HEADER + 8 {
        return Err("ACE короче минимального".to_string());
    }
    let declared = u16::from_le_bytes([ace[2], ace[3]]) as usize;
    if declared != ace.len() || declared < HEADER + 8 {
        return Err("AceSize не совпадает с длиной".to_string());
    }
    if ace[0] != 0 {
        return Err("ACE не ACCESS_ALLOWED".to_string());
    }
    let mask = u32::from_le_bytes([ace[4], ace[5], ace[6], ace[7]]);
    if mask & 0x001F_01FF != 0x001F_01FF {
        return Err("ACE без FILE_ALL_ACCESS".to_string());
    }
    let sid_count = ace[HEADER + 1] as usize;
    let sid_len = 8 + sid_count * 4;
    if HEADER + sid_len > declared {
        return Err("SID выходит за границы ACE".to_string());
    }
    let sid = &ace[HEADER..HEADER + sid_len];
    if sid != owner {
        return Err("ACE выдан не owner".to_string());
    }
    Ok(())
}

/// Проверяет: DACL protected, owner — текущий пользователь, ровно один
/// разрешающий ACE для owner и нет прочих ACE.
pub fn verify_secure(path: &Path) -> Result<(), String> {
    verify_secure_impl(path, true)
}

/// Как verify_secure, но допускает наследование DACL (файлы внутри защищённого каталога).
pub fn verify_secure_inherited(path: &Path) -> Result<(), String> {
    verify_secure_impl(path, false)
}

fn verify_secure_impl(path: &Path, require_protected: bool) -> Result<(), String> {
    let owner_expected = current_user_sid()?;
    let wide_path = wide(path.as_os_str());
    let mut owner: *mut std::ffi::c_void = std::ptr::null_mut();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: выходные указатели валидны; память освобождается LocalFree.
    let status = unsafe {
        GetNamedSecurityInfoW(
            wide_path.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | OWNER_SECURITY_INFORMATION,
            &mut owner,
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    if status != 0 {
        return Err(format!("GetNamedSecurityInfoW: {status}"));
    }
    let result = (|| {
        if sid_bytes(owner) != owner_expected {
            return Err("владелец не текущий пользователь".to_string());
        }
        if dacl.is_null() {
            return Err("DACL отсутствует".to_string());
        }
        let control = unsafe { (*(descriptor as *const SECURITY_DESCRIPTOR)).Control };
        if require_protected && control & SE_DACL_PROTECTED as u16 == 0 {
            return Err("DACL наследуется (не protected)".to_string());
        }
        let ace_count = unsafe { (*dacl).AceCount } as usize;
        if ace_count != 1 {
            return Err(format!("ожидался один ACE, найдено {ace_count}"));
        }
        let mut ace: *mut std::ffi::c_void = std::ptr::null_mut();
        let got = unsafe { GetAce(dacl, 0, &mut ace) };
        if got == 0 || ace.is_null() {
            return Err("GetAce(0) не удался".to_string());
        }
        // Границы: ACE должен целиком лежать внутри DACL до чтения заголовка.
        let dacl_len = unsafe { (*dacl).AclSize } as usize;
        let dacl_start = dacl as usize;
        let ace_addr = ace as usize;
        let offset = ace_addr
            .checked_sub(dacl_start)
            .ok_or_else(|| "ACE вне DACL".to_string())?;
        if offset < std::mem::size_of::<ACL>()
            || offset + std::mem::size_of::<ACE_HEADER>() > dacl_len
        {
            return Err("заголовок ACE вне DACL".to_string());
        }
        let header = unsafe { &*(ace as *const ACE_HEADER) };
        let ace_size = header.AceSize as usize;
        check_ace_bounds(offset, ace_size, dacl_len)?;
        let bytes = unsafe { std::slice::from_raw_parts(ace as *const u8, ace_size) };
        validate_allowed_ace(bytes, &owner_expected)?;
        Ok(())
    })();
    // SAFETY: дескриптор выделен GetNamedSecurityInfoW.
    unsafe { LocalFree(descriptor) };
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncated_ace_is_rejected_before_parsing() {
        let owner = [1u8, 2, 0, 0, 0, 0, 0, 5, 1, 2, 0, 0, 0, 0, 0, 9];
        assert!(validate_allowed_ace(&[], &owner).is_err());
        assert!(validate_allowed_ace(&[0u8; 8], &owner).is_err());
        let mut short = vec![0u8; 12];
        short[2] = 12;
        short[3] = 0;
        assert!(validate_allowed_ace(&short, &owner).is_err());
    }

    #[test]
    fn ace_must_fit_inside_dacl_extent() {
        let dacl = std::mem::size_of::<ACL>();
        assert!(
            check_ace_bounds(dacl, 12, dacl + 11).is_err(),
            "ACE за DACL"
        );
        assert!(check_ace_bounds(0, 12, dacl + 64).is_err(), "ACE до DACL");
        assert!(check_ace_bounds(dacl, 12, dacl + 12).is_ok());
    }
}
