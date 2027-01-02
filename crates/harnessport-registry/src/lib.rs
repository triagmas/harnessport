//! Реестр метаданных на SQLite (R1.6).
//!
//! Здесь только адреса и состояния: окружения, установки, ссылки на нативные
//! сессии, задачи и курсоры событий. Нативные диалоги, сообщения, credentials
//! и содержимое истории в реестр не попадают и не дублируются.

use harnessport_protocol::capability::Capability;
use harnessport_protocol::identity::{
    EngineInstallationRef, EnvironmentDescriptor, EnvironmentId, EnvironmentKind, EnvironmentState,
    HostOs, SessionRef,
};
use harnessport_protocol::task::{TaskRecord, TaskRef};
use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;

/// Версия схемы, которую понимает эта сборка.
pub const SCHEMA_VERSION: i64 = 8;

/// Сбой реестра.
#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    /// Версия схемы БД новее, чем понимает Core: миграция запрещена.
    #[error("incompatible schema version: db={found}, supported={SCHEMA_VERSION}")]
    Incompatible {
        /// Версия в файле БД.
        found: i64,
    },
    /// Схема повреждена или не соответствует объявленной версии.
    #[error("invalid schema: {0}")]
    SchemaInvalid(String),
    /// Ошибка SQLite.
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// Некорректные данные в реестре.
    #[error("реестр: {0}")]
    Invalid(String),
}

/// Запись о нативной сессии (адрес + состояние, без истории).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SessionRecord {
    /// Адрес сессии.
    pub session: SessionRef,
    /// Состояние, например `discovered`.
    pub state: String,
}

impl SessionRecord {
    /// Ключ идентичности для БД.
    pub fn identity_key(&self) -> String {
        self.session.identity_key()
    }
}

/// Реестр метаданных.
#[derive(Debug)]
pub struct Registry {
    connection: Connection,
}

/// Прагмы соединения, которые нельзя менять внутри транзакции.
fn registry_prepare(connection: &Connection) -> Result<(), RegistryError> {
    // Core не меняет journal_mode базы: WAL — свойство файла, и его смена
    // изменила бы чужую (в том числе более новую) БД до проверки версии.
    // Режим остаётся таким, каким его создал владелец.
    connection.execute_batch("PRAGMA foreign_keys = ON;")?;
    Ok(())
}

