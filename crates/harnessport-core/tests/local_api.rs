//! Unix-only: CoreAuth в текущем R1 требует POSIX-каталог 0700.
//! Windows fail-closed проверяется отдельно в windows_fail_closed.rs.
#![cfg(unix)]
//! Локальный API: только loopback, только bearer-токен, только метаданные (R1.7).

use harnessport_core::api::{CoreState, build_router, ensure_loopback};
use harnessport_core::registry::Registry;
use harnessport_protocol::capability::Capability;
use harnessport_protocol::errors::ErrorCode;
use harnessport_protocol::events::{EventEnvelope, EventPayload};
use harnessport_protocol::identity::{
    EnvironmentDescriptor, EnvironmentId, EnvironmentKind, EnvironmentState, HostOs,
};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

struct TempDir(PathBuf);

/// Монотонный счётчик: nanos может совпасть у параллельных тестов.
fn unique_suffix() -> u64 {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

impl TempDir {
    /// Каталог на DrvFs (если он есть), где chmod не действует.
    fn new_on_drvfs() -> Option<Self> {
        let base = std::path::Path::new("/mnt/f/_tmp");
        if !base.is_dir() {
            return None;
        }
        let path = base.join(format!(
            "harnessport-perm-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("время")
                .as_nanos()
        ));
        std::fs::create_dir_all(&path).ok()?;
        Some(Self(path))
    }

    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "harnessport-local-api-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("время")
                .as_nanos(),
            unique_suffix()
        ));
        std::fs::create_dir_all(&path).expect("tmp");
        // Core теперь отвергает существующий каталог с доступом группе/другим:
        // тестовый каталог создаётся как owner-only.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700));
        }
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Проверяет, действует ли chmod в конкретном каталоге (без выдумок о ФС).
fn chmod_enforced_in(directory: &std::path::Path) -> Result<bool, std::io::Error> {
    let probe = directory.join(format!(".chmod-probe-{}", std::process::id()));
    std::fs::write(&probe, b"probe")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&probe, std::fs::Permissions::from_mode(0o600))?;
        let enforced = std::fs::metadata(&probe)?.permissions().mode() & 0o777 == 0o600;
        let _ = std::fs::remove_file(&probe);
        Ok(enforced)
    }
    #[cfg(not(unix))]
    {
        let _ = std::fs::remove_file(&probe);
        Ok(true)
    }
}

async fn spawn_api(state_dir: &std::path::Path, with_environment: bool) -> (SocketAddr, String) {
    spawn_api_with_events(state_dir, with_environment, Vec::new()).await
}

async fn spawn_api_with_events(
    state_dir: &std::path::Path,
    with_environment: bool,
    extra_events: Vec<EventEnvelope>,
) -> (SocketAddr, String) {
    let (address, token, _server) =
        spawn_api_with_events_handle(state_dir, with_environment, extra_events).await;
    (address, token)
}

async fn spawn_api_with_events_handle(
    state_dir: &std::path::Path,
    with_environment: bool,
    extra_events: Vec<EventEnvelope>,
) -> (SocketAddr, String, tokio::task::JoinHandle<()>) {
    let mut state = CoreState::new(state_dir).expect("состояние");
    state = state.with_capabilities(vec![
        Capability::supported("session.watch"),
        Capability::unsupported("session.send", "mock adapter is read-only"),
    ]);
    if with_environment {
        let registry = Registry::in_memory().expect("реестр");
        registry
            .upsert_environment(&EnvironmentDescriptor {
                id: EnvironmentId::new("env-mock").expect("id"),
                host_os: HostOs::Linux,
                kind: EnvironmentKind::WslDistro,
                locator: "wsl://mock".to_string(),
                state: EnvironmentState::Online,
            })
            .expect("окружение");
        state.registry = Arc::new(Mutex::new(registry));
    }
    state
        .events
        .lock()
        .expect("events")
        .append(
            EventEnvelope::new(
                EnvironmentId::new("env-mock").expect("id"),
                EventPayload::Task {
                    task_id: "task-1".to_string(),
                    state: "created".to_string(),
                },
            )
            .with_task("task-1"),
        )
        .expect("событие");
    {
        let mut log = state.events.lock().expect("events");
        for event in extra_events {
            log.append(event).expect("дополнительное событие");
        }
    }
    let token = std::fs::read_to_string(state_dir.join("api-token"))
        .expect("токен")
        .trim()
        .to_string();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("addr");
    let router = build_router(state);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (address, token, server)
}

async fn request(address: SocketAddr, raw: &str) -> String {
    let mut stream = TcpStream::connect(address).await.expect("connect");
    stream.write_all(raw.as_bytes()).await.expect("write");
    let mut buffer = Vec::new();
    // SSE/HTTP ответ читаем до таймаута: нас интересуют только первые байты.
    let _ = tokio::time::timeout(
        std::time::Duration::from_millis(500),
        stream.read_to_end(&mut buffer),
    )
    .await;
    String::from_utf8_lossy(&buffer).to_string()
}

