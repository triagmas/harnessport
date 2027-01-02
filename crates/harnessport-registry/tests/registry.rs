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
    cleanup(&directory);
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
        registry
            .task_by_request("env-a", "install-1", "pi", "request-1")
            .expect("поиск"),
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

/// Windows: SQLite/WAL могут держать файлы после join — удаление с ретраями.
fn cleanup(directory: &std::path::Path) {
    for _ in 0..20 {
        match std::fs::remove_dir_all(directory) {
            Ok(()) => return,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(50)),
        }
    }
}

fn tempdir() -> std::path::PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    loop {
        let base = std::env::temp_dir().join(format!(
            "harnessport-registry-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("время")
                .as_nanos(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        match std::fs::create_dir(&base) {
            Ok(()) => return base,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => panic!("tmp: {error}"),
        }
    }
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
    cleanup(&directory);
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
    drop(connection);
    cleanup(&directory);
}

#[test]
fn task_request_id_is_scoped_by_session_installation() {
    // Два движка могут независимо принять одинаковый requestId.
    let registry = Registry::in_memory().expect("реестр");
    registry
        .upsert_environment(&environment("env-a"))
        .expect("окружение");
    let first = session_with("env-a", "install-1", "native-1");
    let second = session_with("env-a", "install-2", "native-1");
    registry
        .upsert_session(&first, "running")
        .expect("сессия 1");
    registry
        .upsert_session(&second, "running")
        .expect("сессия 2");

    registry
        .upsert_task(&task_for(&first, "task-1", "request-1"), "new")
        .expect("задача 1");
    registry
        .upsert_task(&task_for(&second, "task-2", "request-1"), "new")
        .expect("та же строка в другой установке — отдельная задача");

    // А в рамках одной сессии requestId по-прежнему уникален.
    let error = registry
        .upsert_task(&task_for(&first, "task-3", "request-1"), "new")
        .expect_err("дубль requestId в той же установке");
    assert!(matches!(
        error,
        harnessport_registry::RegistryError::Sqlite(_)
    ));
}

#[test]
fn upsert_session_updates_project_id() {
    let registry = Registry::in_memory().expect("реестр");
    registry
        .upsert_environment(&environment("env-a"))
        .expect("окружение");
    let mut session = session_with("env-a", "install-1", "native-1");
    registry
        .upsert_session(&session, "running")
        .expect("без проекта");
    session.project_id = Some("project-42".to_string());
    registry
        .upsert_session(&session, "running")
        .expect("проект обнаружен позже");
    let stored = registry
        .list_sessions()
        .expect("список")
        .into_iter()
        .find(|item| item.session.identity_key() == session.identity_key())
        .expect("сессия");
    assert_eq!(
        stored.session.project_id.as_deref(),
        Some("project-42"),
        "project_id должен обновляться, а не теряться"
    );
}

#[test]
fn bogus_schema_with_current_version_is_rejected() {
    let directory = tempdir();
    let path = directory.join("registry.sqlite");
    {
        // Таблица tasks с чужими колонками и user_version текущей схемы.
        let connection = rusqlite::Connection::open(&path).expect("conn");
        connection
            .execute_batch(
                "CREATE TABLE sessions (identity TEXT PRIMARY KEY);
                 CREATE TABLE tasks (wrong TEXT);
                 CREATE TABLE event_cursors (stream_id TEXT PRIMARY KEY);
                 CREATE TABLE request_ledger (environment_id TEXT);
                 PRAGMA user_version = 7;",
            )
            .expect("схема");
    }
    let error = Registry::open(&path).expect_err("повреждённая схема");
    assert!(matches!(
        error,
        harnessport_registry::RegistryError::SchemaInvalid(_)
    ));
    cleanup(&directory);
}

fn session_with(environment: &str, installation: &str, native: &str) -> SessionRef {
    SessionRef {
        installation: EngineInstallationRef {
            environment_id: EnvironmentId::new(environment).expect("id"),
            engine_id: "dsh".to_string(),
            installation_id: installation.to_string(),
        },
        native_session_id: native.to_string(),
        project_id: None,
    }
}

fn task_for(session: &SessionRef, task_id: &str, request_id: &str) -> TaskRef {
    TaskRef {
        task_id: task_id.to_string(),
        request_id: request_id.to_string(),
        session_ref: session.clone(),
    }
}

#[test]
fn same_request_id_within_one_installation_conflicts() {
    // Область уникальности — environment+installation, а не сессия:
    // две нативные сессии одной установки не могут принять один requestId.
    let registry = Registry::in_memory().expect("реестр");
    registry
        .upsert_environment(&environment("env-a"))
        .expect("окружение");
    let first = session_with("env-a", "install-1", "native-1");
    let second = session_with("env-a", "install-1", "native-2");
    registry.upsert_session(&first, "running").expect("s1");
    registry.upsert_session(&second, "running").expect("s2");
    registry
        .upsert_task(&task_for(&first, "task-1", "request-1"), "new")
        .expect("t1");
    let error = registry
        .upsert_task(&task_for(&second, "task-2", "request-1"), "new")
        .expect_err("та же установка — конфликт");
    assert!(matches!(
        error,
        harnessport_registry::RegistryError::Sqlite(_)
    ));
}

/// Создаёт базу со схемой v2 (tasks UNIQUE по session_key) и двумя сессиями.
fn v2_database(path: &std::path::Path) {
    let connection = rusqlite::Connection::open(path).expect("conn");
    connection
        .execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE environments (
                 id TEXT PRIMARY KEY, host_os TEXT NOT NULL, kind TEXT NOT NULL,
                 locator TEXT NOT NULL, state TEXT NOT NULL,
                 updated_at TEXT NOT NULL DEFAULT (datetime('now')));
             CREATE TABLE sessions (
                 identity TEXT PRIMARY KEY,
                 environment_id TEXT NOT NULL REFERENCES environments(id) ON DELETE CASCADE,
                 engine_id TEXT NOT NULL, installation_id TEXT NOT NULL,
                 native_session_id TEXT NOT NULL, project_id TEXT,
                 state TEXT NOT NULL,
                 updated_at TEXT NOT NULL DEFAULT (datetime('now')));
             CREATE TABLE tasks (
                 task_id TEXT PRIMARY KEY, request_id TEXT NOT NULL,
                 session_key TEXT NOT NULL REFERENCES sessions(identity) ON DELETE CASCADE,
                 state TEXT NOT NULL,
                 updated_at TEXT NOT NULL DEFAULT (datetime('now')),
                 UNIQUE (session_key, request_id));
             CREATE TABLE event_cursors (
                 stream_id TEXT PRIMARY KEY, cursor INTEGER NOT NULL,
                 updated_at TEXT NOT NULL DEFAULT (datetime('now')));
             CREATE TABLE request_ledger (
                 environment_id TEXT NOT NULL, installation_id TEXT NOT NULL,
                 request_id TEXT NOT NULL,
                 created_at TEXT NOT NULL DEFAULT (datetime('now')),
                 PRIMARY KEY (environment_id, installation_id, request_id));
             INSERT INTO environments (id, host_os, kind, locator, state)
                 VALUES ('env-a', 'linux', 'wsl-distro', 'wsl://a', 'online');
             INSERT INTO sessions (identity, environment_id, engine_id, installation_id,
                                   native_session_id, project_id, state)
                 VALUES ('s1', 'env-a', 'dsh', 'install-1', 'native-1', NULL, 'running'),
                        ('s2', 'env-a', 'dsh', 'install-1', 'native-2', NULL, 'running');
             PRAGMA user_version = 2;",
        )
        .expect("схема v2");
}

#[test]
fn v2_migration_without_conflicts_keeps_all_tasks() {
    let directory = tempdir();
    let path = directory.join("registry.sqlite");
    v2_database(&path);
    {
        let connection = rusqlite::Connection::open(&path).expect("conn");
        connection
            .execute_batch(
                "INSERT INTO tasks (task_id, request_id, session_key, state)
                     VALUES ('task-1', 'request-1', 's1', 'new'),
                            ('task-2', 'request-2', 's2', 'done');",
            )
            .expect("данные v2");
    }
    let registry = Registry::open(&path).expect("миграция без конфликтов");
    assert_eq!(registry.schema_version().expect("версия"), 8);
    let connection = rusqlite::Connection::open(&path).expect("conn");
    let count: i64 = connection
        .query_row("SELECT COUNT(*) FROM tasks", [], |row| row.get(0))
        .expect("счёт");
    assert_eq!(count, 2, "обе задачи сохранены");
    let environment: String = connection
        .query_row(
            "SELECT environment_id FROM tasks WHERE task_id = 'task-1'",
            [],
            |row| row.get(0),
        )
        .expect("область проставлена");
    assert_eq!(environment, "env-a");
    drop(connection);
    drop(registry);
    cleanup(&directory);
}

#[test]
fn v2_migration_with_conflicts_refuses_and_keeps_data() {
    let directory = tempdir();
    let path = directory.join("registry.sqlite");
    v2_database(&path);
    {
        let connection = rusqlite::Connection::open(&path).expect("conn");
        // v2 допускала это: разные сессии одной установки, один requestId.
        connection
            .execute_batch(
                "INSERT INTO tasks (task_id, request_id, session_key, state)
                     VALUES ('task-1', 'request-1', 's1', 'new'),
                            ('task-2', 'request-1', 's2', 'new');",
            )
            .expect("конфликтующие данные v2");
    }
    let error = Registry::open(&path).expect_err("конфликт должен остановить миграцию");
    assert!(matches!(
        error,
        harnessport_registry::RegistryError::SchemaInvalid(_)
    ));
    // Данные и версия не тронуты: откат до записи.
    let connection = rusqlite::Connection::open(&path).expect("conn");
    let version: i64 = connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .expect("версия");
    assert_eq!(version, 2, "версия схемы не поднята");
    let count: i64 = connection
        .query_row("SELECT COUNT(*) FROM tasks", [], |row| row.get(0))
        .expect("счёт");
    assert_eq!(count, 2, "обе задачи на месте");
    let columns: Vec<String> = connection
        .prepare("PRAGMA table_info(tasks)")
        .expect("pragma")
        .query_map([], |row| row.get(1))
        .expect("колонки")
        .collect::<Result<_, _>>()
        .expect("чтение");
    assert!(
        !columns.iter().any(|column| column == "environment_id"),
        "таблица tasks не пересобрана"
    );
    drop(connection);
    cleanup(&directory);
}

#[test]
fn v2_migration_refuses_orphan_tasks_without_losing_them() {
    let directory = tempdir();
    let path = directory.join("registry.sqlite");
    v2_database(&path);
    {
        let connection = rusqlite::Connection::open(&path).expect("conn");
        // Orphan: session_key без строки в sessions (нарушена ссылочность,
        // FK в старой базе мог не действовать).
        connection
            .execute_batch(
                "PRAGMA foreign_keys = OFF;
                 INSERT INTO tasks (task_id, request_id, session_key, state)
                     VALUES ('task-1', 'request-1', 's1', 'new'),
                            ('task-orphan', 'request-2', 'missing', 'new');",
            )
            .expect("orphan-данные");
    }
    let error = Registry::open(&path).expect_err("orphan не должен теряться");
    assert!(matches!(
        error,
        harnessport_registry::RegistryError::SchemaInvalid(_)
    ));
    let connection = rusqlite::Connection::open(&path).expect("conn");
    let version: i64 = connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .expect("версия");
    assert_eq!(version, 2, "миграция откатилась");
    let count: i64 = connection
        .query_row("SELECT COUNT(*) FROM tasks", [], |row| row.get(0))
        .expect("счёт");
    assert_eq!(count, 2, "обе задачи, включая orphan, на месте");
    drop(connection);
    cleanup(&directory);
}

#[test]
fn task_lookup_is_scoped_by_installation() {
    // Один requestId правомерен в двух установках: поиск обязан вернуть
    // задачу именно запрошенной установки, а не произвольную.
    let registry = Registry::in_memory().expect("реестр");
    registry
        .upsert_environment(&environment("env-a"))
        .expect("окружение");
    let first = session_with("env-a", "install-1", "native-1");
    let second = session_with("env-a", "install-2", "native-1");
    registry.upsert_session(&first, "running").expect("s1");
    registry.upsert_session(&second, "running").expect("s2");
    registry
        .upsert_task(&task_for(&first, "task-1", "request-1"), "new")
        .expect("t1");
    registry
        .upsert_task(&task_for(&second, "task-2", "request-1"), "new")
        .expect("t2");
    assert_eq!(
        registry
            .task_by_request("env-a", "install-1", "dsh", "request-1")
            .expect("lookup 1"),
        Some("task-1".to_string())
    );
    assert_eq!(
        registry
            .task_by_request("env-a", "install-2", "dsh", "request-1")
            .expect("lookup 2"),
        Some("task-2".to_string())
    );
    assert_eq!(
        registry
            .task_by_request("env-a", "install-3", "dsh", "request-1")
            .expect("lookup 3"),
        None
    );
}

#[test]
fn v3_ledger_migration_keeps_rows_and_adds_engine() {
    let directory = tempdir();
    let path = directory.join("registry.sqlite");
    v2_database(&path);
    {
        let connection = rusqlite::Connection::open(&path).expect("conn");
        connection
            .execute_batch(
                "PRAGMA user_version = 3;
                 DROP TABLE request_ledger;
                 CREATE TABLE request_ledger (
                     environment_id TEXT NOT NULL,
                     installation_id TEXT NOT NULL,
                     request_id TEXT NOT NULL,
                     created_at TEXT NOT NULL DEFAULT (datetime('now')),
                     PRIMARY KEY (environment_id, installation_id, request_id));
                 INSERT INTO request_ledger (environment_id, installation_id, request_id)
                     VALUES ('env-a', 'install-1', 'request-old');",
            )
            .expect("v3 ledger");
        // tasks уже в форме v3, чтобы не мешать миграции задач.
        connection
            .execute_batch(
                "DROP TABLE tasks;
                 CREATE TABLE tasks (
                     task_id TEXT PRIMARY KEY, request_id TEXT NOT NULL,
                     environment_id TEXT NOT NULL, installation_id TEXT NOT NULL,
                     session_key TEXT NOT NULL REFERENCES sessions(identity),
                     state TEXT NOT NULL,
                     updated_at TEXT NOT NULL DEFAULT (datetime('now')),
                     UNIQUE (environment_id, installation_id, request_id));",
            )
            .expect("tasks v3");
    }
    let registry = Registry::open(&path).expect("миграция v3→v4");
    assert_eq!(registry.schema_version().expect("версия"), 8);
    // Legacy-бронь остаётся wildcard: движок неизвестен, повтор блокируется.
    assert!(
        !registry
            .claim_request_scoped("env-a", "install-1", "", "request-old")
            .expect("бронь без движка")
    );
    assert!(
        !registry
            .claim_request_scoped("env-a", "install-1", "dsh", "request-old")
            .expect("legacy: повтор dsh блокируется")
    );
    drop(registry);
    cleanup(&directory);
}

#[test]
fn legacy_claim_without_engine_blocks_every_engine() {
    // Если однозначно восстановить движок нельзя, legacy-бронь (engine='')
    // остаётся wildcard: at-most-once важнее возможной ложной дедупликации.
    let directory = tempdir();
    let path = directory.join("registry.sqlite");
    let registry = Registry::open(&path).expect("схема v4");
    drop(registry);
    {
        let connection = rusqlite::Connection::open(&path).expect("conn");
        connection
            .execute(
                "INSERT INTO request_ledger
                     (environment_id, installation_id, engine_id, request_id)
                 VALUES ('env-a', 'install-1', '', 'request-legacy')",
                [],
            )
            .expect("legacy row");
    }
    let registry = Registry::open(&path).expect("повторное открытие");
    assert!(
        !registry
            .claim_request_scoped("env-a", "install-1", "dsh", "request-legacy")
            .expect("dsh заблокирован legacy-бронью")
    );
    assert!(
        !registry
            .claim_request_scoped("env-a", "install-1", "pi", "request-legacy")
            .expect("pi заблокирован legacy-бронью")
    );
    assert!(
        registry
            .claim_request_scoped("env-a", "install-1", "dsh", "request-new")
            .expect("новый requestId бронируется")
    );
    drop(registry);
    cleanup(&directory);
}

#[test]
fn v3_migration_ambiguous_engines_keep_wildcard() {
    // Ревью #11: при двух движках (pi и dsh) у одной установки нельзя
    // присваивать legacy-брони произвольный engine — иначе повтор для второго
    // движка прошёл бы. Бронь обязана остаться wildcard и блокировать оба.
    let directory = tempdir();
    let path = directory.join("registry.sqlite");
    v2_database(&path);
    {
        let connection = rusqlite::Connection::open(&path).expect("conn");
        connection
            .execute_batch(
                "PRAGMA user_version = 3;
                 INSERT INTO sessions (identity, environment_id, engine_id, installation_id,
                                       native_session_id, state)
                     VALUES ('s3', 'env-a', 'pi', 'install-1', 'native-3', 'running');
                 DROP TABLE request_ledger;
                 CREATE TABLE request_ledger (
                     environment_id TEXT NOT NULL,
                     installation_id TEXT NOT NULL,
                     request_id TEXT NOT NULL,
                     created_at TEXT NOT NULL DEFAULT (datetime('now')),
                     PRIMARY KEY (environment_id, installation_id, request_id));
                 INSERT INTO request_ledger (environment_id, installation_id, request_id)
                     VALUES ('env-a', 'install-1', 'request-old');
                 DROP TABLE tasks;
                 CREATE TABLE tasks (
                     task_id TEXT PRIMARY KEY, request_id TEXT NOT NULL,
                     environment_id TEXT NOT NULL, installation_id TEXT NOT NULL,
                     session_key TEXT NOT NULL REFERENCES sessions(identity),
                     state TEXT NOT NULL,
                     updated_at TEXT NOT NULL DEFAULT (datetime('now')),
                     UNIQUE (environment_id, installation_id, request_id));",
            )
            .expect("v3 с двумя движками");
    }
    let registry = Registry::open(&path).expect("миграция v3→v4");
    assert!(
        !registry
            .claim_request_scoped("env-a", "install-1", "dsh", "request-old")
            .expect("dsh"),
        "повтор dsh должен блокироваться"
    );
    assert!(
        !registry
            .claim_request_scoped("env-a", "install-1", "pi", "request-old")
            .expect("pi"),
        "повтор pi должен блокироваться"
    );
    drop(registry);
    cleanup(&directory);
}

#[test]
fn tasks_of_two_engines_do_not_conflict() {
    // Pi и DSH с одинаковыми installation_id/requestId — разные задачи.
    let registry = Registry::in_memory().expect("реестр");
    registry
        .upsert_environment(&environment("env-a"))
        .expect("окружение");
    let pi = session("env-a", "native-pi");
    let dsh = session_with("env-a", "install-1", "native-dsh");
    registry.upsert_session(&pi, "running").expect("pi");
    registry.upsert_session(&dsh, "running").expect("dsh");
    registry
        .upsert_task(&task_for(&pi, "task-pi", "request-1"), "new")
        .expect("task pi");
    registry
        .upsert_task(&task_for(&dsh, "task-dsh", "request-1"), "new")
        .expect("task dsh");
    assert_eq!(
        registry
            .task_by_request("env-a", "install-1", "pi", "request-1")
            .expect("pi lookup"),
        Some("task-pi".to_string())
    );
    assert_eq!(
        registry
            .task_by_request("env-a", "install-1", "dsh", "request-1")
            .expect("dsh lookup"),
        Some("task-dsh".to_string())
    );
}

#[test]
fn v4_tasks_migration_adds_engine() {
    let directory = tempdir();
    let path = directory.join("registry.sqlite");
    v2_database(&path);
    {
        let connection = rusqlite::Connection::open(&path).expect("conn");
        connection
            .execute_batch(
                "PRAGMA user_version = 4;
                 DROP TABLE request_ledger;
                 CREATE TABLE request_ledger (
                     environment_id TEXT NOT NULL,
                     installation_id TEXT NOT NULL,
                     engine_id TEXT NOT NULL DEFAULT '',
                     request_id TEXT NOT NULL,
                     created_at TEXT NOT NULL DEFAULT (datetime('now')),
                     PRIMARY KEY (environment_id, installation_id, engine_id, request_id));
                 DROP TABLE tasks;
                 CREATE TABLE tasks (
                     task_id TEXT PRIMARY KEY, request_id TEXT NOT NULL,
                     environment_id TEXT NOT NULL, installation_id TEXT NOT NULL,
                     session_key TEXT NOT NULL REFERENCES sessions(identity),
                     state TEXT NOT NULL,
                     updated_at TEXT NOT NULL DEFAULT (datetime('now')),
                     UNIQUE (environment_id, installation_id, request_id));
                 INSERT INTO tasks (task_id, request_id, environment_id, installation_id,
                                    session_key, state)
                     VALUES ('task-1', 'request-1', 'env-a', 'install-1', 's1', 'new');",
            )
            .expect("v4 tasks");
    }
    let registry = Registry::open(&path).expect("миграция v4→v5");
    assert_eq!(registry.schema_version().expect("версия"), 8);
    assert_eq!(
        registry
            .task_by_request("env-a", "install-1", "dsh", "request-1")
            .expect("lookup"),
        Some("task-1".to_string()),
        "engine задачи восстановлен из sessions"
    );
    drop(registry);
    cleanup(&directory);
}

#[test]
fn pending_claim_allows_retry_until_dispatch() {
    let registry = Registry::in_memory().expect("реестр");
    let token = "owner-a";
    assert!(
        registry
            .claim_send_scoped("env-a", "install-1", "dsh", "request-pending", token, 60)
            .expect("pending")
    );
    // Живая бронь другого владельца не отдаётся: иначе два Core отправят дважды.
    assert!(
        !registry
            .claim_send_scoped(
                "env-a",
                "install-1",
                "dsh",
                "request-pending",
                "owner-b",
                60
            )
            .expect("owner-b")
    );
    // Тот же владелец возобновляет бронь.
    assert!(
        registry
            .claim_send_scoped("env-a", "install-1", "dsh", "request-pending", token, 60)
            .expect("owner-a повтор")
    );
    // После dispatched повтор запрещён всем.
    assert!(
        registry
            .mark_dispatched_scoped("env-a", "install-1", "dsh", "request-pending", token)
            .expect("mark")
    );
    assert!(
        !registry
            .claim_send_scoped("env-a", "install-1", "dsh", "request-pending", token, 60)
            .expect("dispatched")
    );
    // Legacy/HTTP-бронь сразу dispatched.
    assert!(
        registry
            .claim_send_scoped("env-a", "install-1", "dsh", "request-http", token, 60)
            .expect("новая")
    );
    assert!(
        !registry
            .claim_request_scoped("env-a", "install-1", "dsh", "request-http")
            .expect("HTTP-бронь блокирует")
    );
}

#[test]
fn expired_lease_takeover_fences_old_owner() {
    let registry = Registry::in_memory().expect("реестр");
    assert!(
        registry
            .claim_send_scoped("env-a", "install-1", "dsh", "request-lease", "owner-a", 0)
            .expect("owner-a")
    );
    // lease=0 уже истёк: новый владелец забирает бронь.
    assert!(
        registry
            .claim_send_scoped("env-a", "install-1", "dsh", "request-lease", "owner-b", 0)
            .expect("owner-b takeover")
    );
    // Старый владелец больше не может пометить dispatched — отправки не будет.
    assert!(
        !registry
            .mark_dispatched_scoped("env-a", "install-1", "dsh", "request-lease", "owner-a")
            .expect("fenced")
    );
    assert!(
        registry
            .mark_dispatched_scoped("env-a", "install-1", "dsh", "request-lease", "owner-b")
            .expect("owner-b mark")
    );
}

#[test]
fn concurrent_openers_do_not_rerun_migrations() {
    // Четыре потока открывают одну БД: версия читается под write-lock, шаг
    // миграции не повторяется (иначе был бы duplicate column / stale v6).
    let directory = tempdir();
    let path = directory.join("registry.sqlite");
    {
        // v6-база без lease-колонок: миграция v6→v7 должна пройти ровно один раз.
        let connection = rusqlite::Connection::open(&path).expect("conn");
        connection
            .execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA journal_mode = DELETE;
                 CREATE TABLE environments (id TEXT PRIMARY KEY, host_os TEXT NOT NULL,
                     kind TEXT NOT NULL, locator TEXT NOT NULL, state TEXT NOT NULL,
                     updated_at TEXT NOT NULL DEFAULT (datetime('now')));
                 CREATE TABLE sessions (identity TEXT PRIMARY KEY, environment_id TEXT NOT NULL,
                     engine_id TEXT NOT NULL, installation_id TEXT NOT NULL,
                     native_session_id TEXT NOT NULL, project_id TEXT, state TEXT NOT NULL,
                     updated_at TEXT NOT NULL DEFAULT (datetime('now')));
                 CREATE TABLE request_ledger (environment_id TEXT NOT NULL,
                     installation_id TEXT NOT NULL, engine_id TEXT NOT NULL DEFAULT '',
                     request_id TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'dispatched',
                     created_at TEXT NOT NULL DEFAULT (datetime('now')),
                     PRIMARY KEY (environment_id, installation_id, engine_id, request_id));
                 CREATE TABLE tasks (task_id TEXT PRIMARY KEY, request_id TEXT NOT NULL,
                     environment_id TEXT NOT NULL, installation_id TEXT NOT NULL,
                     engine_id TEXT NOT NULL, session_key TEXT NOT NULL, state TEXT NOT NULL,
                     updated_at TEXT NOT NULL DEFAULT (datetime('now')),
                     UNIQUE (environment_id, installation_id, engine_id, request_id));
                 CREATE TABLE event_cursors (stream_id TEXT PRIMARY KEY, cursor INTEGER NOT NULL,
                     updated_at TEXT NOT NULL DEFAULT (datetime('now')));
                 PRAGMA user_version = 6;",
            )
            .expect("v6");
    }
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let path = path.clone();
            let barrier = std::sync::Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                Registry::open(&path).map(|registry| registry.schema_version().expect("версия"))
            })
        })
        .collect();
    for handle in handles {
        let version = handle
            .join()
            .expect("поток")
            .expect("открытие не должно падать");
        assert_eq!(version, 8, "все открытия видят актуальную версию");
    }
    cleanup(&directory);
}