impl Registry {
    /// Открывает (или создаёт) реестр в файле и применяет схему.
    ///
    /// Версия читается под `BEGIN IMMEDIATE`: параллельный opener не увидит
    /// устаревшую версию и не повторит шаг миграции. Проверка схемы идёт до
    /// штампа `user_version` и до COMMIT, поэтому неудачная проверка не
    /// оставляет базу помеченной новой версией.
    pub fn open(path: &Path) -> Result<Self, RegistryError> {
        let connection = Connection::open(path)?;
        // Только чтение версии: не меняем journal_mode у чужой новой БД.
        let precheck: i64 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if precheck > SCHEMA_VERSION {
            return Err(RegistryError::Incompatible { found: precheck });
        }
        // Ждём чужую write-транзакцию вместо мгновенного SQLITE_BUSY.
        connection.busy_timeout(std::time::Duration::from_secs(10))?;
        registry_prepare(&connection)?;
        // Windows: гарантируем DELETE journal (без WAL/SHM) до транзакции.
        // PRAGMA journal_mode не работает внутри транзакции.
        #[cfg(windows)]
        {
            let mode: String = connection.query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
            if mode != "delete" {
                // Чужую БД не переводим: только свежая пустая может быть DELETE.
                let fresh = precheck == 0 && path.metadata().map(|m| m.len()).unwrap_or(1) == 0;
                if !fresh {
                    return Err(RegistryError::SchemaInvalid(format!(
                        "journal_mode={mode}; существующая БД не изменяется"
                    )));
                }
                let _ = connection.execute_batch("PRAGMA journal_mode=DELETE;");
                let mode: String =
                    connection.query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
                if mode != "delete" {
                    return Err(RegistryError::SchemaInvalid(format!(
                        "journal_mode={mode}, требуется delete"
                    )));
                }
            }
        }
        let registry = Self { connection };
        registry.connection.execute_batch("BEGIN IMMEDIATE;")?;
        let opened = (|| -> Result<(), RegistryError> {
            let found: i64 = registry
                .connection
                .query_row("PRAGMA user_version", [], |row| row.get(0))?;
            if found > SCHEMA_VERSION {
                // Fail-closed: не трогаем БД, которую писал более новый Core.
                return Err(RegistryError::Incompatible { found });
            }
            registry.migrate()?;
            if found > 0 && found < SCHEMA_VERSION {
                if found < 4 {
                    registry.migrate_request_ledger_engine()?;
                }
                if found < 5 {
                    registry.rewrite_tasks_with_engine()?;
                }
                if found < 6 {
                    registry.migrate_ledger_status()?;
                }
                if found < 7 {
                    registry.migrate_ledger_lease()?;
                }
            }
            // Сначала проверяем, только потом штампуем версию.
            registry.verify_schema()?;
            registry
                .connection
                .execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION};"))?;
            Ok(())
        })();
        match opened {
            Ok(()) => registry.commit_or_rollback()?,
            Err(error) => {
                let _ = registry.connection.execute_batch("ROLLBACK;");
                return Err(error);
            }
        }
        Ok(registry)
    }

    /// Версия схемы в файле.
    pub fn schema_version(&self) -> Result<i64, RegistryError> {
        Ok(self
            .connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))?)
    }

    /// Открывает реестр в памяти (для тестов).
    pub fn in_memory() -> Result<Self, RegistryError> {
        let connection = Connection::open_in_memory()?;
        let registry = Self { connection };
        registry.migrate()?;
        registry
            .connection
            .execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION};"))?;
        Ok(registry)
    }

    fn migrate(&self) -> Result<(), RegistryError> {
        self.connection.execute_batch(
            r#"
            PRAGMA foreign_keys = ON;

            CREATE TABLE IF NOT EXISTS environments (
                id          TEXT PRIMARY KEY,
                host_os     TEXT NOT NULL,
                kind        TEXT NOT NULL,
                locator     TEXT NOT NULL,
                state       TEXT NOT NULL,
                updated_at  TEXT NOT NULL DEFAULT (datetime('now'))
            );

            CREATE TABLE IF NOT EXISTS installations (
                identity      TEXT PRIMARY KEY,
                environment_id TEXT NOT NULL REFERENCES environments(id) ON DELETE CASCADE,
                engine_id     TEXT NOT NULL,
                installation_id TEXT NOT NULL,
                version       TEXT,
                state         TEXT NOT NULL,
                updated_at    TEXT NOT NULL DEFAULT (datetime('now'))
            );

            CREATE TABLE IF NOT EXISTS sessions (
                identity          TEXT PRIMARY KEY,
                environment_id    TEXT NOT NULL REFERENCES environments(id) ON DELETE CASCADE,
                engine_id         TEXT NOT NULL,
                installation_id   TEXT NOT NULL,
                native_session_id TEXT NOT NULL,
                project_id        TEXT,
                state             TEXT NOT NULL,
                updated_at        TEXT NOT NULL DEFAULT (datetime('now'))
            );

            CREATE TABLE IF NOT EXISTS tasks (
                task_id         TEXT PRIMARY KEY,
                request_id      TEXT NOT NULL,
                environment_id  TEXT NOT NULL,
                installation_id TEXT NOT NULL,
                engine_id       TEXT NOT NULL,
                session_key     TEXT NOT NULL REFERENCES sessions(identity) ON DELETE CASCADE,
                state           TEXT NOT NULL,
                updated_at      TEXT NOT NULL DEFAULT (datetime('now')),
                UNIQUE (environment_id, installation_id, engine_id, request_id)
            );

            CREATE TABLE IF NOT EXISTS event_cursors (
                stream_id TEXT PRIMARY KEY,
                cursor    INTEGER NOT NULL,
                updated_at TEXT NOT NULL DEFAULT (datetime('now'))
            );

            CREATE TABLE IF NOT EXISTS r7_tasks (
                task_id         TEXT PRIMARY KEY REFERENCES tasks(task_id) ON DELETE CASCADE,
                result_json     TEXT,
                error_code      TEXT,
                error_message   TEXT,
                cancel_requested INTEGER NOT NULL DEFAULT 0,
                created_at      TEXT NOT NULL,
                updated_at      TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS r7_task_meta (
                task_id         TEXT PRIMARY KEY REFERENCES tasks(task_id) ON DELETE CASCADE,
                request_key     TEXT NOT NULL UNIQUE,
                fingerprint     TEXT NOT NULL,
                owner_pid       INTEGER NOT NULL,
                owner_start     INTEGER NOT NULL DEFAULT 0,
                created_at      TEXT NOT NULL,
                updated_at      TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS request_ledger (
                environment_id  TEXT NOT NULL,
                installation_id TEXT NOT NULL,
                engine_id       TEXT NOT NULL DEFAULT '',
                request_id      TEXT NOT NULL,
                -- pending: бронь есть, отправка ещё не началась (ретрай
                -- разрешён); dispatched: отправка началась (at-most-once).
                status          TEXT NOT NULL DEFAULT 'dispatched',
                owner_token     TEXT NOT NULL DEFAULT '',
                lease_until     INTEGER NOT NULL DEFAULT 0,
                created_at      TEXT NOT NULL DEFAULT (datetime('now')),
                PRIMARY KEY (environment_id, installation_id, engine_id, request_id)
            );
            "#,
        )?;
        Ok(())
    }

    fn migrate_ledger_lease(&self) -> Result<(), RegistryError> {
        self.connection.execute_batch(
            "ALTER TABLE request_ledger ADD COLUMN owner_token TEXT NOT NULL DEFAULT '';
             ALTER TABLE request_ledger ADD COLUMN lease_until INTEGER NOT NULL DEFAULT 0;",
        )?;
        Ok(())
    }

    fn migrate_ledger_status(&self) -> Result<(), RegistryError> {
        // Старые брони считаются начавшими отправку: at-most-once важнее.
        self.connection.execute_batch(
            "ALTER TABLE request_ledger
                 ADD COLUMN status TEXT NOT NULL DEFAULT 'dispatched';",
        )?;
        Ok(())
    }

    fn migrate_request_ledger_engine(&self) -> Result<(), RegistryError> {
        // Без своей транзакции: вызывается внутри общей транзакции open().
        self.connection.execute_batch(
            "CREATE TABLE request_ledger_v4 (
                 environment_id  TEXT NOT NULL,
                 installation_id TEXT NOT NULL,
                 engine_id       TEXT NOT NULL DEFAULT '',
                 request_id      TEXT NOT NULL,
                 created_at      TEXT NOT NULL DEFAULT (datetime('now')),
                 PRIMARY KEY (environment_id, installation_id, engine_id, request_id)
             );
             INSERT INTO request_ledger_v4
                 (environment_id, installation_id, engine_id, request_id, created_at)
                 SELECT environment_id, installation_id, '', request_id, created_at
                 FROM request_ledger;
             DROP TABLE request_ledger;
             ALTER TABLE request_ledger_v4 RENAME TO request_ledger;",
        )?;
        Ok(())
    }

    /// Сколько таблиц создано (для проверки схемы в тестах).
    pub fn table_names(&self) -> Result<Vec<String>, RegistryError> {
        let mut statement = self
            .connection
            .prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        let mut names = Vec::new();
        for row in rows {
            names.push(row?);
        }
        Ok(names)
    }

    /// Все колонки таблицы (для проверки отсутствия полей с текстом диалогов).
    pub fn columns(&self, table: &str) -> Result<Vec<String>, RegistryError> {
        let mut statement = self
            .connection
            .prepare(&format!("PRAGMA table_info({table})"))?;
        let rows = statement.query_map([], |row| row.get::<_, String>(1))?;
        let mut names = Vec::new();
        for row in rows {
            names.push(row?);
        }
        Ok(names)
    }

    /// Сохраняет или обновляет окружение.
    pub fn upsert_environment(
        &self,
        environment: &EnvironmentDescriptor,
    ) -> Result<(), RegistryError> {
        self.connection.execute(
            "INSERT INTO environments (id, host_os, kind, locator, state)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(id) DO UPDATE SET
                host_os=excluded.host_os, kind=excluded.kind,
                locator=excluded.locator, state=excluded.state,
                updated_at=datetime('now')",
            params![
                environment.id.as_str(),
                host_os_text(environment.host_os),
                kind_text(environment.kind),
                environment.locator,
                state_text(environment.state),
            ],
        )?;
        Ok(())
    }

    /// Список окружений.
    pub fn list_environments(&self) -> Result<Vec<EnvironmentDescriptor>, RegistryError> {
        let mut statement = self
            .connection
            .prepare("SELECT id, host_os, kind, locator, state FROM environments ORDER BY id")?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
            ))
        })?;
        let mut environments = Vec::new();
        for row in rows {
            let (id, host_os, kind, locator, state) = row?;
            environments.push(EnvironmentDescriptor {
                id: EnvironmentId::new(id)
                    .map_err(|error| RegistryError::Invalid(error.to_string()))?,
                host_os: host_os_from(&host_os)?,
                kind: kind_from(&kind)?,
                locator,
                state: state_from(&state)?,
            });
        }
        Ok(environments)
    }

    /// Сохраняет установку движка.
    pub fn upsert_installation(
        &self,
        installation: &EngineInstallationRef,
        version: Option<&str>,
        state: &str,
    ) -> Result<(), RegistryError> {
        installation
            .validate()
            .map_err(|error| RegistryError::Invalid(error.to_string()))?;
        self.connection.execute(
            "INSERT INTO installations (identity, environment_id, engine_id, installation_id, version, state)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(identity) DO UPDATE SET
                version=excluded.version, state=excluded.state,
                updated_at=datetime('now')",
            params![
                installation_identity(installation),
                installation.environment_id.as_str(),
                installation.engine_id,
                installation.installation_id,
                version,
                state,
            ],
        )?;
        Ok(())
    }

    /// Сохраняет или обновляет ссылку на нативную сессию.
    pub fn upsert_session(&self, session: &SessionRef, state: &str) -> Result<(), RegistryError> {
        session
            .validate()
            .map_err(|error| RegistryError::Invalid(error.to_string()))?;
        self.connection.execute(
            "INSERT INTO sessions (identity, environment_id, engine_id, installation_id,
                                   native_session_id, project_id, state)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(identity) DO UPDATE SET
                state=excluded.state,
                project_id=COALESCE(excluded.project_id, sessions.project_id),
                updated_at=datetime('now')",
            params![
                session.identity_key(),
                session.installation.environment_id.as_str(),
                session.installation.engine_id,
                session.installation.installation_id,
                session.native_session_id,
                session.project_id,
                state,
            ],
        )?;
        Ok(())
    }

    /// Все сессии.
    pub fn list_sessions(&self) -> Result<Vec<SessionRecord>, RegistryError> {
        let mut statement = self.connection.prepare(
            "SELECT environment_id, engine_id, installation_id, native_session_id, project_id, state
             FROM sessions ORDER BY identity",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, String>(5)?,
            ))
        })?;
        let mut sessions = Vec::new();
        for row in rows {
            let (environment_id, engine_id, installation_id, native_session_id, project_id, state) =
                row?;
            sessions.push(SessionRecord {
                session: SessionRef {
                    installation: EngineInstallationRef {
                        environment_id: EnvironmentId::new(environment_id)
                            .map_err(|error| RegistryError::Invalid(error.to_string()))?,
                        engine_id,
                        installation_id,
                    },
                    native_session_id,
                    project_id,
                },
                state,
            });
        }
        Ok(sessions)
    }

    /// Сохраняет или обновляет задачу.
    pub fn upsert_task(&self, task: &TaskRef, state: &str) -> Result<(), RegistryError> {
        self.connection.execute(
            "INSERT INTO tasks (task_id, request_id, environment_id, installation_id,
                                engine_id, session_key, state)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(task_id) DO UPDATE SET
                state=excluded.state, updated_at=datetime('now')",
            params![
                task.task_id,
                task.request_id,
                task.session_ref.installation.environment_id.as_str(),
                task.session_ref.installation.installation_id,
                task.session_ref.installation.engine_id,
                task.session_ref.identity_key(),
                state,
            ],
        )?;
        Ok(())
    }

    /// Состояние задачи.
    pub fn task_state(&self, task_id: &str) -> Result<Option<String>, RegistryError> {
        let state = self
            .connection
            .query_row(
                "SELECT state FROM tasks WHERE task_id = ?1",
                params![task_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        Ok(state)
    }

    /// v1 → v2: `tasks.request_id` был глобально уникален; scope — установка
    /// сессии. Таблица пересобирается, данные сохраняются.
    fn rewrite_tasks_with_engine(&self) -> Result<(), RegistryError> {
        // После v5 область задачи — environment+installation+engine+requestId.
        // Совпавшие в этой области строки молча не выбираем: отказ.
        let conflicts: i64 = self.connection.query_row(
            "SELECT COUNT(*) FROM (
                 SELECT s.environment_id, s.installation_id, s.engine_id, t.request_id
                 FROM tasks t JOIN sessions s ON s.identity = t.session_key
                 GROUP BY s.environment_id, s.installation_id, s.engine_id, t.request_id
                 HAVING COUNT(*) > 1
             )",
            [],
            |row| row.get(0),
        )?;
        if conflicts > 0 {
            return Err(RegistryError::SchemaInvalid(format!(
                "миграция v5: {conflicts} конфликтующих requestId в одной установке движка; база не изменена"
            )));
        }
        let before: i64 = self
            .connection
            .query_row("SELECT COUNT(*) FROM tasks", [], |row| row.get(0))?;
        self.connection.execute_batch(
            "CREATE TABLE tasks_v5 (
                 task_id         TEXT PRIMARY KEY,
                 request_id      TEXT NOT NULL,
                 environment_id  TEXT NOT NULL,
                 installation_id TEXT NOT NULL,
                 engine_id       TEXT NOT NULL,
                 session_key     TEXT NOT NULL REFERENCES sessions(identity) ON DELETE CASCADE,
                 state           TEXT NOT NULL,
                 updated_at      TEXT NOT NULL DEFAULT (datetime('now')),
                 UNIQUE (environment_id, installation_id, engine_id, request_id)
             );
             INSERT INTO tasks_v5
                 (task_id, request_id, environment_id, installation_id, engine_id,
                  session_key, state, updated_at)
                 SELECT t.task_id, t.request_id, s.environment_id, s.installation_id,
                        s.engine_id, t.session_key, t.state, t.updated_at
                 FROM tasks t JOIN sessions s ON s.identity = t.session_key;",
        )?;
        let after: i64 = self
            .connection
            .query_row("SELECT COUNT(*) FROM tasks_v5", [], |row| row.get(0))?;
        if after != before {
            // Orphan-задачи (session_key без строки в sessions) не копируются.
            return Err(RegistryError::SchemaInvalid(format!(
                "миграция v5: скопировано {after} из {before} задач (orphan session_key); база не изменена"
            )));
        }
        self.connection.execute_batch(
            "DROP TABLE tasks;
             ALTER TABLE tasks_v5 RENAME TO tasks;",
        )?;
        let has_owner_start: bool = {
            let mut statement = self.connection.prepare("PRAGMA table_info(r7_task_meta)")?;
            let columns: Vec<String> = statement
                .query_map([], |row| row.get::<_, String>(1))?
                .collect::<Result<_, _>>()?;
            columns.iter().any(|column| column == "owner_start")
        };
        if !has_owner_start {
            self.connection.execute(
                "ALTER TABLE r7_task_meta ADD COLUMN owner_start INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }
        Ok(())
    }

    /// Проверяет, что таблицы и колонки действительно есть.
    ///
    /// Ложный `user_version` (или чужая схема под тем же номером) отвергается
    /// до любых записей, а не принимается молча.
    fn verify_schema(&self) -> Result<(), RegistryError> {
        const REQUIRED: [(&str, &[&str]); 6] = [
            (
                "sessions",
                &[
                    "identity",
                    "environment_id",
                    "engine_id",
                    "installation_id",
                    "native_session_id",
                    "project_id",
                    "state",
                ],
            ),
            (
                "request_ledger",
                &[
                    "environment_id",
                    "installation_id",
                    "engine_id",
                    "request_id",
                    "status",
                    "owner_token",
                    "lease_until",
                ],
            ),
            (
                "tasks",
                &[
                    "task_id",
                    "request_id",
                    "environment_id",
                    "installation_id",
                    "engine_id",
                    "session_key",
                    "state",
                ],
            ),
            ("event_cursors", &["stream_id", "cursor"]),
            (
                "r7_tasks",
                &[
                    "task_id",
                    "result_json",
                    "error_code",
                    "error_message",
                    "cancel_requested",
                    "created_at",
                    "updated_at",
                ],
            ),
            (
                "r7_task_meta",
                &[
                    "task_id",
                    "request_key",
                    "fingerprint",
                    "owner_pid",
                    "owner_start",
                    "created_at",
                    "updated_at",
                ],
            ),
        ];
        for (table, columns) in REQUIRED {
            let mut statement = self
                .connection
                .prepare(&format!("PRAGMA table_info({table})"))?;
            let present: Vec<String> = statement
                .query_map([], |row| row.get::<_, String>(1))?
                .collect::<Result<_, _>>()?;
            if present.is_empty() {
                return Err(RegistryError::SchemaInvalid(format!("нет таблицы {table}")));
            }
            for column in columns {
                if !present.iter().any(|item| item == column) {
                    return Err(RegistryError::SchemaInvalid(format!(
                        "в {table} нет колонки {column}"
                    )));
                }
            }
        }
        let mut unique_request_key = false;
        {
            let mut indexes = self.connection.prepare("PRAGMA index_list(r7_task_meta)")?;
            let rows: Vec<(String, i64, i64)> = indexes
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, i64>(4)?,
                    ))
                })?
                .collect::<Result<_, _>>()?;
            for (index, unique, partial) in rows {
                if unique != 1 || partial != 0 {
                    continue;
                }
                let mut info = self
                    .connection
                    .prepare(&format!("PRAGMA index_info({index})"))?;
                let columns: Vec<String> = info
                    .query_map([], |row| row.get::<_, String>(2))?
                    .collect::<Result<_, _>>()?;
                if columns == ["request_key"] {
                    unique_request_key = true;
                    break;
                }
            }
        }
        if !unique_request_key {
            return Err(RegistryError::SchemaInvalid(
                "r7_task_meta.request_key требует отдельный nonpartial UNIQUE index".to_string(),
            ));
        }
        Ok(())
    }

    /// Пытается «забронировать» requestId в области environment+installation.
    ///
    /// `true` — первый раз, `false` — повтор. Область обязательна: одинаковый
    /// requestId в другой установке — другой запрос.
    pub fn claim_request(
        &self,
        environment_id: &str,
        installation_id: &str,
        request_id: &str,
    ) -> Result<bool, RegistryError> {
        self.claim_request_scoped(environment_id, installation_id, "", request_id)
    }

    /// Бронь send-пути: pending разрешает ретрай, пока отправка не началась.
    ///
    /// Семантика: новая бронь — `pending`; повторный вызов при `pending`
    /// переводит её в `dispatched` и разрешает отправку (до отправки ничего не
    /// ушло, ретрай безопасен). `dispatched` (включая legacy ''-брони)
    /// блокирует повтор навсегда — at-most-once.
    pub fn claim_send_scoped(
        &self,
        environment_id: &str,
        installation_id: &str,
        engine_id: &str,
        request_id: &str,
        owner_token: &str,
        lease_seconds: i64,
    ) -> Result<bool, RegistryError> {
        self.connection.execute_batch("BEGIN IMMEDIATE;")?;
        let outcome = self.claim_send_locked(
            environment_id,
            installation_id,
            engine_id,
            request_id,
            owner_token,
            lease_seconds,
        );
        match outcome {
            Ok(result) => {
                self.commit_or_rollback()?;
                Ok(result)
            }
            Err(error) => {
                let _ = self.connection.execute_batch("ROLLBACK;");
                Err(error)
            }
        }
    }

    /// Фиксирует текущую транзакцию; при ошибке COMMIT обязательно откатывает
    /// её, чтобы соединение не зависло в открытой транзакции до перезапуска.
    fn commit_or_rollback(&self) -> Result<(), RegistryError> {
        match self.connection.execute_batch("COMMIT;") {
            Ok(()) => Ok(()),
            Err(error) => {
                let _ = self.connection.execute_batch("ROLLBACK;");
                Err(error.into())
            }
        }
    }

    fn claim_send_locked(
        &self,
        environment_id: &str,
        installation_id: &str,
        engine_id: &str,
        request_id: &str,
        owner_token: &str,
        lease_seconds: i64,
    ) -> Result<bool, RegistryError> {
        let legacy: bool = self.connection.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM request_ledger
                 WHERE environment_id = ?1 AND installation_id = ?2
                   AND request_id = ?3 AND engine_id = '' AND status = 'dispatched'
             )",
            params![environment_id, installation_id, request_id],
            |row| row.get(0),
        )?;
        if legacy {
            return Ok(false);
        }
        let existing: Option<(String, String, i64)> = self
            .connection
            .query_row(
                "SELECT status, owner_token, lease_until FROM request_ledger
                 WHERE environment_id = ?1 AND installation_id = ?2
                   AND engine_id = ?3 AND request_id = ?4",
                params![environment_id, installation_id, engine_id, request_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let now: i64 = self
            .connection
            .query_row("SELECT unixepoch()", [], |row| row.get(0))?;
        match existing {
            None => {
                self.connection.execute(
                    "INSERT INTO request_ledger
                         (environment_id, installation_id, engine_id, request_id,
                          status, owner_token, lease_until)
                     VALUES (?1, ?2, ?3, ?4, 'pending', ?5, ?6)",
                    params![
                        environment_id,
                        installation_id,
                        engine_id,
                        request_id,
                        owner_token,
                        now + lease_seconds
                    ],
                )?;
                Ok(true)
            }
            Some((ref status, ref token, lease)) => {
                if status == "dispatched" {
                    return Ok(false);
                }
                // Живой владелец не отдаёт бронь: иначе два Core отправят дважды.
                if lease > now && token != owner_token {
                    return Ok(false);
                }
                let changed = self.connection.execute(
                    "UPDATE request_ledger
                     SET owner_token = ?5, lease_until = ?6
                     WHERE environment_id = ?1 AND installation_id = ?2
                       AND engine_id = ?3 AND request_id = ?4
                       AND status = 'pending'
                       AND (lease_until <= ?7 OR owner_token = ?5)",
                    params![
                        environment_id,
                        installation_id,
                        engine_id,
                        request_id,
                        owner_token,
                        now + lease_seconds,
                        now
                    ],
                )?;
                Ok(changed == 1)
            }
        }
    }

    /// Снимает pending-бронь своего владельца (отмена до отправки).
    pub fn release_pending_claim(
        &self,
        environment_id: &str,
        installation_id: &str,
        engine_id: &str,
        request_id: &str,
        owner_token: &str,
    ) -> Result<(), RegistryError> {
        self.connection.execute(
            "DELETE FROM request_ledger
             WHERE environment_id = ?1 AND installation_id = ?2
               AND engine_id = ?3 AND request_id = ?4
               AND status = 'pending' AND owner_token = ?5",
            params![
                environment_id,
                installation_id,
                engine_id,
                request_id,
                owner_token
            ],
        )?;
        Ok(())
    }

    /// Фиксирует начало отправки: ретраи становятся неразрешёнными.
    pub fn mark_dispatched_scoped(
        &self,
        environment_id: &str,
        installation_id: &str,
        engine_id: &str,
        request_id: &str,
        owner_token: &str,
    ) -> Result<bool, RegistryError> {
        let changed = self.connection.execute(
            "UPDATE request_ledger SET status = 'dispatched', lease_until = 0
             WHERE environment_id = ?1 AND installation_id = ?2
               AND engine_id = ?3 AND request_id = ?4
               AND status = 'pending' AND owner_token = ?5",
            params![
                environment_id,
                installation_id,
                engine_id,
                request_id,
                owner_token
            ],
        )?;
        Ok(changed == 1)
    }

    /// Бронь с явным движком: dsh и pi с одним installation_id различаются.
    pub fn claim_request_scoped(
        &self,
        environment_id: &str,
        installation_id: &str,
        engine_id: &str,
        request_id: &str,
    ) -> Result<bool, RegistryError> {
        if environment_id.trim().is_empty() || installation_id.trim().is_empty() {
            return Err(RegistryError::Invalid(
                "request scope: пустые environment_id/installation_id".to_string(),
            ));
        }
        // Проверка и вставка — в одной write-транзакции: иначе HTTP wildcard
        // и engine-scoped бронь могли обе пройти проверку на двух соединениях.
        self.connection.execute_batch("BEGIN IMMEDIATE;")?;
        let outcome = (|| -> Result<bool, RegistryError> {
            // Бронь без движка (engine='') блокирует любой движок; запрос без
            // движка (HTTP) блокируется любой бронью того же requestId.
            let already: bool = if engine_id.is_empty() {
                self.connection.query_row(
                    "SELECT EXISTS(
                         SELECT 1 FROM request_ledger
                         WHERE environment_id = ?1 AND installation_id = ?2
                           AND request_id = ?3
                     )",
                    params![environment_id, installation_id, request_id],
                    |row| row.get(0),
                )?
            } else {
                self.connection.query_row(
                    "SELECT EXISTS(
                         SELECT 1 FROM request_ledger
                         WHERE environment_id = ?1 AND installation_id = ?2
                           AND request_id = ?3 AND engine_id IN ('', ?4)
                     )",
                    params![environment_id, installation_id, request_id, engine_id],
                    |row| row.get(0),
                )?
            };
            if already {
                return Ok(false);
            }
            let changed = self.connection.execute(
                "INSERT OR IGNORE INTO request_ledger
                     (environment_id, installation_id, engine_id, request_id)
                 VALUES (?1, ?2, ?3, ?4)",
                params![environment_id, installation_id, engine_id, request_id],
            )?;
            Ok(changed == 1)
        })();
        match outcome {
            Ok(result) => {
                self.commit_or_rollback()?;
                Ok(result)
            }
            Err(error) => {
                let _ = self.connection.execute_batch("ROLLBACK;");
                Err(error)
            }
        }
    }

    /// Был ли такой requestId в этой области.
    pub fn has_request(
        &self,
        environment_id: &str,
        installation_id: &str,
        request_id: &str,
    ) -> Result<bool, RegistryError> {
        let exists = self
            .connection
            .query_row(
                "SELECT 1 FROM request_ledger
                 WHERE environment_id = ?1 AND installation_id = ?2 AND request_id = ?3",
                params![environment_id, installation_id, request_id],
                |_row| Ok(()),
            )
            .optional()?
            .is_some();
        Ok(exists)
    }

    /// Задача по requestId (защита от повторной вставки).
    pub fn task_by_request(
        &self,
        environment_id: &str,
        installation_id: &str,
        engine_id: &str,
        request_id: &str,
    ) -> Result<Option<String>, RegistryError> {
        // requestId уникален в области environment+installation+engine;
        // без engine lookup вернул бы задачу другого движка.
        let task = self
            .connection
            .query_row(
                "SELECT task_id FROM tasks
                 WHERE environment_id = ?1 AND installation_id = ?2
                   AND engine_id = ?3 AND request_id = ?4",
                params![environment_id, installation_id, engine_id, request_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        Ok(task)
    }

    /// Сохраняет позицию подписчика событий.
    pub fn save_cursor(&self, stream_id: &str, cursor: u64) -> Result<(), RegistryError> {
        self.connection.execute(
            "INSERT INTO event_cursors (stream_id, cursor) VALUES (?1, ?2)
             ON CONFLICT(stream_id) DO UPDATE SET cursor=excluded.cursor, updated_at=datetime('now')",
            params![stream_id, cursor],
        )?;
        Ok(())
    }

    /// Позиция подписчика событий.
    pub fn load_cursor(&self, stream_id: &str) -> Result<u64, RegistryError> {
        let cursor = self
            .connection
            .query_row(
                "SELECT cursor FROM event_cursors WHERE stream_id = ?1",
                params![stream_id],
                |row| row.get::<_, u64>(0),
            )
            .optional()?;
        Ok(cursor.unwrap_or(0))
    }
}

impl Registry {
    /// Атомарно создаёт Task и meta-запись. `Ok(false)` — request_key уже
    /// принадлежит другой задаче; никакие поля не перезаписываются.
    pub fn create_r7_task_atomic(
        &self,
        record: &TaskRecord,
        request_key: &str,
        fingerprint: &str,
        owner_pid: i64,
        owner_start: i64,
    ) -> Result<bool, RegistryError> {
        self.connection.execute_batch("BEGIN IMMEDIATE;")?;
        let outcome = (|| -> Result<bool, RegistryError> {
            let existing: Option<String> = self
                .connection
                .query_row(
                    "SELECT task_id FROM r7_task_meta WHERE request_key = ?1",
                    params![request_key],
                    |row| row.get(0),
                )
                .optional()?;
            if existing.is_some() {
                return Ok(false);
            }
            self.connection.execute(
                "INSERT INTO tasks (task_id, request_id, environment_id, installation_id,
                                    engine_id, session_key, state)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    record.task.task_id,
                    record.task.request_id,
                    record.task.session_ref.installation.environment_id.as_str(),
                    record.task.session_ref.installation.installation_id,
                    record.task.session_ref.installation.engine_id,
                    record.task.session_ref.identity_key(),
                    record.state,
                ],
            )?;
            self.connection.execute(
                "INSERT INTO r7_tasks (task_id, result_json, error_code, error_message,
                                       cancel_requested, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    record.task.task_id,
                    record.result.as_ref().map(|value| value.to_string()),
                    record.error_code,
                    record.error_message,
                    record.cancel_requested as i64,
                    record.created_at,
                    record.updated_at,
                ],
            )?;
            self.connection.execute(
                "INSERT INTO r7_task_meta (task_id, request_key, fingerprint, owner_pid,
                                           owner_start, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    record.task.task_id,
                    request_key,
                    fingerprint,
                    owner_pid,
                    owner_start,
                    record.created_at,
                    record.updated_at
                ],
            )?;
            Ok(true)
        })();
        match outcome {
            Ok(created) => match self.connection.execute_batch("COMMIT;") {
                Ok(()) => Ok(created),
                Err(error) => {
                    let _ = self.connection.execute_batch("ROLLBACK;");
                    Err(error.into())
                }
            },
            Err(error) => {
                let _ = self.connection.execute_batch("ROLLBACK;");
                Err(error)
            }
        }
    }

    /// Атомарный переход состояния: если текущее состояние не в `from`,
    /// возвращает false и ничего не меняет.
    #[allow(clippy::too_many_arguments)]
    pub fn transition_r7_task(
        &self,
        task_id: &str,
        from: &[&str],
        to: &str,
        result: Option<&serde_json::Value>,
        error_code: Option<&str>,
        error_message: Option<&str>,
        cancel_requested: bool,
    ) -> Result<bool, RegistryError> {
        let placeholders = (1..=from.len())
            .map(|index| format!("?{}", index + 2))
            .collect::<Vec<_>>()
            .join(",");
        self.connection.execute_batch("BEGIN IMMEDIATE;")?;
        let outcome = (|| -> Result<bool, RegistryError> {
            let sql = format!(
                "UPDATE tasks SET state = ?1, updated_at = datetime('now')
                 WHERE task_id = ?2 AND state IN ({placeholders})"
            );
            let mut params_vec: Vec<&dyn rusqlite::ToSql> = vec![&to, &task_id];
            for state in from {
                params_vec.push(state);
            }
            let changed = self.connection.execute(&sql, params_vec.as_slice())?;
            if changed == 0 {
                return Ok(false);
            }
            self.connection.execute(
                "UPDATE r7_tasks SET result_json = ?1, error_code = ?2, error_message = ?3,
                    cancel_requested = ?4, updated_at = datetime('now') WHERE task_id = ?5",
                params![
                    result.map(|value| value.to_string()),
                    error_code,
                    error_message,
                    cancel_requested as i64,
                    task_id
                ],
            )?;
            self.connection.execute(
                "UPDATE r7_task_meta SET updated_at = datetime('now') WHERE task_id = ?1",
                params![task_id],
            )?;
            Ok(true)
        })();
        match outcome {
            Ok(changed) => match self.connection.execute_batch("COMMIT;") {
                Ok(()) => Ok(changed),
                Err(error) => {
                    let _ = self.connection.execute_batch("ROLLBACK;");
                    Err(error.into())
                }
            },
            Err(error) => {
                let _ = self.connection.execute_batch("ROLLBACK;");
                Err(error)
            }
        }
    }

    /// Task по request identity (scope + requestId), только R7-запись.
    pub fn get_r7_task_by_request(
        &self,
        request_key: &str,
    ) -> Result<Option<TaskRecord>, RegistryError> {
        let task_id: Option<String> = self
            .connection
            .query_row(
                "SELECT task_id FROM r7_task_meta WHERE request_key = ?1",
                params![request_key],
                |row| row.get(0),
            )
            .optional()?;
        match task_id {
            Some(id) => self.get_r7_task(&id),
            None => Ok(None),
        }
    }

    /// Есть ли R7-защищённая запись для task_id (legacy Task events — нет).
    pub fn is_r7_task(&self, task_id: &str) -> Result<bool, RegistryError> {
        Ok(self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM r7_task_meta WHERE task_id = ?1)",
            params![task_id],
            |row| row.get::<_, i64>(0),
        )? != 0)
    }

    /// Fingerprint сохранённого payload для request_key.
    pub fn r7_task_fingerprint(&self, request_key: &str) -> Result<Option<String>, RegistryError> {
        Ok(self
            .connection
            .query_row(
                "SELECT fingerprint FROM r7_task_meta WHERE request_key = ?1",
                params![request_key],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Незавершённые задачи с pid владельца: Core решает, жив ли процесс.
    pub fn list_incomplete_r7_tasks(&self) -> Result<Vec<(String, i64, i64)>, RegistryError> {
        let mut statement = self.connection.prepare(
            "SELECT t.task_id, m.owner_pid, m.owner_start
             FROM tasks t JOIN r7_task_meta m ON m.task_id = t.task_id
             WHERE t.state IN ('accepted','working','waiting')",
        )?;
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        let mut items = Vec::new();
        for row in rows {
            items.push(row?);
        }
        Ok(items)
    }

    pub fn create_r7_task(&self, record: &TaskRecord) -> Result<(), RegistryError> {
        self.connection.execute(
            "INSERT INTO r7_tasks
                (task_id, result_json, error_code, error_message, cancel_requested, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                record.task.task_id,
                record.result.as_ref().map(|value| value.to_string()),
                record.error_code,
                record.error_message,
                record.cancel_requested as i64,
                record.created_at,
                record.updated_at,
            ],
        )?;
        Ok(())
    }

    /// Читает R7-запись по taskId.
    pub fn get_r7_task(&self, task_id: &str) -> Result<Option<TaskRecord>, RegistryError> {
        let record = self
            .connection
            .query_row(
                "SELECT t.task_id, t.request_id, t.environment_id, t.installation_id, t.engine_id,
                    t.session_key, t.state, r.result_json, r.error_code, r.error_message,
                    r.cancel_requested, r.created_at, r.updated_at
             FROM tasks t JOIN r7_tasks r ON r.task_id = t.task_id
             WHERE t.task_id = ?1",
                params![task_id],
                |row| {
                    let session_key: String = row.get(5)?;
                    Ok((
                        TaskRecord {
                            task: TaskRef {
                                task_id: row.get(0)?,
                                request_id: row.get(1)?,
                                session_ref: SessionRef {
                                    installation: EngineInstallationRef {
                                        environment_id: EnvironmentId::new(
                                            row.get::<_, String>(2)?,
                                        )
                                        .map_err(|error| {
                                            rusqlite::Error::FromSqlConversionFailure(
                                                2,
                                                rusqlite::types::Type::Text,
                                                Box::new(std::io::Error::new(
                                                    std::io::ErrorKind::InvalidData,
                                                    error.to_string(),
                                                )),
                                            )
                                        })?,
                                        engine_id: row.get(4)?,
                                        installation_id: row.get(3)?,
                                    },
                                    native_session_id: String::new(),
                                    project_id: None,
                                },
                            },
                            state: row.get(6)?,
                            result: row
                                .get::<_, Option<String>>(7)?
                                .and_then(|text| serde_json::from_str(&text).ok()),
                            error_code: row.get(8)?,
                            error_message: row.get(9)?,
                            cancel_requested: row.get::<_, i64>(10)? != 0,
                            created_at: row.get(11)?,
                            updated_at: row.get(12)?,
                        },
                        session_key,
                    ))
                },
            )
            .optional()?;
        let Some((mut record, session_key)) = record else {
            return Ok(None);
        };
        // native_session_id не дублируется в tasks; при отсутствии/ошибке
        // identity fail closed, не подставляем пустую сессию.
        record.task.session_ref = self
            .connection
            .query_row(
                "SELECT environment_id, installation_id, engine_id, native_session_id, project_id
                 FROM sessions WHERE identity = ?1",
                params![session_key],
                |row| {
                    Ok(SessionRef {
                        installation: EngineInstallationRef {
                            environment_id: EnvironmentId::new(row.get::<_, String>(0)?).map_err(
                                |error| {
                                    rusqlite::Error::FromSqlConversionFailure(
                                        0,
                                        rusqlite::types::Type::Text,
                                        Box::new(std::io::Error::new(
                                            std::io::ErrorKind::InvalidData,
                                            error.to_string(),
                                        )),
                                    )
                                },
                            )?,
                            engine_id: row.get(2)?,
                            installation_id: row.get(1)?,
                        },
                        native_session_id: row.get(3)?,
                        project_id: row.get(4)?,
                    })
                },
            )
            .map_err(|error| {
                RegistryError::SchemaInvalid(format!(
                    "Task {task_id}: identity сессии не найдена: {error}"
                ))
            })?;
        Ok(Some(record))
    }

    /// Обновляет R7-состояние/результат.
    pub fn update_r7_task(
        &self,
        task_id: &str,
        state: &str,
        result: Option<&serde_json::Value>,
        error_code: Option<&str>,
        error_message: Option<&str>,
        cancel_requested: bool,
    ) -> Result<bool, RegistryError> {
        let changed = self.connection.execute(
            "UPDATE tasks SET state = ?1, updated_at = datetime('now') WHERE task_id = ?2",
            params![state, task_id],
        )?;
        if changed == 0 {
            return Ok(false);
        }
        self.connection.execute(
            "UPDATE r7_tasks SET result_json = ?1, error_code = ?2, error_message = ?3,
                cancel_requested = ?4, updated_at = datetime('now') WHERE task_id = ?5",
            params![
                result.map(|value| value.to_string()),
                error_code,
                error_message,
                cancel_requested as i64,
                task_id
            ],
        )?;
        Ok(true)
    }

    /// Перечисляет R7-задачи в устойчивом порядке.
    pub fn list_r7_tasks(&self, limit: u32) -> Result<Vec<TaskRecord>, RegistryError> {
        let ids = {
            let mut statement = self.connection.prepare(
                "SELECT task_id FROM r7_tasks WHERE task_id IN (SELECT task_id FROM r7_task_meta) ORDER BY created_at DESC, task_id LIMIT ?1",
            )?;
            let rows = statement.query_map(params![i64::from(limit.clamp(1, 200))], |row| {
                row.get::<_, String>(0)
            })?;
            let mut ids = Vec::new();
            for row in rows {
                ids.push(row?);
            }
            ids
        };
        let mut records = Vec::new();
        for id in ids {
            if let Some(record) = self.get_r7_task(&id)? {
                records.push(record);
            }
        }
        Ok(records)
    }

    /// После рестарта незавершённые задачи не выдаются за успех.
    pub fn recover_r7_tasks(&self) -> Result<usize, RegistryError> {
        let changed = self.connection.execute(
            "UPDATE tasks SET state = 'disconnected', updated_at = datetime('now')
             WHERE state IN ('accepted','working','waiting')
               AND task_id IN (SELECT task_id FROM r7_tasks)",
            [],
        )?;
        Ok(changed)
    }
}

/// Ключ установки: environment + engine + installation.
pub fn installation_identity(installation: &EngineInstallationRef) -> String {
    format!(
        "{}:{}|{}:{}|{}:{}",
        installation.environment_id.as_str().len(),
        installation.environment_id.as_str(),
        installation.engine_id.len(),
        installation.engine_id,
        installation.installation_id.len(),
        installation.installation_id,
    )
}

fn host_os_text(value: HostOs) -> &'static str {
    match value {
        HostOs::Windows => "windows",
        HostOs::Linux => "linux",
        HostOs::MacOs => "macos",
    }
}

fn host_os_from(value: &str) -> Result<HostOs, RegistryError> {
    match value {
        "windows" => Ok(HostOs::Windows),
        "linux" => Ok(HostOs::Linux),
        "macos" => Ok(HostOs::MacOs),
        other => Err(RegistryError::Invalid(format!("host_os {other}"))),
    }
}

fn kind_text(value: EnvironmentKind) -> &'static str {
    match value {
        EnvironmentKind::Host => "host",
        EnvironmentKind::WslDistro => "wsl_distro",
        EnvironmentKind::Container => "container",
        EnvironmentKind::RemoteHost => "remote_host",
    }
}

