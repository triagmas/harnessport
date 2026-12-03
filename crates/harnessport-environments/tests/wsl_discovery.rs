use async_trait::async_trait;
use harnessport_environments::DiscoveryScope;
use harnessport_environments::command::{CommandOutput, CommandRunner};
use harnessport_environments::wsl::{
    ConnectorGrant, ConnectorSession, ConnectorSpawner, WslProvider, decode_wsl_output,
    parse_wsl_verbose,
};
use harnessport_protocol::errors::{ErrorCode, PortError};
use harnessport_protocol::identity::{EnvironmentState, HostOs};
use std::collections::VecDeque;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn utf16le_with_bom(text: &str) -> Vec<u8> {
    let mut bytes = vec![0xFF, 0xFE];
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

const TABLE: &str = "  NAME            STATE           VERSION\r\n* Ubuntu-24.04    Running         2\r\n  Debian          Stopped         2\r\n  Localized       Не запущено     2\r\n";

#[test]
fn decodes_utf16le_bom_and_crlf() {
    let decoded = decode_wsl_output(&utf16le_with_bom(TABLE));
    assert!(decoded.contains("Ubuntu-24.04"));
    assert!(!decoded.contains('\r'));
}

#[test]
fn parses_states_and_keeps_unknown_localized() {
    let distros = parse_wsl_verbose(TABLE).expect("parse");
    assert_eq!(distros.len(), 3);
    assert_eq!(distros[0].name, "Ubuntu-24.04");
    assert_eq!(distros[0].state, EnvironmentState::Online);
    assert_eq!(distros[1].state, EnvironmentState::Offline);
    assert_eq!(
        distros[2].state,
        EnvironmentState::Unknown,
        "локализованный статус — unknown"
    );
    assert_eq!(distros[0].version, Some(2));
}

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
            .expect("нет заготовленного вывода")
    }
}

#[derive(Default)]
struct FakeSpawner {
    calls: Arc<Mutex<Vec<Vec<String>>>>,
}

#[async_trait]
impl ConnectorSpawner for FakeSpawner {
    async fn spawn(
        &self,
        _executable: &Path,
        argv: &[OsString],
        _environment_id: harnessport_protocol::identity::EnvironmentId,
    ) -> Result<ConnectorSession, PortError> {
        self.calls.lock().expect("calls").push(
            argv.iter()
                .map(|item| item.to_string_lossy().into_owned())
                .collect(),
        );
        Err(PortError::new(
            ErrorCode::NotInstalled,
            "fake: helper не установлен",
        ))
    }
}

type Provider = WslProvider<FakeRunner, FakeSpawner>;
type Calls = Arc<Mutex<Vec<Vec<String>>>>;

fn provider() -> (Provider, Calls, Calls) {
    let runner_calls = Arc::new(Mutex::new(Vec::new()));
    let spawner_calls = Arc::new(Mutex::new(Vec::new()));
    let runner = FakeRunner {
        outputs: Mutex::new(VecDeque::from([
            Ok(CommandOutput {
                status: 0,
                stdout: utf16le_with_bom(TABLE),
                truncated: false,
            }),
            Ok(CommandOutput {
                status: 0,
                stdout: utf16le_with_bom(TABLE),
                truncated: false,
            }),
        ])),
        calls: runner_calls.clone(),
    };
    let spawner = FakeSpawner {
        calls: spawner_calls.clone(),
    };
    (
        WslProvider::new(runner, spawner, PathBuf::from("wsl.exe"), HostOs::Windows),
        runner_calls,
        spawner_calls,
    )
}

fn provider_with_output(stdout: Vec<u8>) -> (Provider, Calls, Calls) {
    let runner_calls = Arc::new(Mutex::new(Vec::new()));
    let spawner_calls = Arc::new(Mutex::new(Vec::new()));
    let runner = FakeRunner {
        outputs: Mutex::new(VecDeque::from([Ok(CommandOutput {
            status: 0,
            stdout,
            truncated: false,
        })])),
        calls: runner_calls.clone(),
    };
    let spawner = FakeSpawner {
        calls: spawner_calls.clone(),
    };
    (
        WslProvider::new(runner, spawner, PathBuf::from("wsl.exe"), HostOs::Windows),
        runner_calls,
        spawner_calls,
    )
}