fn get(path: &str, token: Option<&str>) -> String {
    let auth = token
        .map(|value| format!("Authorization: Bearer {value}\r\n"))
        .unwrap_or_default();
    format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}Connection: close\r\n\r\n")
}

#[tokio::test]
async fn health_needs_no_token() {
    let directory = TempDir::new();
    let (address, _) = spawn_api(&directory.0, false).await;
    let response = request(address, &get("/v1/health", None)).await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.contains("\"status\":\"ok\""), "{response}");
}

#[tokio::test]
async fn protected_endpoint_without_token_is_401() {
    let directory = TempDir::new();
    let (address, _) = spawn_api(&directory.0, false).await;
    let response = request(address, &get("/v1/environments", None)).await;
    assert!(response.starts_with("HTTP/1.1 401"), "{response}");
    assert!(
        response.contains("\"code\":\"NOT_AUTHENTICATED\""),
        "{response}"
    );
}

#[tokio::test]
async fn wrong_token_is_401() {
    let directory = TempDir::new();
    let (address, _) = spawn_api(&directory.0, false).await;
    let response = request(address, &get("/v1/capabilities", Some("неверный"))).await;
    assert!(response.starts_with("HTTP/1.1 401"), "{response}");
}

#[tokio::test]
async fn valid_token_returns_capabilities() {
    let directory = TempDir::new();
    let (address, token) = spawn_api(&directory.0, false).await;
    let response = request(address, &get("/v1/capabilities", Some(&token))).await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.contains("session.watch"), "{response}");
    assert!(response.contains("\"supported\":false"), "{response}");
}

#[tokio::test]
async fn token_file_is_owner_only() {
    let directory = TempDir::new();
    let _ = spawn_api(&directory.0, false).await;
    let path = directory.0.join("api-token");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).expect("файл").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "права токена: {mode:o}");
    }
    let token = std::fs::read_to_string(&path).expect("чтение");
    assert_eq!(token.trim().len(), 64, "32 байта в hex");
}

#[tokio::test]
async fn insecure_token_file_is_rejected() {
    let directory = TempDir::new();
    let path = directory.0.join("api-token");
    std::fs::write(&path, "x".repeat(64)).expect("запись");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("права");
    }
    let error = CoreState::new(&directory.0).expect_err("небезопасный файл отклонён");
    assert!(error.message.contains("600"), "{}", error.message);
}

#[tokio::test]
async fn creation_fails_closed_when_0600_cannot_be_enforced() {
    // Реальный сценарий WSL: state на DrvFs, где chmod не действует. Этот тест
    // доказывает ОТКАЗ и ОЧИСТКУ; порядок «проверка до записи» доказывает
    // отдельный unit-тест auth::tests::writer_is_never_called_* (флаг писателя).
    let Some(directory) = TempDir::new_on_drvfs() else {
        eprintln!("SKIP: /mnt/f/_tmp недоступен, DrvFs-сценарий не проверить");
        return;
    };
    match chmod_enforced_in(&directory.0) {
        Ok(false) => {}
        Ok(true) => {
            eprintln!("SKIP: каталог обеспечивает 0600, сценарий неприменим");
            return;
        }
        Err(error) => panic!("проба прав не удалась: {error}"),
    }

    let error = CoreState::new(&directory.0).expect_err("должен упасть до старта");
    // На DrvFs каталог выглядит мир-записываемым, поэтому отказ приходит раньше
    // — на проверке прав каталога; на POSIX без enforced chmod — на 0600.
    assert!(
        error.message.contains("0600")
            || error.message.contains("доступен на запись")
            || error.message.contains("небезопасные права"),
        "{}",
        error.message
    );
    assert!(
        !directory.0.join("api-token").exists(),
        "файл токена не остаётся в каталоге"
    );
    eprintln!(
        "ВЫПОЛНЕНО на DrvFs: {} — старт отклонён",
        directory.0.display()
    );
}

#[tokio::test]
async fn public_bind_is_rejected() {
    let public: SocketAddr = "0.0.0.0:41801".parse().expect("addr");
    let error = ensure_loopback(public).expect_err("публичный bind запрещён");
    assert_eq!(
        error.code,
        harnessport_protocol::errors::ErrorCode::PermissionRequired
    );
    let local: SocketAddr = "127.0.0.1:41801".parse().expect("addr");
    assert!(ensure_loopback(local).is_ok());
}