fn kind_from(value: &str) -> Result<EnvironmentKind, RegistryError> {
    match value {
        "host" => Ok(EnvironmentKind::Host),
        "wsl_distro" => Ok(EnvironmentKind::WslDistro),
        "container" => Ok(EnvironmentKind::Container),
        "remote_host" => Ok(EnvironmentKind::RemoteHost),
        other => Err(RegistryError::Invalid(format!("kind {other}"))),
    }
}

fn state_text(value: EnvironmentState) -> &'static str {
    match value {
        EnvironmentState::Online => "online",
        EnvironmentState::Offline => "offline",
        EnvironmentState::Unknown => "unknown",
    }
}

fn state_from(value: &str) -> Result<EnvironmentState, RegistryError> {
    match value {
        "online" => Ok(EnvironmentState::Online),
        "offline" => Ok(EnvironmentState::Offline),
        "unknown" => Ok(EnvironmentState::Unknown),
        other => Err(RegistryError::Invalid(format!("state {other}"))),
    }
}

/// Совместимость: capability сохраняется только как имя+поддержка (без секретов).
pub fn capability_pair(capability: &Capability) -> (String, bool) {
    (capability.name.clone(), capability.supported)
}

#[cfg(test)]
mod schema_verify_tests {
    use super::Registry;