#[test]
fn failed_verification_does_not_stamp_version() {
    // Схема不具备 обязательных колонок, но version=7: verify падает, штамп
    // не должен остаться/смениться (проверяем, что база не помечена как валидная).
    let directory = tempdir();
    let path = directory.join("registry.sqlite");
    {
        let connection = rusqlite::Connection::open(&path).expect("conn");
        connection
            .execute_batch(
                "CREATE TABLE sessions (identity TEXT PRIMARY KEY);
                 CREATE TABLE tasks (wrong TEXT);
                 CREATE TABLE event_cursors (stream_id TEXT PRIMARY KEY);
                 CREATE TABLE request_ledger (environment_id TEXT);
                 PRAGMA user_version = 6;",
            )
            .expect("схема");
    }
    let error = Registry::open(&path).expect_err("verify обязан упасть");
    assert!(
        matches!(error, harnessport_registry::RegistryError::SchemaInvalid(_)),
        "ожидалась SchemaInvalid: {error:?}"
    );
    let connection = rusqlite::Connection::open(&path).expect("conn");
    let version: i64 = connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .expect("версия");
    assert_eq!(version, 6, "неудачная проверка не штампует новую версию");
    drop(connection);
    cleanup(&directory);
}

#[test]
fn newer_database_keeps_its_journal_mode() {
    // Fail-closed: версия проверяется до WAL-прагмы, поэтому чужую новую БД
    // Core не переводит в WAL и не меняет.
    let directory = tempdir();
    let path = directory.join("registry.sqlite");
    let expected_mode: String = {
        let connection = rusqlite::Connection::open(&path).expect("conn");
        connection
            .execute_batch(
                "PRAGMA journal_mode = DELETE;
                 CREATE TABLE guard_table (id INTEGER);
                 PRAGMA user_version = 99;",
            )
            .expect("новая БД");
        connection
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .expect("режим")
    };
    assert_ne!(expected_mode, "wal", "до open режим не WAL");
    let error = Registry::open(&path).expect_err("версия новее");
    assert!(matches!(
        error,
        harnessport_registry::RegistryError::Incompatible { found: 99 }
    ));
    let connection = rusqlite::Connection::open(&path).expect("conn");
    let mode: String = connection
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .expect("режим");
    assert_eq!(mode, expected_mode, "отклонение не меняет journal_mode");
    let version: i64 = connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .expect("версия");
    assert_eq!(version, 99);
    drop(connection);
    cleanup(&directory);
}

