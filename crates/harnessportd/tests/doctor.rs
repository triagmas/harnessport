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