fn connector_path() -> std::path::PathBuf {
    std::path::PathBuf::from("/opt/harnessport/connector")
}

fn scope() -> DiscoveryScope {
    DiscoveryScope {
        permitted_hosts: vec![HostOs::Linux],
        permitted_roots: vec![std::env::temp_dir()],
        include_stopped: true,
    }
}

#[tokio::test]
async fn discovery_never_starts_distro() {
    let (provider, runner_calls, _spawner_calls) = provider();
    let found = provider.discover(&scope()).await.expect("discover");
    assert_eq!(found.len(), 3);
    let calls = runner_calls.lock().expect("calls");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0], vec!["--list", "--verbose"]);
    assert!(!calls[0].iter().any(|item| item == "--exec"));
    assert_eq!(found[1].state, EnvironmentState::Offline);
}

#[tokio::test]
async fn connect_requires_explicit_grant_and_does_not_spawn() {
    let (provider, _runner_calls, spawner_calls) = provider();
    provider.discover(&scope()).await.expect("discover");
    let known = provider.known();
    let id = harnessport_environments::stable_environment_id(
        HostOs::Linux,
        harnessport_protocol::identity::EnvironmentKind::WslDistro,
        &format!("wsl://{}", known[0].name),
    )
    .expect("id");
    let denied = ConnectorGrant {
        environment_id: id.clone(),
        allow_connect: false,
        allow_boot: false,
        trusted_helper_roots: vec![std::path::PathBuf::from("/opt")],
    };
    let error = provider
        .connect(&denied, connector_path().as_path())
        .await
        .expect_err("без grant нельзя");
    assert_eq!(error.code, ErrorCode::PermissionRequired);
    assert!(
        spawner_calls.lock().expect("calls").is_empty(),
        "отказ не должен спавнить"
    );

    let allowed = ConnectorGrant {
        environment_id: id,
        allow_connect: true,
        allow_boot: false,
        trusted_helper_roots: vec![std::path::PathBuf::from("/opt")],
    };
    let error = provider
        .connect(&allowed, connector_path().as_path())
        .await
        .expect_err("fake spawner возвращает ошибку");
    assert_eq!(error.code, ErrorCode::NotInstalled);
    let calls = spawner_calls.lock().expect("calls");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0][0], "-d");
    assert!(calls[0].iter().any(|item| item == "--exec"));
}

#[tokio::test]
async fn unknown_environment_is_rejected_before_spawn() {
    let (provider, _runner_calls, spawner_calls) = provider();
    provider.discover(&scope()).await.expect("discover");
    let grant = ConnectorGrant {
        environment_id: harnessport_protocol::identity::EnvironmentId::new("env-unknown")
            .expect("id"),
        allow_connect: true,
        allow_boot: false,
        trusted_helper_roots: vec![std::path::PathBuf::from("/opt")],
    };
    let error = provider
        .connect(&grant, connector_path().as_path())
        .await
        .expect_err("неизвестная среда");
    assert_eq!(error.code, ErrorCode::SessionNotFound);
    assert!(spawner_calls.lock().expect("calls").is_empty());
}

#[tokio::test]
async fn non_windows_host_cannot_discover_wsl() {
    let runner = FakeRunner {
        outputs: Mutex::new(VecDeque::new()),
        calls: Arc::new(Mutex::new(Vec::new())),
    };
    let provider = WslProvider::new(
        runner,
        FakeSpawner::default(),
        PathBuf::from("wsl.exe"),
        HostOs::Linux,
    );
    let error = provider.discover(&scope()).await.expect_err("не Windows");
    assert_eq!(error.code, ErrorCode::Unsupported);
}

#[cfg(unix)]
#[tokio::test]
async fn disconnect_kills_only_own_child() {
    let child = tokio::process::Command::new("/bin/sleep")
        .arg("30")
        .kill_on_drop(true)
        .spawn()
        .expect("sleep");
    let session = ConnectorSession::new(
        child,
        harnessport_protocol::identity::EnvironmentId::new("env-test").expect("id"),
    );
    session.disconnect().await.expect("disconnect");
}

