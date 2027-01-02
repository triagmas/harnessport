use async_trait::async_trait;
use harnessport_environments::command::{CommandOutput, CommandRunner};
use harnessport_protocol::errors::{ErrorCode, PortError};
use harnessport_protocol::identity::EnvironmentId;
use harnessport_runtimes::{
    CliRuntimeProvider, ContainerState, Control, Origin, RuntimeInventory, RuntimeKind,
    RuntimeProvider, dedup_inventory,
};
use std::collections::VecDeque;
use std::ffi::OsString;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct FakeRunner {
    outputs: Mutex<VecDeque<Result<CommandOutput, PortError>>>,
    calls: Arc<Mutex<Vec<Vec<String>>>>,
}

#[async_trait]
impl CommandRunner for FakeRunner {
    async fn run(
        &self,
        _executable: &Path,
        argv: &[OsString],
        _timeout: Duration,
        _max_bytes: usize,
    ) -> Result<CommandOutput, PortError> {
        self.calls.lock().expect("calls").push(
            argv.iter()
                .map(|item| item.to_string_lossy().into_owned())
                .collect(),
        );
        self.outputs
            .lock()
            .expect("outputs")
            .pop_front()
            .expect("нет вывода")
    }
}

fn output(text: &str) -> CommandOutput {
    CommandOutput {
        status: 0,
        stdout: text.as_bytes().to_vec(),
        truncated: false,
    }
}

type Calls = Arc<Mutex<Vec<Vec<String>>>>;

fn provider(
    kind: RuntimeKind,
    outputs: Vec<CommandOutput>,
) -> (CliRuntimeProvider<FakeRunner>, Calls) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let runner = FakeRunner {
        outputs: Mutex::new(outputs.into_iter().map(Ok).collect()),
        calls: calls.clone(),
    };
    let socket =
        (kind == RuntimeKind::Podman).then(|| std::path::PathBuf::from("/run/podman/podman.sock"));
    (
        CliRuntimeProvider::new(runner, kind, EnvironmentId::new("env-host").expect("id"))
            .with_podman_socket(socket),
        calls,
    )
}

const DOCKER_PS: &str = r#"{"ID":"abc123","Names":"dsh-agent","Image":"ghcr.io/acme/dsh:1","State":"running","Labels":"harnessport.engine=dsh,com.docker.compose.project=work,SECRET=hunter2"}
{"ID":"def456","Names":"old-agent","Image":"ghcr.io/acme/pi:2","State":"exited","Labels":"com.docker.compose.service=pi"}"#;

#[tokio::test]
async fn docker_inventory_is_sanitized_and_read_only() {
    let (provider, calls) = provider(
        RuntimeKind::Docker,
        vec![
            output("default\n"),
            output("unix:///var/run/docker.sock\n"),
            output("daemon-id\n"),
            output(DOCKER_PS),
        ],
    );
    let inventory = provider.discover().await.expect("discover");
    assert_eq!(inventory.runtimes.len(), 1);
    assert_eq!(inventory.containers.len(), 2);
    let running = &inventory.containers[0];
    assert_eq!(running.state, ContainerState::Running);
    assert_eq!(running.engine_candidates, vec!["dsh"]);
    assert_eq!(running.origin, Origin::External);
    assert_eq!(running.control, Control::Observe);
    assert!(!running.labels.contains_key("SECRET"));
    let json = serde_json::to_string(&inventory).expect("json");
    assert!(!json.contains("hunter2"));
    assert!(!json.contains("SECRET"));
    assert_eq!(inventory.containers[1].state, ContainerState::Stopped);
    let calls = calls.lock().expect("calls");
    assert_eq!(calls[0], vec!["context", "show"]);
    assert_eq!(calls[1][0], "context");
    assert_eq!(calls[2][0], "-H");
    assert!(calls[2].contains(&"info".to_string()));
    for call in calls.iter() {
        assert!(
            !call
                .iter()
                .any(|arg| matches!(arg.as_str(), "start" | "stop" | "rm" | "exec" | "run"))
        );
    }
}

#[tokio::test]
async fn podman_array_and_labels_object_are_parsed() {
    let text = r#"[{"Id":"p1","Names":"codex-box","Image":"localhost/codex:latest","State":"running","Labels":{"harnessport.engine":"codex","SECRET":"x"}},{"Id":"p2","Names":"stopped","Image":"image","State":"exited","Labels":{}}]"#;
    let (provider, _calls) = provider(
        RuntimeKind::Podman,
        vec![output("podman-id\n"), output(text)],
    );
    let inventory = provider.discover().await.expect("discover");
    assert_eq!(inventory.containers.len(), 2);
    assert_eq!(inventory.containers[0].engine_candidates, vec!["codex"]);
    assert!(!inventory.containers[0].labels.contains_key("SECRET"));
    assert_eq!(inventory.containers[1].state, ContainerState::Stopped);
}

