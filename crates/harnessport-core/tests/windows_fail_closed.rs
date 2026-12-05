//! Windows: state dir и token создаются с owner-only protected DACL.

#![cfg(windows)]

/// Доверенная цепочка: профиль пользователя, не F:\ с Authenticated Users(M).
fn test_root() -> std::path::PathBuf {
    let base = std::env::var_os("USERPROFILE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("AppData")
        .join("Local")
        .join("Temp");
    std::fs::create_dir_all(&base).expect("trusted temp");
    base
}

#[test]
fn secure_core_state_creates_owner_only_token() {
    let directory = test_root().join(format!(
        "harnessport-win-secure-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("время")
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&directory);
    let state = harnessport_core::api::CoreState::new(&directory).expect("secure state");
    drop(state);
    harnessport_core::win_acl::verify_secure(&directory).expect("state dir owner-only");
    let token_path = directory.join("api-token");
    harnessport_core::win_acl::verify_secure(&token_path).expect("token owner-only");
    let token = std::fs::read_to_string(&token_path).expect("token");
    assert_eq!(token.trim().len(), 64, "токен из 32 байт hex");
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn existing_insecure_token_is_rejected() {
    let directory = test_root().join(format!(
        "harnessport-win-insecure-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("время")
            .as_nanos()
    ));
    std::fs::create_dir_all(&directory).expect("tmp");
    std::fs::write(directory.join("api-token"), "00".repeat(32)).expect("write");
    let error = harnessport_core::api::CoreState::new(&directory)
        .expect_err("обычный файл без DACL должен быть отклонён");
    assert!(!error.message.is_empty());
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn state_dir_rename_blocked_while_core_runs() {
    let directory = test_root().join(format!(
        "harnessport-win-swap-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("время")
            .as_nanos()
    ));
    let state = harnessport_core::api::CoreState::new(&directory).expect("state");
    let target = directory.with_extension("renamed");
    assert!(
        std::fs::rename(&directory, &target).is_err(),
        "открытый dir-handle должен блокировать rename"
    );
    drop(state);
    let _ = std::fs::remove_dir_all(&directory);
    let _ = std::fs::remove_dir_all(&target);
}

#[test]
fn intermediate_ancestor_rename_blocked_while_core_runs() {
    let base = test_root().join(format!(
        "harnessport-win-chain-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("время")
            .as_nanos()
    ));
    let state_dir = base.join("state");
    let state = harnessport_core::api::CoreState::new(&state_dir).expect("state");
    let renamed = base.with_extension("moved");
    assert!(
        std::fs::rename(&base, &renamed).is_err(),
        "handle предка должен блокировать rename"
    );
    drop(state);
    let _ = std::fs::remove_dir_all(&base);
    let _ = std::fs::remove_dir_all(&renamed);
}

#[test]
fn insecure_state_dacl_is_rejected_before_registry_exists() {
    let directory = test_root().join(format!(
        "harnessport-win-dacl-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("время")
            .as_nanos()
    ));
    // Обычный каталог: DACL не protected owner-only.
    std::fs::create_dir_all(&directory).expect("tmp");
    let error = harnessport_core::api::CoreState::new(&directory)
        .expect_err("небезопасный DACL должен быть отвергнут");
    assert!(!error.message.is_empty());
    assert!(
        !directory.join("registry.sqlite").exists(),
        "SQLite не должен создаваться до проверки DACL"
    );
    let _ = std::fs::remove_dir_all(&directory);
}

#[cfg(windows)]
#[test]
fn insecure_rollback_journal_is_rejected_before_open() {
    let directory = test_root().join(format!(
        "harnessport-win-journal-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("время")
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&directory);
    harnessport_core::win_acl::ensure_secure_dir(&directory).expect("secure dir");
    let journal = directory.join("registry.sqlite-journal");
    std::fs::write(&journal, b"x").expect("journal");
    let status = std::process::Command::new("icacls")
        .arg(&journal)
        .args(["/grant", "*S-1-1-0:F"])
        .status()
        .expect("icacls");
    assert!(status.success(), "icacls не удался");
    let error = harnessport_core::api::CoreState::new(&directory)
        .expect_err("небезопасный rollback journal должен отклоняться");
    assert!(
        !directory.join("api-token").exists(),
        "preflight не должен создавать token"
    );
    assert!(
        error.message.contains("journal"),
        "ожидалась ошибка journal: {error}"
    );
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn ancestor_write_ace_for_authenticated_users_is_rejected() {
    let parent = test_root().join(format!(
        "harnessport-win-unsafe-parent-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("время")
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&parent);
    std::fs::create_dir_all(&parent).expect("parent");
    let status = std::process::Command::new("icacls")
        .arg(&parent)
        .args(["/grant", "*S-1-5-11:(OI)(CI)(M)"])
        .status()
        .expect("icacls");
    assert!(status.success(), "icacls");
    let error = harnessport_core::api::CoreState::new(&parent.join("state"))
        .expect_err("write-ACE Authenticated Users должен отклоняться");
    assert!(
        error.message.contains("write-ACE"),
        "ожидалась ошибка write-ACE: {error}"
    );
    let _ = std::fs::remove_dir_all(&parent);
}