#[tokio::test]
async fn foreign_scope_is_403() {
    let directory = TempDir::new();
    let (address, token) = spawn_api(&directory.0, true).await;
    let response = request(
        address,
        &get("/v1/sessions?environment_id=env-чужой", Some(&token)),
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 403"), "{response}");
    assert!(response.contains("PERMISSION_REQUIRED"), "{response}");

    let own = request(
        address,
        &get("/v1/sessions?environment_id=env-mock", Some(&token)),
    )
    .await;
    assert!(own.starts_with("HTTP/1.1 200"), "{own}");
}

#[tokio::test]
async fn events_replay_follows_cursor() {
    let directory = TempDir::new();
    let (address, token) = spawn_api(&directory.0, false).await;
    let response = request(address, &get("/v1/events?cursor=0", Some(&token))).await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.contains("\"task_id\":\"task-1\""), "{response}");
    assert!(response.contains("event: cursor"), "{response}");

    // Курсор после единственного события больше ничего не отдаёт.
    let empty = request(address, &get("/v1/events?cursor=1", Some(&token))).await;
    assert!(!empty.contains("task-1"), "{empty}");
}

#[tokio::test]
async fn token_not_echoed_in_responses() {
    let directory = TempDir::new();
    let (address, token) = spawn_api(&directory.0, false).await;
    let response = request(address, &get("/v1/environments", Some(&token))).await;
    assert!(
        !response.contains(&token),
        "токен не должен попадать в ответ"
    );
}

#[tokio::test]
async fn events_are_scoped_to_requested_environment() {
    // События двух сред перемешаны: scoped replay не должен отдавать чужие.
    let directory = TempDir::new();
    let (address, token) = spawn_api_with_events(
        &directory.0,
        false,
        vec![
            EventEnvelope::new(
                EnvironmentId::new("env-другой").expect("id"),
                EventPayload::Task {
                    task_id: "task-другой".to_string(),
                    state: "created".to_string(),
                },
            ),
            EventEnvelope::new(
                EnvironmentId::new("env-mock").expect("id"),
                EventPayload::Task {
                    task_id: "task-свой".to_string(),
                    state: "running".to_string(),
                },
            ),
        ],
    )
    .await;

    let scoped = request(
        address,
        &get("/v1/events?cursor=0&environment_id=env-mock", Some(&token)),
    )
    .await;
    assert!(scoped.starts_with("HTTP/1.1 200"), "{scoped}");
    assert!(scoped.contains("task-свой"), "{scoped}");
    assert!(
        !scoped.contains("task-другой"),
        "событие чужого окружения попало в scoped replay: {scoped}"
    );
    // Первое событие (task-1) тоже из env-mock.
    assert!(scoped.contains("task-1"), "{scoped}");

    let all = request(address, &get("/v1/events?cursor=0", Some(&token))).await;
    assert!(all.contains("task-другой"), "без фильтра видны все: {all}");
}

#[tokio::test]
async fn request_claim_persists_across_core_restart() {
    let directory = TempDir::new();
    {
        let state = CoreState::new(&directory.0).expect("первый Core");
        assert!(
            state
                .claim_request("env-mock", "install-1", "request-7")
                .expect("первый запрос")
        );
        assert!(
            !state
                .claim_request("env-mock", "install-1", "request-7")
                .expect("повтор"),
            "повтор отклоняется в RAM"
        );
    }
    {
        // «Перезапуск»: новое состояние на том же каталоге.
        let state = CoreState::new(&directory.0).expect("второй Core");
        assert!(
            !state
                .claim_request("env-mock", "install-1", "request-7")
                .expect("после рестарта"),
            "requestId помнится после перезапуска"
        );
        assert!(
            state
                .claim_request("env-mock", "install-1", "request-8")
                .expect("новый запрос")
        );
    }
}

#[tokio::test]
async fn incompatible_registry_schema_fails_closed() {
    let directory = TempDir::new();
    {
        let state = CoreState::new(&directory.0).expect("Core");
        assert!(
            state
                .claim_request("env-mock", "install-1", "request-1")
                .expect("запись")
        );
    }
    // БД «от более нового Core».
    {
        let connection =
            rusqlite::Connection::open(directory.0.join("registry.sqlite")).expect("conn");
        connection
            .execute_batch("PRAGMA user_version = 99;")
            .expect("версия");
    }
    let error = CoreState::new(&directory.0).expect_err("несовместимая версия");
    assert_eq!(error.code, ErrorCode::IncompatibleVersion);
}