#[test]
fn wildcard_and_scoped_claims_are_exclusive_in_both_orders() {
    // Детерминированно: кто бронирует первым, тот выигрывает; второй получает
    // false. Порядок не зависит от планировщика.
    let directory = tempdir();
    let path = directory.join("registry.sqlite");
    let http_conn = Registry::open(&path).expect("соединение http");
    let scoped_conn = Registry::open(&path).expect("соединение dsh");

    // Порядок 1: HTTP первым.
    assert!(
        http_conn
            .claim_request_scoped("env-a", "install-1", "", "request-first-http")
            .expect("http"),
        "HTTP-бронь первой"
    );
    assert!(
        !scoped_conn
            .claim_send_scoped(
                "env-a",
                "install-1",
                "dsh",
                "request-first-http",
                "owner",
                60
            )
            .expect("dsh после http"),
        "scoped после HTTP обязан получить отказ"
    );

    // Порядок 2: scoped первым.
    assert!(
        scoped_conn
            .claim_send_scoped(
                "env-a",
                "install-1",
                "dsh",
                "request-first-dsh",
                "owner",
                60
            )
            .expect("dsh"),
        "scoped-бронь первой"
    );
    assert!(
        !http_conn
            .claim_request_scoped("env-a", "install-1", "", "request-first-dsh")
            .expect("http после dsh"),
        "HTTP после scoped обязан получить отказ"
    );

    let connection = rusqlite::Connection::open(&path).expect("conn count");
    for request in ["request-first-http", "request-first-dsh"] {
        let rows: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM request_ledger
                 WHERE environment_id = 'env-a' AND installation_id = 'install-1'
                   AND request_id = ?1",
                rusqlite::params![request],
                |row| row.get(0),
            )
            .expect("count");
        assert_eq!(rows, 1, "{request}: ровно одна строка");
    }
    // Windows не удалит каталог, пока SQLite держит файлы открытыми.
    drop(connection);
    drop(http_conn);
    drop(scoped_conn);
    cleanup(&directory);
}

