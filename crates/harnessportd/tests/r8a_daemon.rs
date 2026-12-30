//! R8a shipped-daemon fixture integration: the actual `harnessportd` binary
//! with hermetic fake `docker`/`podman` executables on PATH. No real runtime
//! daemon or host socket is touched.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct Daemon {
    child: Child,
    address: String,
    token: String,
    root: PathBuf,
    log: PathBuf,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn temp_root(name: &str) -> PathBuf {
    let base = std::env::temp_dir();
    let path = base.join(format!(
        "harnessport-r8a-daemon-{name}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&path).expect("temp root");
    path
}

fn write_fake_script(
    bin: &Path,
    kind: &str,
    log: &Path,
    fake: &Path,
    container_id: &str,
    daemon_id: &str,
) {
    // SystemCommandRunner clears the child environment and preserves only
    // PATH/HOME/LANG/LC_ALL on Unix, so all fixture paths are embedded in the
    // generated script instead of passed via custom environment variables.
    let script = format!(
        r#"#!/bin/sh
set -eu
kind="{kind}"
log="{log}"
fake_dir="{fake_dir}"
container_id="{container_id}"
daemon_id="{daemon_id}"
printf '%s %s\n' "$kind" "$*" >> "$log"
op=""
for arg in "$@"; do
  case "$arg" in
    info|ps|create|start|stop|rm|inspect) op="$arg"; break;;
  esac
done
case "$op" in
  info)
    printf '%s\n' "$daemon_id"
    ;;
  ps)
    if [ "$kind" = "docker" ]; then
      printf '%s\n' '{{"ID":"ext-docker-1","Names":"agent-docker","Image":"ghcr.io/acme/dsh:1","State":"running","Labels":"harnessport.engine=dsh"}}'
    else
      printf '%s\n' '[{{"ID":"ext-podman-1","Names":["agent-podman"],"Image":"ghcr.io/acme/dsh:1","State":"running","Labels":{{"harnessport.engine":"dsh"}}}}]'
    fi
    ;;
  create)
    key=""
    prev=""
    for arg in "$@"; do
      if [ "$prev" = "--label" ]; then
        case "$arg" in
          harnessport.sandbox=*) key="${{arg#harnessport.sandbox=}}" ;;
        esac
      fi
      prev="$arg"
    done
    printf '%s' "$key" > "$fake_dir/request-key"
    printf 'running' > "$fake_dir/state"
    printf '%s\n' "$container_id"
    ;;
  start)
    printf 'running' > "$fake_dir/state"
    ;;
  stop)
    printf 'stopped' > "$fake_dir/state"
    ;;
  rm)
    printf 'removed' > "$fake_dir/state"
    ;;
  inspect)
    key="$(cat "$fake_dir/request-key")"
    state="$(cat "$fake_dir/state")"
    printf '%s|%s|{{"harnessport.owner":"core","harnessport.sandbox":"%s"}}\n' "$container_id" "$state" "$key"
    ;;
  *)
    printf 'unexpected fake {kind} invocation: %s\n' "$*" >&2
    exit 2
    ;;
esac
"#,
        log = log.display(),
        fake_dir = fake.display()
    );
    let path = bin.join(kind);
    std::fs::write(&path, script).expect("fake script");
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod fake");
}

