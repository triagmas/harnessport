//! Windows: state dir и token создаются с owner-only protected DACL.

#![cfg(windows)]

#[test]
fn secure_core_state_creates_owner_only_token() {
    let directory = std::env::temp_dir().join(format!(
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
    let directory = std::env::temp_dir().join(format!(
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
    let directory = std::env::temp_dir().join(format!(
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
    let base = std::env::temp_dir().join(format!(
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
    let directory = std::env::temp_dir().join(format!(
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