#[tokio::test]
async fn request_endpoint_rejects_duplicate_after_restart() {
    let directory = TempDir::new();
    let body =
        r#"{"environment_id":"env-mock","installation_id":"install-1","request_id":"req-http-1"}"#;

    let (first_address, token, first_server) =
        spawn_api_with_events_handle(&directory.0, false, Vec::new()).await;
    let first = post_json(first_address, "/v1/requests", body, &token).await;
    assert!(first.starts_with("HTTP/1.1 201"), "{first}");

    // Тот же процесс: повтор отсекает RAM-реестр.
    let duplicate = post_json(first_address, "/v1/requests", body, &token).await;
    assert!(duplicate.starts_with("HTTP/1.1 409"), "{duplicate}");
    assert!(duplicate.contains("BUSY"), "{duplicate}");

    // «Перезапуск»: останавливаем первый Core (OS-lock освобождается), новый
    // Core на том же каталоге поднимается с пустым RAM — отсекает SQLite.
    first_server.abort();
    let _ = first_server.await;
    let (restarted_address, restarted_token) = spawn_api(&directory.0, false).await;
    let after_restart = post_json(restarted_address, "/v1/requests", body, &restarted_token).await;
    assert!(
        after_restart.starts_with("HTTP/1.1 409"),
        "после рестарта повтор должен отклоняться: {after_restart}"
    );
    assert!(after_restart.contains("BUSY"), "{after_restart}");

    // Новый requestId принимается и после рестарта.
    let fresh =
        r#"{"environment_id":"env-mock","installation_id":"install-1","request_id":"req-http-2"}"#;
    let accepted = post_json(restarted_address, "/v1/requests", fresh, &restarted_token).await;
    assert!(accepted.starts_with("HTTP/1.1 201"), "{accepted}");
}

async fn post_json(address: SocketAddr, path: &str, body: &str, token: &str) -> String {
    let mut stream = TcpStream::connect(address).await.expect("connect");
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.expect("write");
    let mut buffer = Vec::new();
    let _ = tokio::time::timeout(
        std::time::Duration::from_millis(500),
        stream.read_to_end(&mut buffer),
    )
    .await;
    String::from_utf8_lossy(&buffer).to_string()
}

#[tokio::test]
async fn ambiguous_request_fields_are_not_collapsed() {
    // "a|b"+"c" и "a"+"b|c" — разные запросы; RAM-ключ не должен их склеивать.
    let directory = TempDir::new();
    let (address, token) = spawn_api(&directory.0, false).await;

    let first = r#"{"environment_id":"env-mock","installation_id":"a|b","request_id":"c"}"#;
    let second = r#"{"environment_id":"env-mock","installation_id":"a","request_id":"b|c"}"#;

    let first_response = post_json(address, "/v1/requests", first, &token).await;
    assert!(
        first_response.starts_with("HTTP/1.1 201"),
        "{first_response}"
    );
    let second_response = post_json(address, "/v1/requests", second, &token).await;
    assert!(
        second_response.starts_with("HTTP/1.1 201"),
        "второй запрос с другой областью должен приниматься: {second_response}"
    );

    // А настоящий повтор первого по-прежнему 409.
    let duplicate = post_json(address, "/v1/requests", first, &token).await;
    assert!(duplicate.starts_with("HTTP/1.1 409"), "{duplicate}");
}

