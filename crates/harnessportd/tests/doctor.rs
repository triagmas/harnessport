type CliCall = (String, Vec<String>);

#[derive(Clone)]
struct FakeCli {
    /// (executable, arguments) раздельно: аргумент не выдаёт себя за exe.
    calls: std::sync::Arc<std::sync::Mutex<Vec<CliCall>>>,
}

#[async_trait::async_trait]
impl harnessport_environments::command::CommandRunner for FakeCli {
    async fn run(
        &self,
        executable: &std::path::Path,
        argv: &[std::ffi::OsString],
        _timeout: std::time::Duration,
        _max_bytes: usize,
    ) -> Result<
        harnessport_environments::command::CommandOutput,
        harnessport_protocol::errors::PortError,
    > {
        self.calls.lock().expect("calls").push((
            executable.display().to_string(),
            argv.iter()
                .map(|value| value.to_string_lossy().into_owned())
                .collect(),
        ));
        Err(harnessport_protocol::errors::PortError::new(
            harnessport_protocol::errors::ErrorCode::NotInstalled,
            "fake cli",
        ))
    }
}

#[cfg(unix)]
#[tokio::test]
async fn refresh_with_fake_runner_is_hermetic() {
    let directory = std::env::temp_dir().join(format!(
        "harnessport-r2-hermetic-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("время")
            .as_nanos()
    ));
    std::fs::create_dir_all(&directory).expect("tmp");
    let state = core_state_with_environment(&directory.join("state"));
    let fake = FakeCli {
        calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
    };
    harnessportd::refresh_inventory_with_runner(&state, fake.clone(), None)
        .await
        .expect("refresh");
    assert!(
        !fake.calls.lock().expect("calls").is_empty(),
        "runtime CLI вызывался через fake"
    );
    assert!(
        state.inventory_snapshot().runtimes.runtimes.is_empty(),
        "fake NotInstalled не даёт runtime"
    );
    let _ = std::fs::remove_dir_all(&directory);
}
#[tokio::test]
async fn doctor_report_is_read_only_and_lists_platforms() {
    let fake = FakeCli {
        calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
    };
    let report = harnessportd::doctor_report_with_runner(
        Vec::new(),
        true,
        fake.clone(),
        Some(std::path::PathBuf::from("/run/podman/podman.sock")),
    )
    .await
    .expect("doctor");
    assert_eq!(report["readOnly"], true);
    assert!(report["environments"].as_array().expect("envs").len() <= 1);
    assert!(report["engineCandidates"].is_array());
    let runtimes = report["runtimes"].as_array().expect("runtimes");
    assert_eq!(runtimes.len(), 2, "docker и podman опрашиваются отдельно");
    for runtime in runtimes {
        assert_eq!(
            runtime["status"], "not_installed",
            "fake runner не должен давать available"
        );
    }
    assert!(
        !fake.calls.lock().expect("calls").is_empty(),
        "CLI вызывался через fake"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn daemon_startup_populates_inventory() {
    use std::os::unix::fs::PermissionsExt;
    let directory = std::env::temp_dir().join(format!(
        "harnessport-r2-daemon-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&directory).expect("state dir");
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    let state = harnessport_core::api::CoreState::new(&directory).expect("state");
    let fake = FakeCli {
        calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
    };
    harnessportd::refresh_inventory_with_runner(&state, fake, None)
        .await
        .expect("inventory");
    let snapshot = state.inventory_snapshot();
    assert!(
        snapshot
            .environments
            .iter()
            .any(|environment| environment.locator.starts_with("host://")),
        "обычный старт демона должен заполнить среды"
    );
    let _ = std::fs::remove_dir_all(&directory);
}

#[cfg(unix)]
fn core_state_with_environment(directory: &std::path::Path) -> harnessport_core::api::CoreState {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(directory).expect("state dir");
    std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    let state = harnessport_core::api::CoreState::new(directory).expect("state");
    state.set_inventory(harnessport_core::api::InventorySnapshot {
        environments: vec![harnessport_protocol::identity::EnvironmentDescriptor {
            id: harnessport_protocol::identity::EnvironmentId::new("env-test").expect("id"),
            host_os: harnessport_protocol::identity::HostOs::Linux,
            kind: harnessport_protocol::identity::EnvironmentKind::Host,
            locator: "host://linux-test".to_string(),
            state: harnessport_protocol::identity::EnvironmentState::Online,
        }],
        runtimes: harnessport_runtimes::RuntimeInventory::default(),
    });
    state
}

#[cfg(windows)]
fn core_state_with_environment(directory: &std::path::Path) -> harnessport_core::api::CoreState {
    let state = harnessport_core::api::CoreState::new(directory).expect("state");
    state.set_inventory(harnessport_core::api::InventorySnapshot {
        environments: vec![harnessport_protocol::identity::EnvironmentDescriptor {
            id: harnessport_protocol::identity::EnvironmentId::new("env-test").expect("id"),
            host_os: harnessport_protocol::identity::HostOs::Windows,
            kind: harnessport_protocol::identity::EnvironmentKind::Host,
            locator: "host://windows-test".to_string(),
            state: harnessport_protocol::identity::EnvironmentState::Online,
        }],
        runtimes: harnessport_runtimes::RuntimeInventory::default(),
    });
    state
}

#[cfg(unix)]
#[tokio::test]
async fn production_connect_runs_real_helper_handshake() {
    use std::os::unix::fs::PermissionsExt;
    let directory =
        std::env::temp_dir().join(format!("harnessport-r2-connect-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("tmp");
    let helper = directory.join("fake-connector");
    std::fs::write(
        &helper,
        "#!/bin/sh\nread line\nprintf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":\"1\",\"methods\":[\"initialize\"]}}'\n",
    )
    .expect("write helper");
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    let grant = harnessport_environments::wsl::ConnectorGrant {
        environment_id: harnessport_protocol::identity::EnvironmentId::new("env-test").expect("id"),
        allow_connect: true,
        allow_boot: false,
        trusted_helper_roots: vec![directory.clone()],
    };
    let state = core_state_with_environment(&directory.join("state"));
    let info = harnessportd::connect_environment(&state, &grant, &helper)
        .await
        .expect("production connect");
    assert_eq!(state.connectors.len(), 1, "сессия привязана к среде");
    let duplicate = harnessportd::connect_environment(&state, &grant, &helper)
        .await
        .expect_err("повторный connect той же среды");
    assert!(duplicate.message.contains("уже активна"), "{duplicate}");
    assert_eq!(state.connectors.len(), 1, "второй child не остался");
    harnessportd::disconnect_environment(&state, &grant.environment_id)
        .await
        .expect("disconnect");
    assert!(state.connectors.is_empty(), "слот освобождён");
    assert_eq!(info["result"]["protocolVersion"], "1");
    let _ = std::fs::remove_dir_all(&directory);
}

#[cfg(unix)]
#[tokio::test]
async fn connect_denied_grant_or_untrusted_helper_never_spawns() {
    use std::os::unix::fs::PermissionsExt;
    let directory =
        std::env::temp_dir().join(format!("harnessport-r2-deny-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("tmp");
    let helper = directory.join("fake-connector");
    std::fs::write(&helper, "#!/bin/sh\nread line\nprintf '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":\"1\"}}\\n'\n").expect("write");
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    let id = harnessport_protocol::identity::EnvironmentId::new("env-test").expect("id");
    let denied = harnessport_environments::wsl::ConnectorGrant {
        environment_id: id.clone(),
        allow_connect: false,
        allow_boot: false,
        trusted_helper_roots: vec![directory.clone()],
    };
    let state = core_state_with_environment(&directory.join("state"));
    let error = harnessportd::connect_environment(&state, &denied, &helper)
        .await
        .expect_err("deny должен отказать");
    assert_eq!(
        error.code,
        harnessport_protocol::errors::ErrorCode::PermissionRequired
    );
    let untrusted = harnessport_environments::wsl::ConnectorGrant {
        environment_id: id,
        allow_connect: true,
        allow_boot: false,
        trusted_helper_roots: vec![std::path::PathBuf::from("/nonexistent-root")],
    };
    let error = harnessportd::connect_environment(&state, &untrusted, &helper)
        .await
        .expect_err("чужой helper должен отказать");
    assert_eq!(
        error.code,
        harnessport_protocol::errors::ErrorCode::PermissionRequired
    );
    let _ = std::fs::remove_dir_all(&directory);
}

#[cfg(unix)]
#[tokio::test]
async fn environment_mismatch_never_spawns_helper() {
    use std::os::unix::fs::PermissionsExt;
    let directory =
        std::env::temp_dir().join(format!("harnessport-r2-mismatch-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("tmp");
    let marker = directory.join("spawned-marker");
    let helper = directory.join("fake-connector");
    std::fs::write(
        &helper,
        format!(
            "#!/bin/sh\nprintf x > '{}'\nread line\nprintf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"protocolVersion\":\"1\"}}}}'\n",
            marker.display()
        ),
    )
    .expect("write helper");
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    let state = core_state_with_environment(&directory.join("state"));
    let grant = harnessport_environments::wsl::ConnectorGrant {
        environment_id: harnessport_protocol::identity::EnvironmentId::new("env-other")
            .expect("id"),
        allow_connect: true,
        allow_boot: true,
        trusted_helper_roots: vec![directory.clone()],
    };
    let error = harnessportd::connect_environment(&state, &grant, &helper)
        .await
        .expect_err("чужая среда");
    assert_eq!(
        error.code,
        harnessport_protocol::errors::ErrorCode::SessionNotFound
    );
    assert!(!marker.exists(), "spawner не должен вызываться");
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn connector_route_follows_selected_environment() {
    use harnessport_protocol::identity::{
        EnvironmentDescriptor, EnvironmentId, EnvironmentKind, EnvironmentState, HostOs,
    };
    let helper = std::path::Path::new("/opt/harnessport/connector");
    let wsl = EnvironmentDescriptor {
        id: EnvironmentId::new("env-wsl").expect("id"),
        host_os: HostOs::Linux,
        kind: EnvironmentKind::WslDistro,
        locator: "wsl://Ubuntu-24.04".to_string(),
        state: EnvironmentState::Online,
    };
    let (executable, argv) = harnessportd::connector_route(&wsl, helper);
    assert!(
        executable
            .to_string_lossy()
            .to_ascii_lowercase()
            .ends_with("wsl.exe"),
        "WSL запускается через wsl.exe: {executable:?}"
    );
    let argv: Vec<String> = argv
        .iter()
        .map(|value| value.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        argv,
        vec![
            "-d",
            "Ubuntu-24.04",
            "--exec",
            "/opt/harnessport/connector",
            "--stdio"
        ]
    );

    let host = EnvironmentDescriptor {
        id: EnvironmentId::new("env-host").expect("id"),
        host_os: HostOs::Linux,
        kind: EnvironmentKind::Host,
        locator: "host://linux".to_string(),
        state: EnvironmentState::Online,
    };
    let (executable, argv) = harnessportd::connector_route(&host, helper);
    assert_eq!(executable, helper);
    assert_eq!(argv, vec![std::ffi::OsString::from("--stdio")]);
}

#[cfg(unix)]
#[tokio::test]
async fn http_router_enforces_scope_and_environment() {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use std::os::unix::fs::PermissionsExt;
    use tower::ServiceExt;

    let directory =
        std::env::temp_dir().join(format!("harnessport-r2-http-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("tmp");
    let helper = directory.join("fake-connector");
    std::fs::write(
        &helper,
        "#!/bin/sh\nread line\nprintf '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":\"1\"}}\\n'\n",
    )
    .expect("write");
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    let state = core_state_with_environment(&directory.join("state"));
    let token = std::fs::read_to_string(directory.join("state").join("api-token"))
        .expect("token")
        .trim()
        .to_string();
    let router = harnessportd::daemon_router(state.clone(), vec![directory.clone()], false);
    let body = serde_json::json!({"helper": helper.to_string_lossy()}).to_string();
    let post = |path: &str, auth: bool| {
        let mut builder = Request::builder()
            .method("POST")
            .uri(path)
            .header("content-type", "application/json");
        if auth {
            builder = builder.header("authorization", format!("Bearer {token}"));
        }
        builder.body(Body::from(body.clone())).expect("request")
    };

    let health = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/health")
                .body(Body::empty())
                .expect("health"),
        )
        .await
        .expect("health");
    assert_eq!(health.status(), StatusCode::OK, "Core-маршрут смонтирован");

    let unauthorized = router
        .clone()
        .oneshot(post("/v1/environments/env-test/connect", false))
        .await
        .expect("unauthorized");
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

    let foreign = router
        .clone()
        .oneshot(post("/v1/environments/env-other/connect", true))
        .await
        .expect("foreign");
    assert_eq!(foreign.status(), StatusCode::NOT_FOUND, "чужая среда");
    assert!(state.connectors.is_empty());

    let connected = router
        .clone()
        .oneshot(post("/v1/environments/env-test/connect", true))
        .await
        .expect("connect");
    assert_eq!(connected.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(connected.into_body(), 64 * 1024)
        .await
        .expect("body");
    let info: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
    assert_eq!(info["result"]["protocolVersion"], "1");
    assert_eq!(state.connectors.len(), 1);

    let disconnected = router
        .clone()
        .oneshot(post("/v1/environments/env-test/disconnect", true))
        .await
        .expect("disconnect");
    assert_eq!(disconnected.status(), StatusCode::NO_CONTENT);
    assert!(state.connectors.is_empty());
    let _ = std::fs::remove_dir_all(&directory);
}

#[cfg(windows)]
#[tokio::test]
async fn doctor_on_windows_intercepts_wsl_exe() {
    let fake = FakeCli {
        calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
    };
    let report = harnessportd::doctor_report_with_runner(
        Vec::new(),
        true,
        fake.clone(),
        Some(std::path::PathBuf::from("/run/podman/podman.sock")),
    )
    .await
    .expect("doctor");
    let calls = fake.calls.lock().expect("calls");
    assert!(
        calls
            .iter()
            .any(|(executable, _)| executable.to_ascii_lowercase().ends_with("wsl.exe")),
        "именно executable wsl.exe должен идти через fake: {calls:?}"
    );
    drop(calls);
    assert!(
        report["wsl"]["error"].is_string(),
        "fake wsl.exe возвращает ошибку, реальный не запускается"
    );
}

#[cfg(unix)]
struct PanicSpawner;

#[cfg(unix)]
#[async_trait::async_trait]
impl harnessport_environments::wsl::ConnectorSpawner for PanicSpawner {
    async fn spawn(
        &self,
        _executable: &std::path::Path,
        _argv: &[std::ffi::OsString],
        _environment_id: harnessport_protocol::identity::EnvironmentId,
    ) -> Result<
        harnessport_environments::wsl::ConnectorSession,
        harnessport_protocol::errors::PortError,
    > {
        panic!("spawn не должен вызываться");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn wsl_connect_requires_boot_consent() {
    use harnessport_protocol::identity::{
        EnvironmentDescriptor, EnvironmentId, EnvironmentKind, EnvironmentState, HostOs,
    };
    let directory =
        std::env::temp_dir().join(format!("harnessport-r2-wslboot-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("tmp");
    let state = core_state_with_environment(&directory.join("state"));
    let environment_id = EnvironmentId::new("env-wsl").expect("id");
    state.set_inventory(harnessport_core::api::InventorySnapshot {
        environments: vec![EnvironmentDescriptor {
            id: environment_id.clone(),
            host_os: HostOs::Linux,
            kind: EnvironmentKind::WslDistro,
            locator: "wsl://Ubuntu-24.04".to_string(),
            state: EnvironmentState::Online,
        }],
        runtimes: harnessport_runtimes::RuntimeInventory::default(),
    });
    let grant = harnessport_environments::wsl::ConnectorGrant {
        environment_id,
        allow_connect: true,
        allow_boot: false,
        trusted_helper_roots: vec![std::path::PathBuf::from("/opt/harnessport/connector")],
    };
    let error = harnessportd::connect_with_spawner(
        &state,
        &grant,
        std::path::Path::new("/opt/harnessport/connector"),
        &PanicSpawner,
    )
    .await
    .expect_err("без allow_boot WSL не спавнится");
    assert_eq!(
        error.code,
        harnessport_protocol::errors::ErrorCode::PermissionRequired
    );
    assert!(error.message.contains("allow_boot"), "{error}");
    let _ = std::fs::remove_dir_all(&directory);
}

#[cfg(unix)]
#[tokio::test]
async fn wsl_connect_requires_exact_approved_helper() {
    use harnessport_protocol::identity::{
        EnvironmentDescriptor, EnvironmentId, EnvironmentKind, EnvironmentState, HostOs,
    };
    let directory =
        std::env::temp_dir().join(format!("harnessport-r2-wslapproved-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("tmp");
    let state = core_state_with_environment(&directory.join("state"));
    let environment_id = EnvironmentId::new("env-wsl").expect("id");
    state.set_inventory(harnessport_core::api::InventorySnapshot {
        environments: vec![EnvironmentDescriptor {
            id: environment_id.clone(),
            host_os: HostOs::Linux,
            kind: EnvironmentKind::WslDistro,
            locator: "wsl://Ubuntu-24.04".to_string(),
            state: EnvironmentState::Online,
        }],
        runtimes: harnessport_runtimes::RuntimeInventory::default(),
    });
    let grant = harnessport_environments::wsl::ConnectorGrant {
        environment_id,
        allow_connect: true,
        allow_boot: true,
        trusted_helper_roots: vec![std::path::PathBuf::from("/opt/approved/helper")],
    };
    let error = harnessportd::connect_with_spawner(
        &state,
        &grant,
        std::path::Path::new("/opt/other/helper"),
        &PanicSpawner,
    )
    .await
    .expect_err("не-approve helper");
    assert_eq!(
        error.code,
        harnessport_protocol::errors::ErrorCode::PermissionRequired
    );
    assert!(error.message.contains("approved"), "{error}");
    let _ = std::fs::remove_dir_all(&directory);
}

#[cfg(unix)]
struct ReservationCheckSpawner {
    state: harnessport_core::api::CoreState,
    observed: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

#[cfg(unix)]
#[async_trait::async_trait]
impl harnessport_environments::wsl::ConnectorSpawner for ReservationCheckSpawner {
    async fn spawn(
        &self,
        _executable: &std::path::Path,
        _argv: &[std::ffi::OsString],
        _environment_id: harnessport_protocol::identity::EnvironmentId,
    ) -> Result<
        harnessport_environments::wsl::ConnectorSession,
        harnessport_protocol::errors::PortError,
    > {
        assert_eq!(self.state.connectors.len(), 1, "слот занят до spawn");
        self.observed
            .store(true, std::sync::atomic::Ordering::SeqCst);
        Err(harnessport_protocol::errors::PortError::new(
            harnessport_protocol::errors::ErrorCode::NotInstalled,
            "fake spawn failure",
        ))
    }
}

#[cfg(unix)]
#[tokio::test]
async fn connector_slot_is_reserved_before_spawn_and_released_on_error() {
    use std::os::unix::fs::PermissionsExt;
    let directory =
        std::env::temp_dir().join(format!("harnessport-r2-slot-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("tmp");
    let helper = directory.join("helper");
    std::fs::write(&helper, b"#!/bin/sh\n").expect("write");
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    let state = core_state_with_environment(&directory.join("state"));
    let observed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let spawner = ReservationCheckSpawner {
        state: state.clone(),
        observed: observed.clone(),
    };
    let grant = harnessport_environments::wsl::ConnectorGrant {
        environment_id: harnessport_protocol::identity::EnvironmentId::new("env-test").expect("id"),
        allow_connect: true,
        allow_boot: false,
        trusted_helper_roots: vec![directory.clone()],
    };
    let error = harnessportd::connect_with_spawner(&state, &grant, &helper, &spawner)
        .await
        .expect_err("spawn failure");
    assert_eq!(
        error.code,
        harnessport_protocol::errors::ErrorCode::NotInstalled
    );
    assert!(observed.load(std::sync::atomic::Ordering::SeqCst));
    assert!(state.connectors.is_empty(), "резерв снят после ошибки");
    let _ = std::fs::remove_dir_all(&directory);
}

#[cfg(unix)]
fn http_helper_script(directory: &std::path::Path, name: &str, body: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = directory.join(name);
    std::fs::write(&path, body).expect("helper script");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    path
}

#[cfg(unix)]
#[tokio::test]
async fn http_scoped_request_and_crash_reconnect() {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    let directory =
        std::env::temp_dir().join(format!("harnessport-r2-request-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("tmp");
    let info = http_helper_script(
        &directory,
        "info-helper",
        "#!/bin/sh\nwhile IFS= read -r line; do\n  case \"$line\" in\n    *initialize*) printf '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":\"1\"}}\\n';;\n    *environment.info*) printf '{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"connector\":\"fake\"}}\\n';;\n  esac\ndone\n",
    );
    let crashing = http_helper_script(
        &directory,
        "crash-helper",
        "#!/bin/sh\nread line\nprintf '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":\"1\"}}\\n'\n",
    );
    let state = core_state_with_environment(&directory.join("state"));
    let token = std::fs::read_to_string(directory.join("state").join("api-token"))
        .expect("token")
        .trim()
        .to_string();
    let router = harnessportd::daemon_router(state.clone(), vec![directory.clone()], false);
    let auth = format!("Bearer {token}");
    let post = |path: &str, body: serde_json::Value| {
        Request::builder()
            .method("POST")
            .uri(path)
            .header("content-type", "application/json")
            .header("authorization", auth.clone())
            .body(Body::from(body.to_string()))
            .expect("request")
    };

    let connected = router
        .clone()
        .oneshot(post(
            "/v1/environments/env-test/connect",
            serde_json::json!({"helper": info.to_string_lossy()}),
        ))
        .await
        .expect("connect");
    assert_eq!(connected.status(), StatusCode::OK);

    let response = router
        .clone()
        .oneshot(post(
            "/v1/environments/env-test/request",
            serde_json::json!({"method": "environment.info", "params": {}}),
        ))
        .await
        .expect("request");
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .expect("body");
    let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
    assert_eq!(value["result"]["connector"], "fake");

    let foreign = router
        .clone()
        .oneshot(post(
            "/v1/environments/env-other/request",
            serde_json::json!({"method": "environment.info"}),
        ))
        .await
        .expect("foreign");
    assert_eq!(foreign.status(), StatusCode::NOT_FOUND);

    let leaked = router
        .clone()
        .oneshot(post(
            "/v1/environments/env-test/request",
            serde_json::json!({"method": "engine.exec"}),
        ))
        .await
        .expect("leaked");
    assert_eq!(leaked.status(), StatusCode::BAD_REQUEST, "scope method");

    let no_disconnect = router
        .clone()
        .oneshot(post(
            "/v1/environments/env-test/request",
            serde_json::json!({"method": "environment.disconnect"}),
        ))
        .await
        .expect("disconnect method");
    assert_eq!(
        no_disconnect.status(),
        StatusCode::BAD_REQUEST,
        "disconnect идёт только через /disconnect"
    );

    let disconnected = router
        .clone()
        .oneshot(post(
            "/v1/environments/env-test/disconnect",
            serde_json::json!({}),
        ))
        .await
        .expect("disconnect");
    assert_eq!(disconnected.status(), StatusCode::NO_CONTENT);
    assert!(state.connectors.is_empty());

    // Crash/EOF: сессия умирает, слот освобождается, reconnect возможен.
    let connected = router
        .clone()
        .oneshot(post(
            "/v1/environments/env-test/connect",
            serde_json::json!({"helper": crashing.to_string_lossy()}),
        ))
        .await
        .expect("connect crash helper");
    assert_eq!(connected.status(), StatusCode::OK);
    let dead = router
        .clone()
        .oneshot(post(
            "/v1/environments/env-test/request",
            serde_json::json!({"method": "environment.info"}),
        ))
        .await
        .expect("dead request");
    assert_eq!(dead.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(state.connectors.is_empty(), "crash освобождает слот");
    let reconnect = router
        .clone()
        .oneshot(post(
            "/v1/environments/env-test/connect",
            serde_json::json!({"helper": crashing.to_string_lossy()}),
        ))
        .await
        .expect("reconnect");
    assert_eq!(reconnect.status(), StatusCode::OK);
    let _ = router
        .clone()
        .oneshot(post(
            "/v1/environments/env-test/disconnect",
            serde_json::json!({}),
        ))
        .await;
    let _ = std::fs::remove_dir_all(&directory);
}

#[cfg(unix)]
#[tokio::test]
async fn http_crash_cleanup_preserves_replacement_session() {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    let directory =
        std::env::temp_dir().join(format!("harnessport-r2-replace-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("tmp");
    // A: отвечает на initialize, затем падает после запроса (без ответа).
    let helper_a = http_helper_script(
        &directory,
        "slow-crash",
        "#!/bin/sh\nread line\nprintf '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":\"1\"}}\\n'\nread line\nsleep 2\nexit 0\n",
    );
    let helper_b = http_helper_script(
        &directory,
        "replacement",
        "#!/bin/sh\nwhile IFS= read -r line; do\n  case \"$line\" in\n    *initialize*) printf '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":\"1\"}}\\n';;\n    *environment.info*) printf '{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"connector\":\"B\"}}\\n';;\n  esac\ndone\n",
    );
    let state = core_state_with_environment(&directory.join("state"));
    let token = std::fs::read_to_string(directory.join("state").join("api-token"))
        .expect("token")
        .trim()
        .to_string();
    let router = harnessportd::daemon_router(state.clone(), vec![directory.clone()], false);
    let auth = format!("Bearer {token}");
    let post = move |path: &str, body: serde_json::Value| {
        Request::builder()
            .method("POST")
            .uri(path)
            .header("content-type", "application/json")
            .header("authorization", auth.clone())
            .body(Body::from(body.to_string()))
            .expect("request")
    };

    let connected = router
        .clone()
        .oneshot(post(
            "/v1/environments/env-test/connect",
            serde_json::json!({"helper": helper_a.to_string_lossy()}),
        ))
        .await
        .expect("connect A");
    assert_eq!(connected.status(), StatusCode::OK);

    let request_router = router.clone();
    let request_post = post.clone();
    let request = tokio::spawn(async move {
        request_router
            .oneshot(request_post(
                "/v1/environments/env-test/request",
                serde_json::json!({"method": "environment.info"}),
            ))
            .await
            .expect("request A")
            .status()
    });
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    let disconnect_router = router.clone();
    let disconnect_post = post.clone();
    let disconnect = tokio::spawn(async move {
        disconnect_router
            .oneshot(disconnect_post(
                "/v1/environments/env-test/disconnect",
                serde_json::json!({}),
            ))
            .await
            .expect("disconnect A")
            .status()
    });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;

    let replacement = router
        .clone()
        .oneshot(post(
            "/v1/environments/env-test/connect",
            serde_json::json!({"helper": helper_b.to_string_lossy()}),
        ))
        .await
        .expect("connect B");
    assert_eq!(replacement.status(), StatusCode::OK, "B подключился");

    assert_eq!(
        request.await.expect("join request"),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        disconnect.await.expect("join disconnect"),
        StatusCode::NO_CONTENT
    );
    assert_eq!(state.connectors.len(), 1, "B не удалён stale cleanup");

    let alive = router
        .clone()
        .oneshot(post(
            "/v1/environments/env-test/request",
            serde_json::json!({"method": "environment.info"}),
        ))
        .await
        .expect("request B");
    assert_eq!(alive.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(alive.into_body(), 64 * 1024)
        .await
        .expect("body");
    let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
    assert_eq!(value["result"]["connector"], "B");
    let _ = router
        .clone()
        .oneshot(post(
            "/v1/environments/env-test/disconnect",
            serde_json::json!({}),
        ))
        .await;
    let _ = std::fs::remove_dir_all(&directory);
}

#[tokio::test]
async fn native_loopback_smoke_over_real_socket() {
    #[cfg(windows)]
    let directory = std::path::PathBuf::from(std::env::var_os("USERPROFILE").expect("USERPROFILE"))
        .join("AppData")
        .join("Local")
        .join("Temp")
        .join(format!("harnessport-r2-loopback-{}", std::process::id()));
    #[cfg(unix)]
    let directory =
        std::env::temp_dir().join(format!("harnessport-r2-loopback-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("tmp");
    let state = core_state_with_environment(&directory.join("state"));
    let token = std::fs::read_to_string(directory.join("state").join("api-token"))
        .expect("token")
        .trim()
        .to_string();
    let router = harnessportd::daemon_router(state.clone(), vec![directory.clone()], false);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let address = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.expect("serve");
    });

    async fn get(address: std::net::SocketAddr, path: &str, auth: Option<&str>) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect(address)
            .await
            .expect("connect");
        let authorization = auth
            .map(|token| format!("Authorization: Bearer {token}\r\n"))
            .unwrap_or_default();
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: {address}\r\n{authorization}Connection: close\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).await.expect("write");
        let mut response = String::new();
        stream.read_to_string(&mut response).await.expect("read");
        response
    }

    let health = get(address, "/v1/health", None).await;
    assert!(health.starts_with("HTTP/1.1 200"), "{health}");
    let unauthorized = get(address, "/v1/environments", None).await;
    assert!(unauthorized.starts_with("HTTP/1.1 401"), "{unauthorized}");
    let authorized = get(address, "/v1/environments", Some(&token)).await;
    assert!(authorized.starts_with("HTTP/1.1 200"), "{authorized}");

    server.abort();
    let _ = std::fs::remove_dir_all(&directory);
}