#[test]
fn wildcard_and_scoped_claims_race_with_real_overlap() {
    // Конкурентный прогон: оба потока стартуют по барьеру, каждый со своим
    // соединением. XOR и ровно одна строка; порядок победителя не утверждается
    // (его покрывает детерминированный тест выше).
    let directory = tempdir();
    let path = directory.join("registry.sqlite");
    Registry::open(&path).expect("инициализация");
    for round in 0..20 {
        let request = format!("request-race-{round}");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let http_path = path.clone();
        let scoped_path = path.clone();
        let http_request = request.clone();
        let scoped_request = request.clone();
        let http_barrier = std::sync::Arc::clone(&barrier);
        let scoped_barrier = std::sync::Arc::clone(&barrier);
        let http = std::thread::spawn(move || {
            let registry = Registry::open(&http_path).expect("conn http");
            http_barrier.wait();
            registry
                .claim_request_scoped("env-a", "install-1", "", &http_request)
                .expect("http")
        });
        let scoped = std::thread::spawn(move || {
            let registry = Registry::open(&scoped_path).expect("conn scoped");
            scoped_barrier.wait();
            registry
                .claim_send_scoped("env-a", "install-1", "dsh", &scoped_request, "owner", 60)
                .expect("scoped")
        });
        let http_won = http.join().expect("http join");
        let scoped_won = scoped.join().expect("scoped join");
        assert!(
            http_won ^ scoped_won,
            "round {round}: ожидался XOR, got http={http_won} scoped={scoped_won}"
        );
        let connection = rusqlite::Connection::open(&path).expect("conn count");
        let rows: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM request_ledger
                 WHERE environment_id = 'env-a' AND installation_id = 'install-1'
                   AND request_id = ?1",
                rusqlite::params![request],
                |row| row.get(0),
            )
            .expect("count");
        assert_eq!(rows, 1, "round {round}: ровно одна строка в ledger");
    }
    cleanup(&directory);
}