    #[test]
    fn rejects_unique_on_unrelated_column_and_missing_required_fields() {
        let registry = Registry::in_memory().expect("registry");
        registry
            .connection
            .execute_batch(
                "DROP TABLE r7_task_meta;
                 CREATE TABLE r7_task_meta (
                     task_id TEXT PRIMARY KEY,
                     request_key TEXT NOT NULL,
                     fingerprint TEXT NOT NULL UNIQUE,
                     owner_pid INTEGER NOT NULL,
                     owner_start INTEGER NOT NULL DEFAULT 0,
                     created_at TEXT NOT NULL,
                     updated_at TEXT NOT NULL
                 );",
            )
            .expect("malformed unique");
        assert!(
            registry.verify_schema().is_err(),
            "UNIQUE(fingerprint) не должен приниматься за UNIQUE(request_key)"
        );
    }

    #[test]
    fn rejects_missing_r7_timestamp_columns() {
        let registry = Registry::in_memory().expect("registry");
        registry
            .connection
            .execute_batch(
                "DROP TABLE r7_tasks;
                 CREATE TABLE r7_tasks (
                     task_id TEXT PRIMARY KEY,
                     result_json TEXT,
                     error_code TEXT,
                     error_message TEXT,
                     cancel_requested INTEGER NOT NULL DEFAULT 0
                 );",
            )
            .expect("missing timestamps");
        assert!(registry.verify_schema().is_err());
    }
}