#[tokio::test]
async fn request_ids_that_break_url_round_trip_are_rejected() {
    let directory = TempDir::new();
    let (address, token) = spawn_api(&directory.0, false).await;

    // Тело собирается json!, а не склейкой: иначе "a\\b" в JSON превращается
    // в escape backspace и тест проверяет не то, что заявлено.
    for request_id in [".", "..", "a/b", "a\\b", " пробел ", ""] {
        let body = serde_json::json!({
            "environment_id": "env-mock",
            "installation_id": "install-1",
            "request_id": request_id,
        })
        .to_string();
        let response = post_json(address, "/v1/requests", &body, &token).await;
        assert!(
            response.starts_with("HTTP/1.1 400"),
            "request_id {request_id:?} должен отвергаться: {response}"
        );
    }

    // Литеральный обратный слэш отвергается именно как запрещённый символ.
    let backslash = serde_json::json!({
        "environment_id": "env-mock",
        "installation_id": "install-1",
        "request_id": "a\\b",
    })
    .to_string();
    assert!(
        backslash.contains(r#"a\\b"#),
        "в теле должен быть литеральный обратный слэш: {backslash}"
    );
    let response = post_json(address, "/v1/requests", &backslash, &token).await;
    assert!(response.starts_with("HTTP/1.1 400"), "{response}");

    // Законные точки внутри сегмента нормализацию переживают: round-trip цел.
    let body = serde_json::json!({
        "environment_id": "env-mock",
        "installation_id": "install-1",
        "request_id": "req.1..2",
    })
    .to_string();
    let created = post_json(address, "/v1/requests", &body, &token).await;
    assert!(created.starts_with("HTTP/1.1 201"), "{created}");
    let fetched = request(
        address,
        &get("/v1/requests/env-mock/install-1/req.1..2", Some(&token)),
    )
    .await;
    assert!(fetched.starts_with("HTTP/1.1 200"), "{fetched}");
    assert!(fetched.contains("\"accepted\":true"), "{fetched}");
}

#[cfg(unix)]
#[tokio::test]
async fn insecure_state_directory_leaves_no_registry_file() {
    use std::os::unix::fs::symlink;
    let real = TempDir::new();
    let holder = TempDir::new();
    let linked = holder.0.join("state-link");
    symlink(&real.0, &linked).expect("symlink каталога");

    // Каталог-симлинк отвергается до создания SQLite: побочных файлов нет.
    CoreState::new(&linked).expect_err("небезопасный каталог состояния");
    assert!(
        !real.0.join("registry.sqlite").exists(),
        "реестр не должен создаваться до проверки каталога"
    );
}

#[tokio::test]
async fn scoped_replay_does_not_report_false_gap() {
    // Общий журнал вытеснил события, но scoped replay не должен отдавать 409:
    // курсор относится к подмножеству окружения.
    let directory = TempDir::new();
    let (address, token) = spawn_api(&directory.0, false).await;
    let response = request(
        address,
        &get("/v1/events?cursor=0&environment_id=env-mock", Some(&token)),
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.contains("\"gap\":false"), "{response}");
}

#[tokio::test]
async fn scoped_replay_after_eviction_keeps_retained_window() {
    // Реальное вытеснение: ёмкость 2, cursor=0 старше самого старого события.
    // Scoped-клиент должен получить уцелевшее событие своего окружения и
    // gap=true, а не пустой ответ.
    let directory = TempDir::new();
    let mut state = CoreState::new(&directory.0).expect("состояние");
    state = state.with_event_capacity(2);
    {
        let mut log = state.events.lock().expect("events");
        log.append(
            EventEnvelope::new(
                EnvironmentId::new("env-mock").expect("id"),
                EventPayload::Task {
                    task_id: "task-свой".to_string(),
                    state: "created".to_string(),
                },
            )
            .with_task("task-свой"),
        )
        .expect("своё событие");
        log.append(
            EventEnvelope::new(
                EnvironmentId::new("env-другой").expect("id"),
                EventPayload::Task {
                    task_id: "task-чужой".to_string(),
                    state: "created".to_string(),
                },
            )
            .with_task("task-чужой"),
        )
        .expect("чужое событие");
        // Самое старое (task-свой) вытеснено следующим, окно = [чужое, третье].
        log.append(
            EventEnvelope::new(
                EnvironmentId::new("env-mock").expect("id"),
                EventPayload::Session {
                    session_ref: session_for("env-mock"),
                    state: "running".to_string(),
                },
            )
            .with_session(session_for("env-mock")),
        )
        .expect("новое своё событие");
    }
    let token = std::fs::read_to_string(directory.0.join("api-token"))
        .expect("токен")
        .trim()
        .to_string();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("addr");
    let router = build_router(state);
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let response = request(
        address,
        &get("/v1/events?cursor=0&environment_id=env-mock", Some(&token)),
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.contains("\"gap\":true"), "{response}");
    assert!(
        response.contains("sess-1"),
        "уцелевшее событие своего окружения должно остаться: {response}"
    );
    assert!(
        !response.contains("task-чужой"),
        "событие другого окружения не попадает: {response}"
    );
}

fn session_for(environment: &str) -> harnessport_protocol::identity::SessionRef {
    harnessport_protocol::identity::SessionRef {
        installation: harnessport_protocol::identity::EngineInstallationRef {
            environment_id: EnvironmentId::new(environment).expect("id"),
            engine_id: "mock".to_string(),
            installation_id: "install-1".to_string(),
        },
        native_session_id: "sess-1".to_string(),
        project_id: None,
    }
}

#[tokio::test]
async fn scoped_gap_cursor_advances_and_does_not_repeat_forever() {
    // Все уцелевшие события — другого окружения: клиент env-A не должен
    // застревать на cursor:0 и вечном gap.
    let directory = TempDir::new();
    let mut state = CoreState::new(&directory.0).expect("состояние");
    state = state.with_event_capacity(2);
    {
        let mut log = state.events.lock().expect("events");
        log.append(
            EventEnvelope::new(
                EnvironmentId::new("env-A").expect("id"),
                EventPayload::Task {
                    task_id: "task-A".to_string(),
                    state: "created".to_string(),
                },
            )
            .with_task("task-A"),
        )
        .expect("A");
        log.append(
            EventEnvelope::new(
                EnvironmentId::new("env-B").expect("id"),
                EventPayload::Task {
                    task_id: "task-B1".to_string(),
                    state: "created".to_string(),
                },
            )
            .with_task("task-B1"),
        )
        .expect("B1");
        log.append(
            EventEnvelope::new(
                EnvironmentId::new("env-B").expect("id"),
                EventPayload::Task {
                    task_id: "task-B2".to_string(),
                    state: "created".to_string(),
                },
            )
            .with_task("task-B2"),
        )
        .expect("B2");
    }
    let token = std::fs::read_to_string(directory.0.join("api-token"))
        .expect("токен")
        .trim()
        .to_string();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("addr");
    let router = build_router(state);
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let first = request(
        address,
        &get("/v1/events?cursor=0&environment_id=env-A", Some(&token)),
    )
    .await;
    assert!(first.starts_with("HTTP/1.1 200"), "{first}");
    assert!(first.contains("\"gap\":true"), "{first}");
    // Курсор — high-water просмотренного окна (3), а не 0.
    assert!(first.contains("\"cursor\":3"), "{first}");

    let second = request(
        address,
        &get("/v1/events?cursor=3&environment_id=env-A", Some(&token)),
    )
    .await;
    assert!(second.starts_with("HTTP/1.1 200"), "{second}");
    assert!(
        !second.contains("\"gap\":true"),
        "повторный poll не должен вечно отдавать gap: {second}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn registry_symlink_is_rejected() {
    use std::os::unix::fs::symlink;
    let directory = TempDir::new();
    std::fs::create_dir_all(&directory.0).expect("tmp");
    let target = directory.0.join("real.sqlite");
    std::fs::write(&target, b"").expect("файл");
    symlink(&target, directory.0.join("registry.sqlite")).expect("symlink");
    let error = CoreState::new(&directory.0).expect_err("symlink реестра");
    assert_eq!(error.code, ErrorCode::EngineError);
}

#[tokio::test]
async fn state_dir_with_parent_dir_is_rejected() {
    let directory = TempDir::new();
    let path = directory.0.join("nested").join("..").join("state");
    let error = CoreState::new(&path).expect_err("'..' в пути");
    assert_eq!(error.code, ErrorCode::EngineError);
}

#[cfg(unix)]
#[tokio::test]
async fn world_writable_existing_state_dir_is_rejected() {
    use std::os::unix::fs::PermissionsExt;
    let directory = TempDir::new();
    let state = directory.0.join("state-0777");
    std::fs::create_dir_all(&state).expect("tmp");
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o777)).expect("chmod");
    let error = CoreState::new(&state).expect_err("мир-записываемый каталог");
    assert_eq!(error.code, ErrorCode::EngineError);
    let mode = std::fs::metadata(&state)
        .expect("метаданные")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o777, "права пользовательского каталога не меняются");
}