#[cfg(windows)]
#[test]
fn existing_wal_database_is_rejected_fail_closed() {
    let directory = std::env::temp_dir().join(format!(
        "harnessport-wal-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("время")
            .as_nanos()
    ));
    std::fs::create_dir_all(&directory).expect("tmp");
    let path = directory.join("wal.sqlite");
    let holder = rusqlite::Connection::open(&path).expect("open");
    holder
        .execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES (1);")
        .expect("schema");
    holder
        .pragma_update(None, "journal_mode", "WAL")
        .expect("wal");
    holder
        .execute_batch("BEGIN; SELECT * FROM t;")
        .expect("read txn");
    let error = harnessport_registry::Registry::open(&path)
        .expect_err("WAL-база под читателем должна быть отклонена");
    assert!(format!("{error}").contains("journal_mode"), "{error}");
    drop(holder);
    let _ = std::fs::remove_dir_all(&directory);
}

#[cfg(windows)]
#[test]
fn idle_wal_database_is_rejected_without_modification() {
    let directory = tempdir();
    let path = directory.join("idle-wal.sqlite");
    {
        let holder = rusqlite::Connection::open(&path).expect("open");
        holder
            .execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES (1);")
            .expect("schema");
        holder
            .pragma_update(None, "journal_mode", "WAL")
            .expect("wal");
    }
    let error = Registry::open(&path).expect_err("idle WAL не переводится");
    assert!(format!("{error}").contains("journal_mode"), "{error}");
    let check = rusqlite::Connection::open(&path).expect("reopen");
    let mode: String = check
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .expect("mode");
    assert_eq!(mode, "wal", "чужой журнал не изменён");
    cleanup(&directory);
}

