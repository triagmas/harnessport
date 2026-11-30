//! Реестр метаданных: адреса, состояния, курсоры — без содержимого диалогов (R1.6).

use harnessport_protocol::identity::{
    EngineInstallationRef, EnvironmentDescriptor, EnvironmentId, EnvironmentKind, EnvironmentState,
    HostOs, SessionRef,
};
use harnessport_protocol::task::TaskRef;
use harnessport_registry::Registry;

fn environment(id: &str) -> EnvironmentDescriptor {
    EnvironmentDescriptor {
        id: EnvironmentId::new(id).expect("id"),
        host_os: HostOs::Linux,
        kind: EnvironmentKind::WslDistro,
        locator: format!("wsl://{id}"),
        state: EnvironmentState::Online,
    }
}

fn session(environment_id: &str, native: &str) -> SessionRef {
    SessionRef {
        installation: EngineInstallationRef {
            environment_id: EnvironmentId::new(environment_id).expect("id"),
            engine_id: "pi".to_string(),
            installation_id: "install-1".to_string(),
        },
        native_session_id: native.to_string(),
        project_id: None,
    }
}

#[test]
fn registers_environment_and_lists_it() {
    let registry = Registry::in_memory().expect("реестр");
    registry
        .upsert_environment(&environment("env-a"))
        .expect("вставка");
    let environments = registry.list_environments().expect("список");
    assert_eq!(environments.len(), 1);
    assert_eq!(environments[0].id.as_str(), "env-a");
    assert_eq!(environments[0].host_os, HostOs::Linux);
}

#[test]
fn same_native_id_in_two_environments_stays_two_sessions() {
    let registry = Registry::in_memory().expect("реестр");
    registry
        .upsert_environment(&environment("env-a"))
        .expect("a");
    registry
        .upsert_environment(&environment("env-b"))
        .expect("b");
    registry
        .upsert_session(&session("env-a", "s1"), "discovered")
        .expect("сессия a");
    registry
        .upsert_session(&session("env-b", "s1"), "discovered")
        .expect("сессия b");

    let sessions = registry.list_sessions().expect("список");
    assert_eq!(sessions.len(), 2, "одинаковый native id не склеивается");
    let keys: Vec<String> = sessions.iter().map(|item| item.identity_key()).collect();
    assert_ne!(keys[0], keys[1]);
}

#[test]
fn upsert_updates_state_without_duplicates() {
    let registry = Registry::in_memory().expect("реестр");
    registry
        .upsert_environment(&environment("env-a"))
        .expect("окружение");
    let address = session("env-a", "s1");
    registry
        .upsert_session(&address, "discovered")
        .expect("первая");
    registry
        .upsert_session(&address, "attached")
        .expect("вторая");

    let sessions = registry.list_sessions().expect("список");
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].state, "attached");
}

#[test]
fn registry_has_no_conversation_content_columns() {
    let registry = Registry::in_memory().expect("реестр");
    let tables = registry.table_names().expect("таблицы");
    for expected in [
        "environments",
        "installations",
        "sessions",
        "tasks",
        "event_cursors",
    ] {
        assert!(
            tables.iter().any(|name| name == expected),
            "нет таблицы {expected}"
        );
    }
    // Каждая таблица описывает адреса/состояния, но не тексты сообщений.
    for table in tables {
        let columns = registry.columns(&table).expect("колонки");
        for forbidden in [
            "message",
            "messages",
            "content",
            "text",
            "history",
            "transcript",
            "token",
            "secret",
        ] {
            assert!(
                !columns.iter().any(|column| column == forbidden),
                "таблица {table} содержит колонку {forbidden}"
            );
        }
    }
}

#[test]
fn cursor_is_persisted_and_reloaded() {
    let directory = tempdir();
    let path = directory.join("registry.sqlite");
    {
        let registry = Registry::open(&path).expect("реестр");
        registry.save_cursor("core", 42).expect("курсор");
        assert_eq!(registry.load_cursor("core").expect("чтение"), 42);
    }
    {
        let registry = Registry::open(&path).expect("переоткрытие");
        assert_eq!(
            registry
                .load_cursor("core")
                .expect("чтение после перезапуска"),
            42
        );
        assert_eq!(registry.load_cursor("missing").expect("новый поток"), 0);
    }
    std::fs::remove_dir_all(&directory).expect("очистка");
}