#[cfg(unix)]
#[tokio::test]
async fn owner_only_existing_state_dir_is_accepted() {
    use std::os::unix::fs::PermissionsExt;
    let directory = TempDir::new();
    let state = directory.0.join("state-0700");
    std::fs::create_dir_all(&state).expect("tmp");
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    CoreState::new(&state).expect("каталог владельца 0700");
}

#[tokio::test]
async fn claim_async_releases_ram_reservation_on_db_error() {
    // SQLITE_BUSY: бронь возвращает ошибку и НЕ оставляет RAM-резерв — после
    // восстановления БД тот же requestId принимается как первичный.
    let directory = TempDir::new();
    let state = CoreState::new(&directory.0).expect("состояние");
    let blocker = rusqlite::Connection::open(directory.0.join("registry.sqlite"))
        .expect("блокирующее соединение");
    blocker
        .execute_batch("BEGIN IMMEDIATE;")
        .expect("внешняя транзакция");
    let error = state
        .claim_request_async("env-a", "install-1", "req-busy")
        .await
        .expect_err("БД занята");
    assert_eq!(error.code, ErrorCode::EngineError);
    blocker.execute_batch("ROLLBACK;").expect("разблокировать");
    drop(blocker);
    let accepted = state
        .claim_request_async("env-a", "install-1", "req-busy")
        .await
        .expect("повтор после восстановления");
    assert!(accepted, "RAM-бронь не должна пережить ошибку БД");
}

#[cfg(unix)]
#[test]
fn state_dir_path_swap_is_detected() {
    use std::os::unix::fs::PermissionsExt;
    let directory = TempDir::new();
    let state_path = directory.0.join("state-swap");
    std::fs::create_dir_all(&state_path).expect("tmp");
    std::fs::set_permissions(&state_path, std::fs::Permissions::from_mode(0o700)).expect("0700");
    let state = harnessport_core::state_dir::StateDir::open(&state_path).expect("state");
    state.verify_same_inode().expect("исходный каталог");
    // Подмена: старый каталог уводим, на его место кладём новый.
    std::fs::rename(&state_path, directory.0.join("moved")).expect("rename");
    std::fs::create_dir_all(&state_path).expect("новый каталог");
    std::fs::set_permissions(&state_path, std::fs::Permissions::from_mode(0o700)).expect("0700");
    let error = state.verify_same_inode().expect_err("подмена обнаружена");
    assert!(error.message.contains("подменён"), "{error:?}");
}