#[test]
fn r7_request_key_is_scoped_like_durable_ledger_not_per_session() {
    use harnessport_protocol::task::TaskRecord;
    let registry = Registry::in_memory().expect("registry");
    registry
        .upsert_environment(&environment("env-a"))
        .expect("env");
    let first = session("env-a", "native-1");
    let second = session("env-a", "native-2");
    registry.upsert_session(&first, "running").expect("s1");
    registry.upsert_session(&second, "running").expect("s2");
    let key = "env-a|install-1|pi|req-shared";
    let record = |native: &str, task_id: &str| TaskRecord {
        task: TaskRef::new(task_id, "req-shared", session("env-a", native)),
        state: "accepted".to_string(),
        result: None,
        error_code: None,
        error_message: None,
        cancel_requested: false,
        created_at: "now".to_string(),
        updated_at: "now".to_string(),
    };
    assert!(
        registry
            .create_r7_task_atomic(&record("native-1", "t7-first"), key, "fp1", 1, 0)
            .expect("first"),
        "первый requestKey создаётся"
    );
    assert!(
        !registry
            .create_r7_task_atomic(&record("native-2", "t7-second"), key, "fp2", 1, 0)
            .expect("second"),
        "тот же ledger scope+requestId не должен создать вторую Task"
    );
    assert_eq!(
        registry
            .get_r7_task_by_request(key)
            .expect("lookup")
            .expect("task")
            .task
            .task_id,
        "t7-first"
    );
}