#[test]
fn task_request_id_is_unique() {
    let registry = Registry::in_memory().expect("реестр");
    registry
        .upsert_environment(&environment("env-a"))
        .expect("окружение");
    let address = session("env-a", "s1");
    registry
        .upsert_session(&address, "discovered")
        .expect("сессия");
    let first = TaskRef::new("task-1", "request-1", address.clone());
    registry.upsert_task(&first, "running").expect("задача");
    assert_eq!(
        registry.task_by_request("request-1").expect("поиск"),
        Some("task-1".to_string())
    );
    assert_eq!(
        registry.task_state("task-1").expect("состояние"),
        Some("running".to_string())
    );

    // Другая задача с тем же requestId отклоняется уникальным индексом.
    let duplicate = TaskRef::new("task-2", "request-1", address);
    assert!(registry.upsert_task(&duplicate, "running").is_err());
}

fn tempdir() -> std::path::PathBuf {
    let base = std::env::temp_dir().join(format!(
        "harnessport-registry-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("время")
            .as_nanos()
    ));
    std::fs::create_dir_all(&base).expect("tmp");
    base
}

#[test]
fn request_claim_is_scoped_by_environment_and_installation() {
    let registry = Registry::in_memory().expect("реестр");
    assert!(
        registry
            .claim_request("env-a", "install-1", "request-1")
            .expect("первый")
    );
    assert!(
        !registry
            .claim_request("env-a", "install-1", "request-1")
            .expect("повтор"),
        "повтор в той же области отклонён"
    );
    assert!(
        registry
            .claim_request("env-b", "install-1", "request-1")
            .expect("другая среда"),
        "та же строка в другой среде — другой запрос"
    );
    assert!(
        registry
            .claim_request("env-a", "install-2", "request-1")
            .expect("другая установка"),
        "та же строка в другой установке — другой запрос"
    );
}

#[test]
fn request_claim_survives_restart() {
    let directory = tempdir();
    let path = directory.join("registry.sqlite");
    {
        let registry = Registry::open(&path).expect("реестр");
        assert!(
            registry
                .claim_request("env-a", "install-1", "request-9")
                .expect("первый")
        );
    }
    {
        let registry = Registry::open(&path).expect("переоткрытие");
        assert!(
            !registry
                .claim_request("env-a", "install-1", "request-9")
                .expect("повтор после рестарта"),
            "запрос должен помниться после перезапуска"
        );
        assert!(
            registry
                .has_request("env-a", "install-1", "request-9")
                .expect("поиск")
        );
    }
    std::fs::remove_dir_all(&directory).expect("очистка");
}

#[test]
fn incompatible_schema_version_fails_closed() {
    let directory = tempdir();
    let path = directory.join("registry.sqlite");
    {
        let registry = Registry::open(&path).expect("реестр");
        registry
            .claim_request("env-a", "install-1", "request-1")
            .expect("запись");
    }
    // Имитируем БД от более нового Core.
    {
        let connection = rusqlite::Connection::open(&path).expect("conn");
        connection
            .execute_batch("PRAGMA user_version = 99;")
            .expect("версия");
    }
    let error = Registry::open(&path).expect_err("несовместимая версия");
    assert!(matches!(
        error,
        harnessport_registry::RegistryError::Incompatible { found: 99 }
    ));

    // БД не тронута: данные и версия на месте.
    let connection = rusqlite::Connection::open(&path).expect("conn");
    let version: i64 = connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .expect("версия");
    assert_eq!(version, 99, "версия не перезаписана");
    let count: i64 = connection
        .query_row("SELECT COUNT(*) FROM request_ledger", [], |row| row.get(0))
        .expect("счётчик");
    assert_eq!(count, 1, "данные не удалены");
    std::fs::remove_dir_all(&directory).expect("очистка");
}