#[tokio::test]
async fn missing_runtime_is_not_installed() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let runner = FakeRunner {
        outputs: Mutex::new(VecDeque::from([Err(PortError::new(
            ErrorCode::NotInstalled,
            "docker not found",
        ))])),
        calls,
    };
    let provider = CliRuntimeProvider::new(
        runner,
        RuntimeKind::Docker,
        EnvironmentId::new("env-host").expect("id"),
    );
    let error = provider.discover().await.expect_err("нет runtime");
    assert_eq!(error.code, ErrorCode::NotInstalled);
}

#[test]
fn dedup_merges_same_endpoint_and_keeps_distinct() {
    let env = EnvironmentId::new("env-host").expect("id");
    let mut first = RuntimeInventory::default();
    first.runtimes.push(harnessport_runtimes::RuntimeRef {
        environment_id: env.clone(),
        kind: RuntimeKind::Docker,
        endpoint: "local:docker:same".to_string(),
    });
    let mut second = RuntimeInventory::default();
    second.runtimes.push(harnessport_runtimes::RuntimeRef {
        environment_id: EnvironmentId::new("env-wsl").expect("id"),
        kind: RuntimeKind::Docker,
        endpoint: "local:docker:same".to_string(),
    });
    let merged = dedup_inventory(vec![first, second]);
    assert_eq!(merged.runtimes.len(), 1, "общий daemon не дублируется");
}

#[tokio::test]
async fn remote_context_is_rejected_without_info_or_ps() {
    let (provider, calls) = provider(RuntimeKind::Docker, vec![output("production\n")]);
    let error = provider.discover().await.expect_err("remote context");
    assert_eq!(error.code, ErrorCode::Unsupported);
    let calls = calls.lock().expect("calls");
    assert_eq!(calls.len(), 1, "после отказа не должно быть info/ps");
    assert!(!calls.iter().any(|call| call.contains(&"ps".to_string())));
}

#[tokio::test]
async fn ps_is_pinned_to_verified_transport_uri() {
    let (provider, calls) = provider(
        RuntimeKind::Docker,
        vec![
            output("default\n"),
            output("unix:///var/run/docker.sock\n"),
            output("daemon-id\n"),
            output(DOCKER_PS),
        ],
    );
    provider.discover().await.expect("discover");
    let calls = calls.lock().expect("calls");
    let ps = calls
        .iter()
        .find(|call| call.contains(&"ps".to_string()))
        .expect("ps");
    let position = ps.iter().position(|item| item == "-H").expect("-H");
    assert_eq!(ps[position + 1], "unix:///var/run/docker.sock");
    assert!(!ps.iter().any(|item| item.starts_with("local:")));
}

#[tokio::test]
async fn image_substring_is_not_an_engine_candidate() {
    let text = r#"{"ID":"pg1","Names":"postgres","Image":"postgres:16-alpine","State":"running","Labels":{}}"#;
    let runner = FakeRunner {
        outputs: Mutex::new(VecDeque::from([
            Ok(output("default\n")),
            Ok(output("unix:///var/run/docker.sock\n")),
            Ok(output("id\n")),
            Ok(output(text)),
        ])),
        calls: Arc::new(Mutex::new(Vec::new())),
    };
    let provider = CliRuntimeProvider::new(
        runner,
        RuntimeKind::Docker,
        EnvironmentId::new("env").expect("id"),
    );
    let inventory = provider.discover().await.expect("discover");
    assert!(
        inventory.containers[0].engine_candidates.is_empty(),
        "alpine не должен считаться pi: {:?}",
        inventory.containers[0].engine_candidates
    );
}

#[tokio::test]
async fn invalid_label_values_and_unknown_engine_are_dropped() {
    let long = "a".repeat(200);
    let text = format!(
        r#"{{"ID":"x1","Names":"n","Image":"plain","State":"running","Labels":"com.docker.compose.project={long},com.docker.compose.service=ok,harnessport.engine=evil"}}"#
    );
    let runner = FakeRunner {
        outputs: Mutex::new(VecDeque::from([
            Ok(output("default\n")),
            Ok(output("unix:///var/run/docker.sock\n")),
            Ok(output("id\n")),
            Ok(output(&text)),
        ])),
        calls: Arc::new(Mutex::new(Vec::new())),
    };
    let provider = CliRuntimeProvider::new(
        runner,
        RuntimeKind::Docker,
        EnvironmentId::new("env").expect("id"),
    );
    let inventory = provider.discover().await.expect("discover");
    let container = &inventory.containers[0];
    assert!(!container.labels.contains_key("com.docker.compose.project"));
    assert_eq!(
        container
            .labels
            .get("com.docker.compose.service")
            .map(String::as_str),
        Some("ok")
    );
    assert!(
        container.engine_candidates.is_empty(),
        "неизвестный engine отброшен"
    );
}