#[test]
fn r7_task_metadata_rolls_back_on_statement_error_and_unblocks_retry() {
    use harnessport_protocol::task::TaskRecord;
    let directory = tempdir();
    let path = directory.join("rollback.sqlite");
    let registry = Registry::open(&path).expect("registry");
    registry
        .upsert_environment(&environment("env-a"))
        .expect("env");
    let session = session("env-a", "native-rollback");
    registry
        .upsert_session(&session, "running")
        .expect("session");
    let key = "env-a|install-1|pi|req-rollback";
    let record = TaskRecord {
        task: TaskRef::new("t7-rollback", "req-rollback", session),
        state: "accepted".to_string(),
        result: None,
        error_code: None,
        error_message: None,
        cancel_requested: false,
        created_at: "now".to_string(),
        updated_at: "now".to_string(),
    };
    let external = rusqlite::Connection::open(&path).expect("external");
    external
        .execute_batch(
            "CREATE TRIGGER fail_r7_meta BEFORE INSERT ON r7_task_meta
             BEGIN SELECT RAISE(ABORT, 'injected insert failure'); END;",
        )
        .expect("trigger insert");
    let error = registry
        .create_r7_task_atomic(&record, key, "fp", 1, 0)
        .expect_err("insert failure must surface");
    assert!(format!("{error}").contains("injected"), "{error}");
    assert!(
        registry
            .get_r7_task("t7-rollback")
            .expect("task query")
            .is_none(),
        "частично вставленная task должна откатиться"
    );
    assert!(
        registry
            .get_r7_task_by_request(key)
            .expect("meta query")
            .is_none(),
        "meta-запись должна откатиться"
    );
    external
        .execute_batch("DROP TRIGGER fail_r7_meta;")
        .expect("drop insert trigger");
    assert!(
        registry
            .create_r7_task_atomic(&record, key, "fp", 1, 0)
            .expect("retry after rollback"),
        "после rollback тот же requestKey создаётся без блокировки транзакции"
    );
    external
        .execute_batch(
            "CREATE TRIGGER fail_r7_tasks BEFORE UPDATE ON r7_tasks
             BEGIN SELECT RAISE(ABORT, 'injected update failure'); END;",
        )
        .expect("trigger update");
    let error = registry
        .transition_r7_task(
            "t7-rollback",
            &["accepted"],
            "working",
            None,
            None,
            None,
            false,
        )
        .expect_err("update failure must surface");
    assert!(format!("{error}").contains("injected"), "{error}");
    let after_failure = registry
        .get_r7_task("t7-rollback")
        .expect("query")
        .expect("task");
    assert_eq!(after_failure.state, "accepted", "переход должен откатиться");
    external
        .execute_batch("DROP TRIGGER fail_r7_tasks;")
        .expect("drop update trigger");
    assert!(
        registry
            .transition_r7_task(
                "t7-rollback",
                &["accepted"],
                "working",
                None,
                None,
                None,
                false
            )
            .expect("transition after rollback"),
        "после rollback переход снова проходит"
    );
    assert_eq!(
        registry
            .get_r7_task("t7-rollback")
            .expect("query")
            .expect("task")
            .state,
        "working"
    );
    drop(external);
    drop(registry);
    cleanup(&directory);
}