#[cfg(test)]
mod commit_failure_tests {
    use super::Registry;

    fn install_commit_failure(registry: &Registry) {
        // Deferred FK violation: statement succeeds, COMMIT fails.
        registry
            .connection
            .execute_batch(
                "CREATE TABLE commit_fail_probe (
                     environment_id TEXT NOT NULL REFERENCES environments(id)
                 );
                 CREATE TRIGGER fail_commit_after_request_insert
                 AFTER INSERT ON request_ledger
                 BEGIN
                     INSERT INTO commit_fail_probe (environment_id) VALUES ('missing-env');
                 END;",
            )
            .expect("probe schema");
        registry
            .connection
            .execute_batch("PRAGMA defer_foreign_keys = ON;")
            .expect("defer fk");
    }

    fn disarm_commit_failure(registry: &Registry) {
        registry
            .connection
            .execute_batch(
                "DROP TRIGGER fail_commit_after_request_insert;
                 PRAGMA defer_foreign_keys = OFF;",
            )
            .expect("disarm");
    }

    #[test]
    fn claim_send_commit_failure_rolls_back_and_unblocks_retry() {
        let registry = Registry::in_memory().expect("registry");
        install_commit_failure(&registry);
        let error = registry
            .claim_send_scoped("env-a", "install-1", "dsh", "req-commit", "owner", 60)
            .expect_err("COMMIT must fail");
        assert!(
            format!("{error}").to_lowercase().contains("foreign key"),
            "{error}"
        );
        disarm_commit_failure(&registry);
        assert!(
            registry
                .claim_send_scoped("env-a", "install-1", "dsh", "req-commit", "owner", 60)
                .expect("retry after rollback"),
            "после ошибки COMMIT соединение не должно остаться в транзакции"
        );
    }

    #[test]
    fn claim_request_commit_failure_rolls_back_and_retry_succeeds() {
        let registry = Registry::in_memory().expect("registry");
        install_commit_failure(&registry);
        let error = registry
            .claim_request_scoped("env-a", "install-1", "dsh", "req-request-commit")
            .expect_err("COMMIT must fail");
        assert!(
            format!("{error}").to_lowercase().contains("foreign key"),
            "{error}"
        );
        disarm_commit_failure(&registry);
        assert!(
            registry
                .claim_request_scoped("env-a", "install-1", "dsh", "req-request-commit")
                .expect("retry after rollback"),
            "после ошибки COMMIT соединение не должно остаться в транзакции"
        );
    }
}