#[tokio::test]
async fn utf16_without_bom_is_decoded() {
    let bytes: Vec<u8> = TABLE
        .encode_utf16()
        .flat_map(|unit| unit.to_le_bytes())
        .collect();
    let (provider, _calls, _spawner) = provider_with_output(bytes);
    let items = provider.discover(&scope()).await.expect("discover");
    assert_eq!(items.len(), 3);
}

#[tokio::test]
async fn failed_verbose_falls_back_to_quiet_names_only() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let runner = FakeRunner {
        outputs: Mutex::new(VecDeque::from([
            Err(PortError::new(ErrorCode::NotInstalled, "verbose нет")),
            Ok(CommandOutput {
                status: 0,
                stdout: b"Ubuntu\nDebian\n".to_vec(),
                truncated: false,
            }),
        ])),
        calls: calls.clone(),
    };
    let provider = WslProvider::new(
        runner,
        FakeSpawner {
            calls: Arc::new(Mutex::new(Vec::new())),
        },
        PathBuf::from("wsl.exe"),
        HostOs::Windows,
    );
    let items = provider.discover(&scope()).await.expect("fallback");
    assert_eq!(items.len(), 2);
    assert!(
        items
            .iter()
            .all(|item| item.state == EnvironmentState::Unknown)
    );
    let calls = calls.lock().expect("calls");
    assert_eq!(calls[1], vec!["--list", "--quiet"]);
}

#[tokio::test]
async fn failed_quiet_is_rejected() {
    let runner = FakeRunner {
        outputs: Mutex::new(VecDeque::from([
            Err(PortError::new(ErrorCode::NotInstalled, "verbose нет")),
            Ok(CommandOutput {
                status: 1,
                stdout: Vec::new(),
                truncated: false,
            }),
        ])),
        calls: Arc::new(Mutex::new(Vec::new())),
    };
    let provider = WslProvider::new(
        runner,
        FakeSpawner {
            calls: Arc::new(Mutex::new(Vec::new())),
        },
        PathBuf::from("wsl.exe"),
        HostOs::Windows,
    );
    let error = provider.discover(&scope()).await.expect_err("quiet сбой");
    assert_eq!(error.code, ErrorCode::EngineError);
}

#[tokio::test]
async fn duplicate_distros_are_deduped() {
    let table = format!("{TABLE}Ubuntu-24.04 Running 2\n");
    let bytes: Vec<u8> = table
        .encode_utf16()
        .flat_map(|unit| unit.to_le_bytes())
        .collect();
    let (provider, _calls, _spawner) = provider_with_output(bytes);
    let items = provider.discover(&scope()).await.expect("discover");
    assert_eq!(items.len(), 3, "дубликат Ubuntu отброшен");
}

#[tokio::test]
async fn failed_refresh_clears_previously_known_distros() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let runner = FakeRunner {
        outputs: Mutex::new(VecDeque::from([
            Ok(CommandOutput {
                status: 0,
                stdout: utf16le_with_bom(TABLE),
                truncated: false,
            }),
            Ok(CommandOutput {
                status: 0,
                stdout: utf16le_with_bom(TABLE),
                truncated: true,
            }),
            Ok(CommandOutput {
                status: 1,
                stdout: Vec::new(),
                truncated: false,
            }),
        ])),
        calls: calls.clone(),
    };
    let provider = WslProvider::new(
        runner,
        FakeSpawner {
            calls: Arc::new(Mutex::new(Vec::new())),
        },
        PathBuf::from("wsl.exe"),
        HostOs::Windows,
    );
    provider.discover(&scope()).await.expect("первый");
    assert!(!provider.known().is_empty());
    let error = provider
        .discover(&scope())
        .await
        .expect_err("неполный verbose + сбой quiet");
    assert_eq!(error.code, ErrorCode::EngineError);
    assert!(provider.known().is_empty(), "stale snapshot очищен");
}

#[test]
fn localized_header_is_not_a_distro() {
    let text =
        "  ИМЯ             СОСТОЯНИЕ       ВЕРСИЯ\r\n* Ubuntu-24.04    Running         2\r\n";
    let distros = parse_wsl_verbose(text).expect("parse");
    assert_eq!(distros.len(), 1);
    assert_eq!(distros[0].name, "Ubuntu-24.04");
}
