//! Windows host roots. Только разрешённые каталоги, без сканирования диска.

use std::path::PathBuf;

/// Корни по умолчанию для Windows-хоста.
pub fn default_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        roots.push(PathBuf::from(profile).join(".local").join("bin"));
    }
    if let Some(appdata) = std::env::var_os("APPDATA") {
        roots.push(PathBuf::from(appdata).join("npm"));
    }
    roots
}