#[tokio::test]
async fn podman_injected_local_endpoint_is_pinned() {
    let (podman, _calls) = provider(
        RuntimeKind::Podman,
        vec![output("podman-id\n"), output("[]")],
    );
    let inventory = podman.discover().await.expect("локальный store");
    assert_eq!(inventory.containers.len(), 0);
    assert_eq!(inventory.runtimes.len(), 1);
}

#[tokio::test]
async fn podman_first_call_is_pinned_to_local_socket() {
    let (podman, calls) = provider(
        RuntimeKind::Podman,
        vec![output("podman-id\n"), output("[]")],
    );
    podman.discover().await.expect("discover");
    let calls = calls.lock().expect("calls");
    let first = calls[0].clone();
    assert_eq!(first[0], "--url", "каждый вызов pin-ится");
    assert_eq!(first[1], "unix:///run/podman/podman.sock");
    assert_eq!(first[2], "info");
    assert_eq!(first[3], "--format");
    assert_eq!(
        first[4], "{{.Host.Hostname}}",
        "официальный template Podman info"
    );
    let ps = calls[1].clone();
    assert_eq!(ps[0], "--url");
    assert_eq!(ps[1], "unix:///run/podman/podman.sock");
}

#[tokio::test]
async fn podman_names_array_and_malformed_id_are_handled() {
    let text = r#"[{"Id":"aaaaaaaaaaaaaaaa","Names":["alpha","beta"],"Image":"img","State":"running","Labels":{}},{"Id":"bad id","Names":"bad","Image":"img","State":"running","Labels":{}}]"#;
    let (podman, _calls) = provider(RuntimeKind::Podman, vec![output("id\n"), output(text)]);
    let inventory = podman.discover().await.expect("discover");
    assert_eq!(inventory.containers.len(), 1, "malformed ID отброшен");
    assert_eq!(inventory.containers[0].name, "alpha");
}

#[tokio::test]
async fn docker_invalid_endpoint_is_rejected_before_info() {
    let (provider, calls) = provider(
        RuntimeKind::Docker,
        vec![
            output("default\n"),
            output("npipe://server/pipe/docker_engine\n"),
        ],
    );
    let error = provider.discover().await.expect_err("remote npipe");
    assert_eq!(error.code, ErrorCode::Unsupported);
    let calls = calls.lock().expect("calls");
    assert_eq!(calls.len(), 2, "info/ps не вызываются");
    assert!(!calls.iter().any(|call| call.contains(&"info".to_string())));
}

#[tokio::test]
async fn docker_local_named_pipe_is_accepted_and_pinned() {
    let (provider, calls) = provider(
        RuntimeKind::Docker,
        vec![
            output("default\n"),
            output("npipe:////./pipe/docker_engine\n"),
            output("daemon-id\n"),
            output(DOCKER_PS),
        ],
    );
    let inventory = provider.discover().await.expect("local npipe");
    assert_eq!(inventory.containers.len(), 2);
    let calls = calls.lock().expect("calls");
    assert_eq!(calls[2][0], "-H");
    assert_eq!(calls[2][1], "npipe:////./pipe/docker_engine");
    assert_eq!(calls[3][0], "-H");
    assert_eq!(calls[3][1], "npipe:////./pipe/docker_engine");
}

#[tokio::test]
async fn docker_desktop_linux_context_is_accepted_after_local_endpoint_check() {
    let (provider, calls) = provider(
        RuntimeKind::Docker,
        vec![
            output("desktop-linux\n"),
            output("unix:///Users/dev/.docker/run/docker.sock\n"),
            output("daemon-id\n"),
            output(DOCKER_PS),
        ],
    );
    let inventory = provider.discover().await.expect("docker desktop local");
    assert_eq!(inventory.containers.len(), 2);
    assert_eq!(inventory.runtimes[0].endpoint, "local:docker:daemon-id");
    let calls = calls.lock().expect("calls");
    assert_eq!(calls[0], vec!["context", "show"]);
    assert_eq!(calls[1][0], "context");
    assert_eq!(calls[1][1], "inspect");
    assert_eq!(calls[1][2], "desktop-linux");
    assert_eq!(calls[2][0], "-H");
    assert_eq!(calls[2][1], "unix:///Users/dev/.docker/run/docker.sock");
    assert!(calls[2].contains(&"info".to_string()));
    assert!(calls[3].contains(&"ps".to_string()));
}

#[tokio::test]
async fn docker_desktop_context_with_remote_endpoint_is_rejected_before_info() {
    let (provider, calls) = provider(
        RuntimeKind::Docker,
        vec![output("desktop-linux\n"), output("tcp://10.0.0.5:2375\n")],
    );
    let error = provider.discover().await.expect_err("remote endpoint");
    assert_eq!(error.code, ErrorCode::Unsupported);
    let calls = calls.lock().expect("calls");
    assert_eq!(
        calls.len(),
        2,
        "info/ps не вызываются после remote endpoint"
    );
    assert!(!calls.iter().any(|call| call.contains(&"info".to_string())));
    assert!(!calls.iter().any(|call| call.contains(&"ps".to_string())));
}
