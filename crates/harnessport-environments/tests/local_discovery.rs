use harnessport_environments::local::{FsProbe, KNOWN_ENGINES, LocalProvider};
use harnessport_environments::{DiscoveryScope, current_host};
use harnessport_protocol::identity::{
    EnvironmentDescriptor, EnvironmentKind, EnvironmentState, HostOs,
};

#[tokio::test]
async fn discovers_only_allowed_roots_and_does_not_run_engines() {
    let root = tempfile::tempdir().expect("root");
    let outside = tempfile::tempdir().expect("outside");
    for engine in ["dsh", "pi"] {
        let path = root.path().join(engine);
        std::fs::write(&path, b"#!/bin/sh\nexit 0\n").expect("write");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        }
    }
    std::fs::write(outside.path().join("codex"), b"x").expect("write");
    let provider = LocalProvider::new(FsProbe, current_host());
    let scope = DiscoveryScope {
        permitted_hosts: vec![current_host()],
        permitted_roots: vec![root.path().to_path_buf()],
        include_stopped: false,
    };
    let candidates = provider
        .discover_candidates(&scope)
        .await
        .expect("candidates");
    assert_eq!(candidates.len(), 2);
    assert!(candidates.iter().all(|candidate| candidate.executable));
    assert!(
        candidates
            .iter()
            .all(|candidate| KNOWN_ENGINES.contains(&candidate.engine_id.as_str()))
    );
    assert!(
        candidates
            .iter()
            .all(|candidate| candidate.path.starts_with(root.path()))
    );
}

#[tokio::test]
async fn denied_host_returns_nothing() {
    let provider = LocalProvider::new(FsProbe, current_host());
    let other = if current_host() == HostOs::Windows {
        HostOs::Linux
    } else {
        HostOs::Windows
    };
    let scope = DiscoveryScope {
        permitted_hosts: vec![other],
        permitted_roots: vec![std::env::temp_dir()],
        include_stopped: false,
    };
    let found: Vec<EnvironmentDescriptor> = {
        use harnessport_environments::EnvironmentProvider;
        provider.discover(&scope).await.expect("discover")
    };
    assert!(found.is_empty());
}

#[tokio::test]
async fn host_descriptor_is_stable_and_kind_is_host() {
    let provider = LocalProvider::new(FsProbe, current_host());
    let scope = DiscoveryScope {
        permitted_hosts: vec![current_host()],
        permitted_roots: vec![std::env::temp_dir()],
        include_stopped: false,
    };
    use harnessport_environments::EnvironmentProvider;
    let first = provider.discover(&scope).await.expect("first");
    let second = provider.discover(&scope).await.expect("second");
    assert_eq!(first, second);
    assert_eq!(first[0].kind, EnvironmentKind::Host);
    assert_eq!(first[0].state, EnvironmentState::Online);
    assert!(first[0].locator.starts_with("host://"));
}