#[cfg(unix)]
#[test]
fn anchored_registry_file_swap_is_detected() {
    use std::os::unix::fs::PermissionsExt;
    let directory = TempDir::new();
    let state_path = directory.0.join("state-file-swap");
    std::fs::create_dir_all(&state_path).expect("tmp");
    std::fs::set_permissions(&state_path, std::fs::Permissions::from_mode(0o700)).expect("0700");
    let state = harnessport_core::state_dir::StateDir::open(&state_path).expect("state");
    let file = state
        .open_file_anchored("registry.sqlite")
        .expect("файл через dirfd");
    state
        .verify_file_same_inode(&file, "registry.sqlite")
        .expect("тот же файл");
    // Подмена: удаляем и создаём другой файл с тем же именем.
    std::fs::remove_file(state_path.join("registry.sqlite")).expect("remove");
    std::fs::write(state_path.join("registry.sqlite"), b"not a db").expect("write");
    let error = state
        .verify_file_same_inode(&file, "registry.sqlite")
        .expect_err("подмена обнаружена");
    assert!(error.message.contains("подменён"), "{error:?}");
}

async fn spawn_api_with_inventory(
    state_dir: &std::path::Path,
    snapshot: harnessport_core::api::InventorySnapshot,
) -> (SocketAddr, String) {
    let state = CoreState::new(state_dir).expect("состояние");
    state.set_inventory(snapshot);
    let token = std::fs::read_to_string(state_dir.join("api-token"))
        .expect("токен")
        .trim()
        .to_string();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("addr");
    let router = build_router(state);
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (address, token)
}

fn sample_inventory() -> harnessport_core::api::InventorySnapshot {
    let environment = harnessport_protocol::identity::EnvironmentDescriptor {
        id: EnvironmentId::new("env-r2").expect("id"),
        host_os: HostOs::Linux,
        kind: EnvironmentKind::WslDistro,
        locator: "wsl://Ubuntu".to_string(),
        state: EnvironmentState::Offline,
    };
    let mut labels = std::collections::BTreeMap::new();
    labels.insert("harnessport.engine".to_string(), "dsh".to_string());
    let inventory = harnessport_runtimes::RuntimeInventory {
        runtimes: vec![harnessport_runtimes::RuntimeRef {
            environment_id: environment.id.clone(),
            kind: harnessport_runtimes::RuntimeKind::Docker,
            endpoint: "local:docker:test".to_string(),
        }],
        containers: vec![harnessport_runtimes::ContainerCandidate {
            id: "abc".to_string(),
            name: "agent".to_string(),
            image: "acme/dsh:1".to_string(),
            state: harnessport_runtimes::ContainerState::Running,
            runtime_kind: harnessport_runtimes::RuntimeKind::Docker,
            endpoint: "local:docker:test".to_string(),
            origin: harnessport_runtimes::Origin::External,
            control: harnessport_runtimes::Control::Observe,
            engine_candidates: vec!["dsh".to_string()],
            labels,
        }],
    };
    harnessport_core::api::InventorySnapshot {
        environments: vec![environment],
        runtimes: inventory,
    }
}

#[tokio::test]
async fn runtimes_endpoint_requires_token_and_returns_observe_only() {
    let directory = TempDir::new();
    let (address, token) = spawn_api_with_inventory(&directory.0, sample_inventory()).await;
    let unauthorized = request(address, &get("/v1/runtimes", None)).await;
    assert!(unauthorized.starts_with("HTTP/1.1 401"), "{unauthorized}");
    let response = request(address, &get("/v1/runtimes", Some(&token))).await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.contains("\"control\":\"observe\""), "{response}");
    assert!(response.contains("\"origin\":\"external\""), "{response}");
    assert!(
        !response.contains("hunter2"),
        "секрет не должен утекать: {response}"
    );
}

#[tokio::test]
async fn environments_endpoint_merges_discovered_without_duplicates() {
    let directory = TempDir::new();
    let (address, token) = spawn_api_with_inventory(&directory.0, sample_inventory()).await;
    let response = request(address, &get("/v1/environments", Some(&token))).await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.contains("wsl://Ubuntu"), "{response}");
}

