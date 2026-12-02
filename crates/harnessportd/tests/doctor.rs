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
