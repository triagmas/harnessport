//! Unix-only: проверки POSIX-прав и symlink.
//! Windows fail-closed проверяется отдельно в windows_fail_closed.rs.
#![cfg(unix)]
//! A3: токен не утекает в Debug/логи, symlink и TOCTOU закрыты (R1).

use harnessport_core::auth::CoreAuth;
use std::path::{Path, PathBuf};

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "harnessport-auth-{label}-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("время")
                .as_nanos(),
            {
                static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            }
        ));
        std::fs::create_dir_all(&path).expect("tmp");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).expect("0700");
        }
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn token_of(directory: &Path) -> String {
    std::fs::read_to_string(directory.join("api-token"))
        .expect("токен")
        .trim()
        .to_string()
}

#[test]
fn debug_does_not_leak_token() {
    let directory = TempDir::new("debug");
    let auth = CoreAuth::load_or_create(directory.path()).expect("auth");
    let token = token_of(directory.path());
    assert_eq!(token.len(), 64);

    let debug = format!("{auth:?}");
    assert!(!debug.contains(&token), "Debug напечатал токен: {debug}");
    assert!(debug.contains("<скрыт>"), "ожидали явную маску: {debug}");
    // Отладочное представление не должно раскрывать и префикс токена.
    assert!(
        !debug.contains(&token[..8]),
        "Debug напечатал префикс токена"
    );
}

#[cfg(unix)]
#[test]
fn symlink_token_file_is_rejected() {
    use std::os::unix::fs::symlink;
    let real = TempDir::new("real");
    let linked = TempDir::new("linked");
    let auth = CoreAuth::load_or_create(real.path()).expect("auth");
    assert!(auth.accepts(&token_of(real.path())));

    // Подменяем файл в «linked» симлинком на настоящий токен.
    symlink(
        real.path().join("api-token"),
        linked.path().join("api-token"),
    )
    .expect("symlink");
    let error = CoreAuth::load_or_create(linked.path()).expect_err("symlink должен быть отвергнут");
    assert!(
        error.message.contains("безопасно") || error.message.contains("symlink"),
        "{}",
        error.message
    );
}

#[cfg(unix)]
#[test]
fn symlinked_state_directory_is_rejected() {
    use std::os::unix::fs::symlink;
    let real = TempDir::new("state-real");
    let holder = TempDir::new("state-holder");
    let _auth = CoreAuth::load_or_create(real.path()).expect("auth в реальном каталоге");

    // --state указывает на симлинк: каталог нельзя открыть без следования.
    let linked = holder.path().join("state-link");
    symlink(real.path(), &linked).expect("symlink каталога");
    let error = CoreAuth::load_or_create(&linked).expect_err("symlink каталога отвергнут");
    assert!(
        error.message.contains("отклонён")
            || error.message.contains("симлинк")
            || error.message.contains("symbolic"),
        "{}",
        error.message
    );
}

#[cfg(unix)]
#[test]
fn symlinked_state_ancestor_is_rejected() {
    use std::os::unix::fs::symlink;
    let real = TempDir::new("anc-real");
    let holder = TempDir::new("anc-holder");
    std::fs::create_dir_all(real.path().join("nested")).expect("nested");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            real.path().join("nested"),
            std::fs::Permissions::from_mode(0o700),
        )
        .expect("0700");
    }
    let _auth = CoreAuth::load_or_create(&real.path().join("nested")).expect("auth");

    // Промежуточный компонент пути — симлинк.
    let alias = holder.path().join("alias");
    symlink(real.path(), &alias).expect("symlink предка");
    let error = CoreAuth::load_or_create(&alias.join("nested"))
        .expect_err("симлинк в предке пути отвергнут");
    assert!(
        error.message.contains("отклонён") || error.message.contains("symbolic"),
        "{}",
        error.message
    );
}

#[test]
fn default_state_dir_is_absolute_and_not_relative() {
    let directory = CoreAuth::default_state_dir().expect("state dir по умолчанию");
    assert!(directory.is_absolute(), "{}", directory.display());
    assert!(
        directory.ends_with("harnessport"),
        "{}",
        directory.display()
    );
    assert_ne!(directory, PathBuf::from(".harnessport"));
}

#[test]
fn repository_ignores_default_state_directory() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..");
    let ignore = std::fs::read_to_string(root.join(".gitignore")).expect("gitignore");
    assert!(
        ignore.contains(".harnessport/"),
        "дефолтный state path должен быть в .gitignore"
    );
}
