//! Windows: CoreAuth намеренно fail-closed (ACL ещё не реализован).
//!
//! Тест проверяет наблюдаемое поведение: `CoreState::new` возвращает ошибку,
//! токен и база не создаются. ACL не обходим.

#![cfg(windows)]

#[test]
fn core_state_fails_closed_and_creates_no_files() {
    let directory = std::env::temp_dir().join(format!(
        "harnessport-win-fail-closed-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("время")
            .as_nanos()
    ));
    std::fs::create_dir_all(&directory).expect("tmp");
    let error = harnessport_core::api::CoreState::new(&directory)
        .expect_err("Windows CoreAuth обязан вернуть ошибку");
    assert!(
        error.message.to_lowercase().contains("acl")
            || error.message.to_lowercase().contains("windows")
            || error.message.to_lowercase().contains("права"),
        "ожидалась fail-closed ошибка: {error:?}"
    );
    assert!(!directory.join("api-token").exists(), "токен не создан");
    assert!(
        !directory.join("registry.sqlite").exists(),
        "registry.sqlite не создан"
    );
    let _ = std::fs::remove_dir_all(&directory);
}