#[allow(clippy::too_many_arguments)]
fn start_daemon(
    root: &Path,
    kind: &str,
    environment_id: &str,
    container_id: &str,
    daemon_id: &str,
    grants: &[&str],
) -> Daemon {
    let bin = root.join("bin");
    let fake = root.join("fake");
    let mounts = root.join("mounts");
    for directory in [&bin, &fake, &mounts] {
        std::fs::create_dir_all(directory).expect("dir");
    }
    let log = root.join("runtime.log");
    let docker_socket = root.join("docker.sock");
    let podman_socket = root.join("podman.sock");
    let docker_endpoint = format!("unix://{}", docker_socket.display());
    let podman_endpoint = format!("unix://{}", podman_socket.display());
    let endpoint = if kind == "docker" {
        docker_endpoint.clone()
    } else {
        podman_endpoint.clone()
    };
    write_fake_script(&bin, "docker", &log, &fake, container_id, daemon_id);
    write_fake_script(&bin, "podman", &log, &fake, container_id, daemon_id);
    let state_dir = root.join("state");
    let config_path = root.join("r8a.json");
    let image = format!("ghcr.io/acme/sandbox@sha256:{}", "a".repeat(64));
    let grants_json: Vec<serde_json::Value> = grants
        .iter()
        .map(|permission| {
            serde_json::json!({"permission": permission, "environment_id": environment_id})
        })
        .collect();
    let config = serde_json::json!({
        "mount_roots": [mounts.display().to_string()],
        "profiles": [{
            "id": "sandbox-basic",
            "image": image,
            "network": "none",
            "cpu_millis": 500,
            "memory_mb": 512,
            "pids": 64,
            "user": "65532:65532",
            "mounts": [],
            "writable_root": true
        }],
        "grants": grants_json,
        "runtime_test_mode": {
            "environment_id": environment_id,
            "runtime": kind,
            "endpoint": endpoint,
            "daemon_id": daemon_id,
            "acknowledge_disposable_environment": true,
            "acknowledge_not_certified": true
        }
    });
    std::fs::write(&config_path, serde_json::to_vec_pretty(&config).unwrap()).expect("config");

    let mut command = Command::new(env!("CARGO_BIN_EXE_harnessportd"));
    command
        .arg("--bind")
        .arg("127.0.0.1:0")
        .arg("--state")
        .arg(&state_dir)
        .arg("--r8a-config")
        .arg(&config_path)
        .env("HARNESSPORT_ALLOW_BOOT", "0")
        .env("HARNESSPORT_DOCKER_SOCKET", &docker_endpoint)
        .env("HARNESSPORT_PODMAN_SOCKET", &podman_socket)
        .env("R8A_FAKE_LOG", &log)
        .env("R8A_FAKE_DIR", &fake)
        .env("R8A_FAKE_CONTAINER_ID", container_id)
        .env("R8A_FAKE_DAEMON_ID", daemon_id)
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().expect("spawn harnessportd");
    let stdout = child.stdout.take().expect("stdout");
    let mut reader = BufReader::new(stdout);
    let mut address = String::new();
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        if let Some(index) = line.find("http://") {
            let rest = &line[index + 7..];
            let end = rest.find('/').unwrap_or(rest.len());
            address = rest[..end].to_string();
            break;
        }
    }
    if address.is_empty() {
        let mut error = String::new();
        if let Some(mut stderr) = child.stderr.take() {
            let _ = stderr.read_to_string(&mut error);
        }
        let _ = child.kill();
        panic!("harnessportd did not start: {error}");
    }
    let token_path = state_dir.join("api-token");
    let token = (0..100)
        .find_map(|_| std::fs::read_to_string(&token_path).ok())
        .unwrap_or_default()
        .trim()
        .to_string();
    assert!(!token.is_empty(), "daemon token was not created");
    Daemon {
        child,
        address,
        token,
        root: root.to_path_buf(),
        log,
    }
}