#[cfg(unix)]
#[tokio::test]
async fn symlink_is_not_an_executable_candidate() {
    use harnessport_environments::local::ExecutableProbe;
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().expect("root");
    let real = root.path().join("real-dsh");
    std::fs::write(&real, b"#!/bin/sh\n").expect("write");
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    let link = root.path().join("dsh");
    symlink(&real, &link).expect("symlink");
    assert!(!FsProbe.is_executable(&link).await, "симлинк отклоняется");
    assert!(
        FsProbe.is_executable(&real).await,
        "обычный файл принимается"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn symlinked_root_is_not_scanned() {
    use std::os::unix::fs::symlink;
    let base = tempfile::tempdir().expect("base");
    let real = base.path().join("real");
    std::fs::create_dir_all(&real).expect("real");
    let engine = real.join("dsh");
    std::fs::write(&engine, b"#!/bin/sh\n").expect("write");
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&engine, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    let alias = base.path().join("alias");
    symlink(&real, &alias).expect("symlink");
    let scope = DiscoveryScope {
        include_stopped: true,
        permitted_roots: vec![alias],
        ..DiscoveryScope::default()
    };
    let candidates = LocalProvider::new(FsProbe, current_host())
        .discover_candidates(&scope)
        .await
        .expect("candidates");
    assert!(candidates.is_empty(), "symlink-корень не сканируется");
}

#[cfg(unix)]
#[tokio::test]
async fn symlinked_parent_component_is_not_scanned() {
    use std::os::unix::fs::symlink;
    let base = std::fs::canonicalize(tempfile::tempdir().expect("base").path()).expect("base");
    let real = base.join("real");
    let root = real.join("root");
    std::fs::create_dir_all(&root).expect("root");
    let engine = root.join("dsh");
    std::fs::write(&engine, b"#!/bin/sh\n").expect("write");
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&engine, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    let alias = base.join("alias");
    symlink(&real, &alias).expect("symlink");
    let aliased_root = alias.join("root");
    assert_eq!(
        std::fs::canonicalize(&aliased_root).expect("target"),
        std::fs::canonicalize(&root).expect("real"),
        "ссылка должна вести в тот же каталог"
    );
    let direct = LocalProvider::new(FsProbe, current_host())
        .discover_candidates(&DiscoveryScope {
            include_stopped: true,
            permitted_hosts: vec![current_host()],
            permitted_roots: vec![root],
        })
        .await
        .expect("direct");
    assert_eq!(direct.len(), 1, "обычный root сканируется");
    let via_link = LocalProvider::new(FsProbe, current_host())
        .discover_candidates(&DiscoveryScope {
            include_stopped: true,
            permitted_hosts: vec![current_host()],
            permitted_roots: vec![aliased_root],
        })
        .await
        .expect("link");
    assert!(via_link.is_empty(), "symlink-родитель не сканируется");
}

#[cfg(windows)]
#[tokio::test]
async fn junction_parent_is_not_scanned() {
    let base = std::fs::canonicalize(tempfile::tempdir().expect("base").path()).expect("base");
    let real = base.join("real");
    let root = real.join("root");
    std::fs::create_dir_all(&root).expect("root");
    let engine = root.join("dsh");
    std::fs::write(&engine, b"fake").expect("write");
    let junction = base.join("junction");
    let output = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&junction)
        .arg(&real)
        .output()
        .expect("mklink");
    assert!(
        output.status.success(),
        "mklink /J не удался: stdout={}, stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let via_junction = junction.join("root");
    assert_eq!(
        std::fs::canonicalize(&via_junction).expect("target"),
        std::fs::canonicalize(&root).expect("real"),
        "junction должен вести в тот же каталог"
    );
    let direct = LocalProvider::new(FsProbe, current_host())
        .discover_candidates(&DiscoveryScope {
            include_stopped: true,
            permitted_hosts: vec![current_host()],
            permitted_roots: vec![root],
        })
        .await
        .expect("direct");
    assert_eq!(direct.len(), 1, "обычный root сканируется");
    let via_link = LocalProvider::new(FsProbe, current_host())
        .discover_candidates(&DiscoveryScope {
            include_stopped: true,
            permitted_hosts: vec![current_host()],
            permitted_roots: vec![via_junction],
        })
        .await
        .expect("junction");
    assert!(via_link.is_empty(), "junction-родитель не сканируется");
}

#[cfg(windows)]
#[tokio::test]
async fn windows_shim_candidates_are_discovered() {
    let root = std::env::temp_dir().join(format!("harnessport-shim-{}", std::process::id()));
    std::fs::create_dir_all(&root).expect("root");
    std::fs::write(root.join("dsh.cmd"), b"@echo off\n").expect("cmd");
    let candidates = LocalProvider::new(FsProbe, current_host())
        .discover_candidates(&DiscoveryScope {
            permitted_hosts: vec![current_host()],
            permitted_roots: vec![root.clone()],
            include_stopped: true,
        })
        .await
        .expect("candidates");
    assert_eq!(candidates.len(), 1, "dsh.cmd найден");
    assert!(candidates[0].path.ends_with("dsh.cmd"));
    let _ = std::fs::remove_dir_all(&root);
}