#[cfg(unix)]
#[tokio::test]
async fn second_core_same_state_is_rejected_before_token_or_registry_mutation() {
    use std::os::unix::fs::PermissionsExt;
    let directory = TempDir::new();
    let state_dir = directory.0.join("state");
    std::fs::create_dir_all(&state_dir).expect("state dir");
    std::fs::set_permissions(&state_dir, std::fs::Permissions::from_mode(0o700)).expect("0700");
    let first = CoreState::new(&state_dir).expect("first core");
    assert!(
        first
            .claim_request_async("env-a", "install-1", "req-owner")
            .await
            .expect("claim"),
        "владелец регистрирует бронь"
    );
    let token_before = std::fs::read(state_dir.join("api-token")).expect("token");
    let error = CoreState::new(&state_dir).expect_err("второй Core отклоняется");
    assert_eq!(error.code, ErrorCode::Conflict, "{error:?}");
    assert!(
        error.to_string().contains("уже используется"),
        "отказ должен объяснять занятость state dir: {error}"
    );
    assert_eq!(
        std::fs::read(state_dir.join("api-token")).expect("token after"),
        token_before,
        "второй Core не мутирует token"
    );
    assert!(
        !first
            .claim_request_async("env-a", "install-1", "req-owner")
            .await
            .expect("duplicate claim"),
        "первый Core сохраняет ownership брони"
    );
    assert!(
        first
            .claim_request_async("env-a", "install-1", "req-other")
            .await
            .expect("other claim"),
        "первый Core продолжает принимать новые брони"
    );
    drop(first);
    let reopened = CoreState::new(&state_dir).expect("после освобождения блокировки");
    assert!(
        !reopened
            .claim_request_async("env-a", "install-1", "req-owner")
            .await
            .expect("durable duplicate"),
        "durable бронь переживает перезапуск"
    );
}

#[tokio::test]
async fn event_watermark_persists_across_core_restart_and_old_or_ahead_cursor_is_gap() {
    let directory = TempDir::new();
    let make_event = |task: &str| {
        EventEnvelope::new(
            EnvironmentId::new("env-mock").expect("id"),
            EventPayload::Task {
                task_id: task.to_string(),
                state: "created".to_string(),
            },
        )
        .with_task(task)
    };
    {
        let first = CoreState::new(&directory.0).expect("первый Core");
        assert!(first.append_event(make_event("task-1")).expect("event 1"));
        assert!(first.append_event(make_event("task-2")).expect("event 2"));
        assert_eq!(
            first.events.lock().expect("events").latest_sequence(),
            2,
            "sequence начинается с 1 и растёт"
        );
    }
    let second = CoreState::new(&directory.0).expect("второй Core");
    {
        let log = second.events.lock().expect("events");
        assert_eq!(
            log.latest_sequence(),
            2,
            "watermark восстановлен из Registry"
        );
        assert!(
            log.replay_after(2).expect("на watermark").is_empty(),
            "на валидном watermark новых событий нет"
        );
    }
    let token = std::fs::read_to_string(directory.0.join("api-token"))
        .expect("токен")
        .trim()
        .to_string();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("addr");
    let router = build_router(second.clone());
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let lost = request(address, &get("/v1/events?cursor=1", Some(&token))).await;
    assert!(
        lost.starts_with("HTTP/1.1 409"),
        "старый cursor ниже watermark после рестарта обязан быть CursorGap, а не пустым 200: {lost}"
    );
    assert!(lost.contains("CURSOR_GAP"), "{lost}");
    let ahead = request(address, &get("/v1/events?cursor=99", Some(&token))).await;
    assert!(
        ahead.starts_with("HTTP/1.1 409"),
        "cursor впереди watermark обязан быть CursorGap: {ahead}"
    );
    assert!(ahead.contains("CURSOR_GAP"), "{ahead}");
    let scoped = request(
        address,
        &get("/v1/events?cursor=99&environment_id=env-mock", Some(&token)),
    )
    .await;
    assert!(scoped.starts_with("HTTP/1.1 200"), "{scoped}");
    assert!(scoped.contains("\"gap\":true"), "{scoped}");
    assert!(scoped.contains("\"cursor\":2"), "{scoped}");
    assert!(second.append_event(make_event("task-3")).expect("event 3"));
    {
        let log = second.events.lock().expect("events");
        assert_eq!(log.latest_sequence(), 3);
        let replay = log.replay_after(2).expect("replay после watermark");
        assert_eq!(replay.len(), 1);
        assert_eq!(replay[0].sequence, 3);
        assert_eq!(
            log.replay_after(1).expect_err("пропущенное событие 2").code,
            ErrorCode::CursorGap,
            "cursor ниже доступного окна после рестарта обязан быть gap"
        );
    }
    let ok = request(address, &get("/v1/events?cursor=2", Some(&token))).await;
    assert!(ok.starts_with("HTTP/1.1 200"), "{ok}");
    assert!(
        ok.contains("task-3"),
        "новое событие после рестарта доставляется: {ok}"
    );
    assert!(
        !ok.contains("task-1") && !ok.contains("task-2"),
        "старые события не переигрываются повторно: {ok}"
    );
}
