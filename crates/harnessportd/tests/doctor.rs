#[tokio::test]
async fn doctor_report_is_read_only_and_lists_platforms() {
    let report = harnessportd::doctor_report(Vec::new(), true)
        .await
        .expect("doctor");
    assert_eq!(report["readOnly"], true);
    assert!(report["environments"].as_array().expect("envs").len() <= 1);
    assert!(report["engineCandidates"].is_array());
    let runtimes = report["runtimes"].as_array().expect("runtimes");
    assert_eq!(runtimes.len(), 2, "docker и podman опрашиваются отдельно");
    for runtime in runtimes {
        let status = runtime["status"].as_str().unwrap_or_default();
        assert!(
            ["available", "not_installed", "error"].contains(&status),
            "неожиданный статус: {status}"
        );
    }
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
    harnessportd::refresh_inventory(&state)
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
    let info = harnessportd::connect_environment(&grant, &helper)
        .await
        .expect("production connect");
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
    let error = harnessportd::connect_environment(&denied, &helper)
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
    let error = harnessportd::connect_environment(&untrusted, &helper)
        .await
        .expect_err("чужой helper должен отказать");
    assert_eq!(
        error.code,
        harnessport_protocol::errors::ErrorCode::PermissionRequired
    );
    let _ = std::fs::remove_dir_all(&directory);
}