fn request_raw(address: &str, token: Option<&str>, method: &str, path: &str, body: &str) -> String {
    let mut stream = TcpStream::connect(address).expect("connect");
    stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
    let auth = token
        .map(|value| format!("Authorization: Bearer {value}\r\n"))
        .unwrap_or_default();
    let raw = format!(
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(raw.as_bytes()).expect("write");
    let mut output = String::new();
    stream.read_to_string(&mut output).expect("read");
    output
}

fn request(daemon: &Daemon, method: &str, path: &str, body: &str) -> String {
    request_raw(&daemon.address, Some(&daemon.token), method, path, body)
}

fn body(response: &str) -> &str {
    response
        .split_once("\r\n\r\n")
        .map(|(_, body)| body)
        .unwrap_or("")
}

fn read_log(daemon: &Daemon) -> String {
    std::fs::read_to_string(&daemon.log).unwrap_or_default()
}

fn create_and_approve(
    daemon: &Daemon,
    environment_id: &str,
    kind: &str,
    key: &str,
) -> (String, String) {
    let create = serde_json::json!({
        "runtime": kind,
        "environment_id": environment_id,
        "profile_id": "sandbox-basic",
        "request_key": key
    });
    let created = request(daemon, "POST", "/v1/sandboxes", &create.to_string());
    assert!(created.starts_with("HTTP/1.1 200"), "{created}");
    let created_json: serde_json::Value =
        serde_json::from_str(body(&created)).expect("create json");
    let id = created_json["sandbox"]["id"]
        .as_str()
        .expect("id")
        .to_string();
    let digest = created_json["plan_digest"]
        .as_str()
        .expect("digest")
        .to_string();
    let approve = serde_json::json!({"environment_id": environment_id, "plan_digest": digest});
    let approved = request(
        daemon,
        "POST",
        &format!("/v1/sandboxes/{id}/approve"),
        &approve.to_string(),
    );
    assert!(approved.starts_with("HTTP/1.1 200"), "{approved}");
    (id, created)
}

const DOCKER_FULL_ID: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
const PODMAN_FULL_ID: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

#[test]
fn shipped_daemon_docker_fixture_covers_health_auth_inventory_lifecycle_and_restart() {
    let root = temp_root("docker");
    let environment = harnessportd::local_runtime_environment_id()
        .expect("local environment")
        .as_str()
        .to_string();
    let all_grants = [
        "container.probe",
        "container.attach",
        "container.inspect",
        "sandbox.create",
        "sandbox.approve",
        "sandbox.stop",
        "sandbox.remove",
        "sandbox.reconcile",
    ];
    let daemon = start_daemon(
        &root,
        "docker",
        &environment,
        DOCKER_FULL_ID,
        "docker-daemon-A",
        &all_grants,
    );

    // Health is public; no token leaks; protected routes require the exact token.
    let health = request_raw(&daemon.address, None, "GET", "/v1/health", "");
    assert!(health.starts_with("HTTP/1.1 200"), "{health}");
    assert!(!health.contains(&daemon.token), "token leaked in health");
    let anonymous = request_raw(
        &daemon.address,
        None,
        "GET",
        "/v1/runtimes/docker/containers",
        "",
    );
    assert!(anonymous.starts_with("HTTP/1.1 401"), "{anonymous}");
    let wrong = request_raw(
        &daemon.address,
        Some("wrong-token"),
        "GET",
        "/v1/runtimes/docker/containers",
        "",
    );
    assert!(wrong.starts_with("HTTP/1.1 401"), "{wrong}");

    // Both providers are discovered independently from the fake CLIs.
    let docker_inventory = request(&daemon, "GET", "/v1/runtimes/docker/containers", "");
    assert!(
        docker_inventory.starts_with("HTTP/1.1 200"),
        "{docker_inventory}"
    );
    assert!(
        docker_inventory.contains("\"id\":\"ext-docker-1\""),
        "{docker_inventory}"
    );
    assert!(
        docker_inventory.contains("\"control\":\"observe\""),
        "{docker_inventory}"
    );
    let podman_inventory = request(&daemon, "GET", "/v1/runtimes/podman/containers", "");
    assert!(
        podman_inventory.starts_with("HTTP/1.1 200"),
        "{podman_inventory}"
    );
    assert!(
        podman_inventory.contains("\"id\":\"ext-podman-1\""),
        "{podman_inventory}"
    );
    let detail = request(
        &daemon,
        "GET",
        "/v1/runtimes/docker/containers/ext-docker-1",
        "",
    );
    assert!(detail.starts_with("HTTP/1.1 200"), "{detail}");
    assert!(detail.contains("\"native\":\"NOT_VERIFIED\""), "{detail}");
    assert!(!detail.contains("argv"), "{detail}");

    // Scenario C: explicit attach/probe-plan/detach is observe-only.
    let attach = serde_json::json!({"runtime":"docker","environment_id":environment});
    let attached = request(
        &daemon,
        "POST",
        "/v1/containers/ext-docker-1/attach",
        &attach.to_string(),
    );
    assert!(attached.starts_with("HTTP/1.1 200"), "{attached}");
    assert!(attached.contains("lifecycle_untouched"), "{attached}");
    let probe = serde_json::json!({"environment_id": environment, "engine": "dsh"});
    let probe_plan = request(
        &daemon,
        "POST",
        "/v1/containers/ext-docker-1/probe-plan",
        &probe.to_string(),
    );
    assert!(probe_plan.starts_with("HTTP/1.1 200"), "{probe_plan}");
    assert!(
        probe_plan.contains("\"approval_required\":true"),
        "{probe_plan}"
    );
    assert!(probe_plan.contains("docker"), "{probe_plan}");
    let detached = request(
        &daemon,
        "DELETE",
        "/v1/containers/ext-docker-1/attach",
        &attach.to_string(),
    );
    assert!(detached.starts_with("HTTP/1.1 200"), "{detached}");
    let log_before_lifecycle = read_log(&daemon);
    assert!(
        !log_before_lifecycle
            .lines()
            .any(|line| line.contains(" create ")
                || line.contains(" start ")
                || line.contains(" stop ")
                || line.contains(" rm ")),
        "external observe operations must not mutate runtime: {log_before_lifecycle}"
    );

    // Scenario B: owned lifecycle through the real CertifiedRuntimeExecutor.
    let (id, created) = create_and_approve(&daemon, &environment, "docker", "req-daemon-docker");
    assert!(created.contains("--network\",\"none\""), "{created}");
    assert!(created.contains("\"--pull\",\"never\""), "{created}");
    for flag in [
        "--cap-drop",
        "--security-opt",
        "--pids-limit",
        "--cpus",
        "--memory",
        "--user",
        "--tmpfs",
    ] {
        assert!(created.contains(flag), "missing {flag}: {created}");
    }
    let scoped = request(
        &daemon,
        "GET",
        &format!("/v1/sandboxes/{id}?environment_id={environment}"),
        "",
    );
    assert!(scoped.starts_with("HTTP/1.1 200"), "{scoped}");
    assert!(scoped.contains("\"state\":\"running\""), "{scoped}");
    assert!(scoped.contains(DOCKER_FULL_ID), "{scoped}");
    assert!(
        scoped.contains("\"execution_mode\":\"runtime_test\""),
        "{scoped}"
    );
    assert!(scoped.contains("\"kind\":\"container\""), "{scoped}");
    let missing_env = request(&daemon, "GET", &format!("/v1/sandboxes/{id}"), "");
    assert!(missing_env.starts_with("HTTP/1.1 400"), "{missing_env}");
    let wrong_env = request(
        &daemon,
        "GET",
        &format!("/v1/sandboxes/{id}?environment_id=env-other"),
        "",
    );
    assert!(wrong_env.starts_with("HTTP/1.1 403"), "{wrong_env}");
    let inspected = request(
        &daemon,
        "GET",
        &format!("/v1/sandboxes/{id}/inspect?environment_id={environment}"),
        "",
    );
    assert!(inspected.starts_with("HTTP/1.1 200"), "{inspected}");
    assert!(
        inspected.contains("\"ownership_verified\":true"),
        "{inspected}"
    );
    assert!(inspected.contains("\"state\":\"running\""), "{inspected}");

    // Actual create argv observed in the fake CLI log, not only the dry plan.
    let log = read_log(&daemon);
    let create_line = log
        .lines()
        .find(|line| line.starts_with("docker ") && line.contains(" create "))
        .expect("docker create was invoked");
    for required in [
        "--network none",
        "--cap-drop ALL",
        "--security-opt no-new-privileges",
        "--pull never",
        "--user 65532:65532",
        "--label harnessport.sandbox=req-daemon-docker",
    ] {
        assert!(
            create_line.contains(required),
            "missing {required}: {create_line}"
        );
    }
    for forbidden in [
        "--privileged",
        "--volume",
        " -v ",
        "--mount",
        "/var/run/docker.sock",
    ] {
        assert!(
            !create_line.contains(forbidden),
            "forbidden {forbidden}: {create_line}"
        );
    }
    assert!(
        log.lines()
            .any(|line| line.starts_with("docker ") && line.contains(" start ")),
        "docker start was invoked: {log}"
    );

    // Stop and remove require explicit plans, with owned inspect before each mutation.
    let stop_plan = request(
        &daemon,
        "POST",
        &format!("/v1/sandboxes/{id}/stop"),
        &serde_json::json!({"environment_id": environment}).to_string(),
    );
    assert!(stop_plan.starts_with("HTTP/1.1 200"), "{stop_plan}");
    let stop_digest = serde_json::from_str::<serde_json::Value>(body(&stop_plan))
        .expect("stop json")["plan_digest"]
        .as_str()
        .expect("stop digest")
        .to_string();
    let still_running = request(
        &daemon,
        "GET",
        &format!("/v1/sandboxes/{id}?environment_id={environment}"),
        "",
    );
    assert!(
        still_running.contains("\"state\":\"running\""),
        "{still_running}"
    );
    let stop_approve = serde_json::json!({
        "environment_id": environment,
        "plan_digest": stop_digest,
        "action": "stop"
    });
    let stopped = request(
        &daemon,
        "POST",
        &format!("/v1/sandboxes/{id}/approve"),
        &stop_approve.to_string(),
    );
    assert!(stopped.starts_with("HTTP/1.1 200"), "{stopped}");
    let after_stop = request(
        &daemon,
        "GET",
        &format!("/v1/sandboxes/{id}?environment_id={environment}"),
        "",
    );
    assert!(after_stop.contains("\"state\":\"stopped\""), "{after_stop}");
    let stop_log = read_log(&daemon);
    assert!(
        stop_log
            .lines()
            .any(|line| line.starts_with("docker ") && line.contains(" stop ")),
        "{stop_log}"
    );
    let remove_plan = request(
        &daemon,
        "DELETE",
        &format!("/v1/sandboxes/{id}"),
        &serde_json::json!({"environment_id": environment}).to_string(),
    );
    assert!(remove_plan.starts_with("HTTP/1.1 200"), "{remove_plan}");
    let remove_digest = serde_json::from_str::<serde_json::Value>(body(&remove_plan))
        .expect("remove json")["plan_digest"]
        .as_str()
        .expect("remove digest")
        .to_string();
    let remove_approve = serde_json::json!({
        "environment_id": environment,
        "plan_digest": remove_digest,
        "action": "remove"
    });
    let removed = request(
        &daemon,
        "POST",
        &format!("/v1/sandboxes/{id}/approve"),
        &remove_approve.to_string(),
    );
    assert!(removed.starts_with("HTTP/1.1 200"), "{removed}");
    let gone = request(
        &daemon,
        "GET",
        &format!("/v1/sandboxes/{id}?environment_id={environment}"),
        "",
    );
    assert!(gone.starts_with("HTTP/1.1 404"), "{gone}");
    let full_log = read_log(&daemon);
    assert!(
        full_log
            .lines()
            .any(|line| line.starts_with("docker ") && line.contains(" rm ")),
        "{full_log}"
    );
    assert!(
        full_log
            .lines()
            .filter(|line| line.starts_with("docker ") && line.contains(" inspect "))
            .count()
            >= 3,
        "inspect before stop/remove plus owned inspect route expected: {full_log}"
    );
    let _ = daemon.root;
}

#[test]
fn shipped_daemon_restart_marks_running_interrupted_and_reconciles_with_owned_inspect() {
    let root = temp_root("restart");
    let environment = harnessportd::local_runtime_environment_id()
        .expect("local environment")
        .as_str()
        .to_string();
    let grants = [
        "container.inspect",
        "sandbox.create",
        "sandbox.approve",
        "sandbox.stop",
        "sandbox.remove",
        "sandbox.reconcile",
    ];
    let (id, first) = {
        let daemon = start_daemon(
            &root,
            "docker",
            &environment,
            DOCKER_FULL_ID,
            "docker-daemon-A",
            &grants,
        );
        let (id, _) = create_and_approve(&daemon, &environment, "docker", "req-daemon-restart");
        (id, daemon)
    };
    // `first` is dropped here, killing the daemon process while the durable
    // ownership record stays in the state directory.
    drop(first);
    let second = start_daemon(
        &root,
        "docker",
        &environment,
        DOCKER_FULL_ID,
        "docker-daemon-A",
        &grants,
    );
    let recovered = request(
        &second,
        "GET",
        &format!("/v1/sandboxes/{id}?environment_id={environment}"),
        "",
    );
    assert!(recovered.starts_with("HTTP/1.1 200"), "{recovered}");
    assert!(
        recovered.contains("\"state\":\"interrupted\""),
        "{recovered}"
    );
    let reconcile = request(
        &second,
        "POST",
        &format!("/v1/sandboxes/{id}/reconcile"),
        &serde_json::json!({"environment_id": environment}).to_string(),
    );
    assert!(reconcile.starts_with("HTTP/1.1 200"), "{reconcile}");
    assert!(reconcile.contains("\"reconciled\":true"), "{reconcile}");
    assert!(
        reconcile.contains("\"inspected_state\":\"running\""),
        "{reconcile}"
    );
    let after = request(
        &second,
        "GET",
        &format!("/v1/sandboxes/{id}?environment_id={environment}"),
        "",
    );
    assert!(after.contains("\"state\":\"running\""), "{after}");
    let inspected = request(
        &second,
        "GET",
        &format!("/v1/sandboxes/{id}/inspect?environment_id={environment}"),
        "",
    );
    assert!(inspected.starts_with("HTTP/1.1 200"), "{inspected}");
    let log = read_log(&second);
    assert!(
        log.lines()
            .any(|line| line.starts_with("docker ") && line.contains(" inspect ")),
        "{log}"
    );
}

#[test]
fn shipped_daemon_podman_fixture_uses_url_flag_and_pinned_identity() {
    let root = temp_root("podman");
    let environment = harnessportd::local_runtime_environment_id()
        .expect("local environment")
        .as_str()
        .to_string();
    let grants = [
        "container.inspect",
        "container.attach",
        "sandbox.create",
        "sandbox.approve",
        "sandbox.stop",
        "sandbox.remove",
    ];
    let daemon = start_daemon(
        &root,
        "podman",
        &environment,
        PODMAN_FULL_ID,
        "podman-daemon-A",
        &grants,
    );
    let (id, created) = create_and_approve(&daemon, &environment, "podman", "req-daemon-podman");
    let plan = &body(&created);
    assert!(plan.contains("\"argv\":[\"podman\",\"--url\""), "{plan}");
    assert!(plan.contains("\"--network\",\"none\""), "{plan}");
    let running = request(
        &daemon,
        "GET",
        &format!("/v1/sandboxes/{id}?environment_id={environment}"),
        "",
    );
    assert!(running.contains("\"state\":\"running\""), "{running}");
    assert!(running.contains(PODMAN_FULL_ID), "{running}");
    let inspected = request(
        &daemon,
        "GET",
        &format!("/v1/sandboxes/{id}/inspect?environment_id={environment}"),
        "",
    );
    assert!(inspected.starts_with("HTTP/1.1 200"), "{inspected}");
    let log = read_log(&daemon);
    let podman_create = log
        .lines()
        .find(|line| line.starts_with("podman ") && line.contains(" create "))
        .expect("podman create invoked");
    assert!(podman_create.contains("--url unix://"), "{podman_create}");
    assert!(podman_create.contains("--network none"), "{podman_create}");
    assert!(podman_create.contains("--cap-drop ALL"), "{podman_create}");
    assert!(podman_create.contains("--pull never"), "{podman_create}");
    let docker_lifecycle = log.lines().any(|line| {
        line.starts_with("docker ")
            && (line.contains(" create ")
                || line.contains(" start ")
                || line.contains(" stop ")
                || line.contains(" rm "))
    });
    assert!(
        !docker_lifecycle,
        "docker provider must stay independent: {log}"
    );

    // Provider/authorization negatives through the shipped daemon.
    let wrong_runtime = serde_json::json!({
        "runtime": "docker",
        "environment_id": environment,
        "profile_id": "sandbox-basic",
        "request_key": "req-daemon-wrong-runtime"
    });
    let rejected = request(&daemon, "POST", "/v1/sandboxes", &wrong_runtime.to_string());
    assert!(rejected.starts_with("HTTP/1.1 200"), "{rejected}");
    let rejected_json: serde_json::Value = serde_json::from_str(body(&rejected)).expect("json");
    assert_eq!(rejected_json["sandbox"]["execution_mode"], "plan_only");
    let wrong_id = rejected_json["sandbox"]["id"].as_str().expect("id");
    let wrong_digest = rejected_json["plan_digest"].as_str().expect("digest");
    let approve_wrong = serde_json::json!({
        "environment_id": environment,
        "plan_digest": wrong_digest
    });
    let denied_wrong = request(
        &daemon,
        "POST",
        &format!("/v1/sandboxes/{wrong_id}/approve"),
        &approve_wrong.to_string(),
    );
    assert!(denied_wrong.starts_with("HTTP/1.1 501"), "{denied_wrong}");
    let log_after_wrong = read_log(&daemon);
    assert!(
        !log_after_wrong
            .lines()
            .any(|line| line.starts_with("docker ") && line.contains(" create ")),
        "wrong-runtime plan must not execute docker create: {log_after_wrong}"
    );
    let wrong_env = request(
        &daemon,
        "GET",
        &format!("/v1/sandboxes/{id}/inspect?environment_id=env-other"),
        "",
    );
    assert!(wrong_env.starts_with("HTTP/1.1 403"), "{wrong_env}");
    let attach = serde_json::json!({"runtime":"podman","environment_id":"env-other"});
    let attach_denied = request(
        &daemon,
        "POST",
        "/v1/containers/ext-podman-1/attach",
        &attach.to_string(),
    );
    assert!(attach_denied.starts_with("HTTP/1.1 403"), "{attach_denied}");
}

#[test]
fn shipped_daemon_missing_grant_denies_approve_before_any_runtime_mutation() {
    let root = temp_root("grant");
    let environment = harnessportd::local_runtime_environment_id()
        .expect("local environment")
        .as_str()
        .to_string();
    let daemon = start_daemon(
        &root,
        "docker",
        &environment,
        DOCKER_FULL_ID,
        "docker-daemon-A",
        &["sandbox.create"],
    );
    let create = serde_json::json!({
        "runtime": "docker",
        "environment_id": environment,
        "profile_id": "sandbox-basic",
        "request_key": "req-daemon-no-approve"
    });
    let created = request(&daemon, "POST", "/v1/sandboxes", &create.to_string());
    assert!(created.starts_with("HTTP/1.1 200"), "{created}");
    let created_json: serde_json::Value = serde_json::from_str(body(&created)).expect("json");
    let id = created_json["sandbox"]["id"].as_str().expect("id");
    let digest = created_json["plan_digest"].as_str().expect("digest");
    let approve = serde_json::json!({"environment_id": environment, "plan_digest": digest});
    let denied = request(
        &daemon,
        "POST",
        &format!("/v1/sandboxes/{id}/approve"),
        &approve.to_string(),
    );
    assert!(denied.starts_with("HTTP/1.1 403"), "{denied}");
    let log = read_log(&daemon);
    assert!(
        !log.lines().any(|line| line.starts_with("docker ")
            && (line.contains(" create ") || line.contains(" start "))),
        "missing grant must deny before runtime dispatch: {log}"
    );
}
