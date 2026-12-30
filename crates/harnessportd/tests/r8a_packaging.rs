//! T4 container deployment recipe contract tests (source-level only).
//! These tests prove the checked-in recipe keeps the documented security
//! invariants. They do NOT build or run an image; actual OCI build/run remains
//! NOT VERIFIED until separately approved.

use std::path::PathBuf;

fn repo_file(relative: &str) -> String {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    std::fs::read_to_string(root.join(relative)).expect("read repository file")
}

#[test]
fn container_recipe_pins_toolchain_user_and_isolated_runtime_defaults() {
    let dockerfile = repo_file("packaging/container/Dockerfile");
    let toolchain = repo_file("rust-toolchain.toml");
    let channel = toolchain
        .lines()
        .find_map(|line| line.strip_prefix("channel = "))
        .map(|value| value.trim().trim_matches('"'))
        .expect("toolchain channel");
    assert!(
        dockerfile.contains(&format!("FROM rust:{channel}-bookworm AS build")),
        "Dockerfile build image must match rust-toolchain.toml ({channel})"
    );
    assert!(dockerfile.contains("COPY crates ./crates"));
    assert!(
        !dockerfile.contains("COPY sdk"),
        "sdk is not a build dependency"
    );
    assert!(
        !dockerfile.contains("COPY rust-toolchain.toml"),
        "do not make rustup fetch a toolchain inside the build image"
    );
    assert!(dockerfile.contains("cargo build --release --locked -p harnessportd"));
    assert!(dockerfile.contains("FROM debian:bookworm-slim"));
    assert!(dockerfile.contains("apt-get install -y --no-install-recommends ca-certificates curl"));
    assert!(dockerfile.contains("--uid 65532 --gid 65532 --no-create-home"));
    assert!(dockerfile.contains("chmod 0700 /var/lib/harnessport"));
    assert!(dockerfile.contains("USER 65532:65532"));
    assert!(dockerfile.contains("VOLUME [\"/var/lib/harnessport\"]"));
    assert!(dockerfile.contains("EXPOSE 41801"));
    assert!(dockerfile.contains("HEALTHCHECK"));
    assert!(dockerfile.contains("http://127.0.0.1:41801/v1/health"));
    assert!(dockerfile.contains("ENTRYPOINT [\"/usr/local/bin/entrypoint.sh\"]"));
    assert!(dockerfile.contains("STOPSIGNAL SIGTERM"));
    assert!(
        !dockerfile.contains("--privileged") && !dockerfile.contains("/var/run/docker.sock"),
        "recipe must not request privilege or host runtime socket"
    );
    assert!(
        !dockerfile.to_ascii_lowercase().contains("/home/"),
        "recipe must not mount host HOME"
    );
}

#[test]
fn entrypoint_stays_loopback_only_and_state_volume_scoped() {
    let entrypoint = repo_file("packaging/container/entrypoint.sh");
    assert!(entrypoint.contains("127.0.0.1:41801"));
    assert!(entrypoint.contains("/var/lib/harnessport"));
    assert!(entrypoint.contains("exec /usr/local/bin/harnessportd"));
    assert!(
        !entrypoint.contains("0.0.0.0"),
        "entrypoint must not expose a wildcard listener"
    );
}

#[test]
fn compose_base_is_isolated_and_host_loopback_is_explicit_opt_in() {
    let base = repo_file("packaging/container/compose.yaml");
    let override_compose = repo_file("packaging/container/compose.host-loopback.yaml");
    assert!(base.contains("read_only: true"));
    assert!(base.contains("user: \"65532:65532\""));
    assert!(base.contains("cap_drop: [\"ALL\"]"));
    assert!(base.contains("security_opt: [\"no-new-privileges:true\"]"));
    assert!(base.contains("core-state:/var/lib/harnessport"));
    assert!(base.contains("network_mode: none"));
    assert!(base.contains("healthcheck:"));
    assert!(base.contains("127.0.0.1:41801/v1/health"));
    assert!(base.contains("restart: \"no\""));
    for forbidden in [
        "network_mode: host",
        "privileged:",
        "/var/run/docker.sock",
        "/home/",
        "PID:",
        "ipc: host",
        "/dev/",
        "secrets:",
    ] {
        assert!(
            !base.contains(forbidden),
            "base compose must not contain {forbidden:?}"
        );
    }
    // No published listener in the isolated base recipe.
    assert!(!base.contains("ports:"));
    assert!(!base.lines().any(|line| {
        let line = line.trim();
        line.starts_with("- \"0.0.0.0") || line.starts_with("- \"127.0.0.1:")
    }));
    // Host network exists only in a separate explicit override.
    assert!(override_compose.contains("network_mode: host"));
    assert!(override_compose.contains("Docker Desktop"));
    assert!(
        override_compose
            .to_ascii_lowercase()
            .contains("not verified")
            || override_compose.contains("NOT VERIFIED")
    );
    assert!(!override_compose.contains("privileged:"));
}

#[test]
fn dockerignore_excludes_host_state_and_build_artifacts() {
    let ignore = repo_file(".dockerignore");
    for entry in [
        ".git",
        ".dsh",
        ".dsh-worktrees",
        "target",
        "**/target",
        "node_modules",
        "**/node_modules",
        "*.log",
    ] {
        assert!(
            ignore.lines().any(|line| line.trim() == entry),
            "missing .dockerignore entry {entry:?}"
        );
    }
    assert!(
        !ignore.lines().any(|line| {
            let line = line.trim();
            line == "Cargo.toml" || line == "Cargo.lock" || line == "crates"
        }),
        ".dockerignore must keep build inputs"
    );
}
