//! Headless Core daemon helpers: read-only doctor.

use harnessport_environments::DiscoveryScope;
use harnessport_environments::command::SystemCommandRunner;
use harnessport_environments::local::{EngineCandidate, FsProbe, LocalProvider};
use harnessport_environments::wsl::WslProvider;
use harnessport_protocol::errors::PortError;
use harnessport_protocol::identity::HostOs;
use harnessport_runtimes::{CliRuntimeProvider, RuntimeKind, RuntimeProvider};
use std::path::PathBuf;

/// Заполняет инвентарь Core при старте демона (read-only, без запуска движков).
pub async fn refresh_inventory(state: &harnessport_core::api::CoreState) -> Result<(), PortError> {
    let host = harnessport_environments::current_host();
    let roots = match host {
        HostOs::Windows => harnessport_environments::windows::default_roots(),
        HostOs::MacOs => harnessport_environments::macos::default_roots(),
        HostOs::Linux => harnessport_environments::linux::default_roots(),
    };
    let scope = DiscoveryScope {
        permitted_hosts: vec![host],
        permitted_roots: roots,
        include_stopped: true,
    };
    let local = LocalProvider::new(FsProbe, host);
    use harnessport_environments::EnvironmentProvider;
    let mut environments = local.discover(&scope).await?;
    if host == HostOs::Windows {
        let wsl_scope = DiscoveryScope {
            permitted_hosts: vec![HostOs::Linux],
            permitted_roots: Vec::new(),
            include_stopped: true,
        };
        let provider = WslProvider::new(
            SystemCommandRunner,
            SystemConnectorSpawner,
            PathBuf::from("wsl.exe"),
            host,
        );
        if let Ok(items) = provider.discover(&wsl_scope).await {
            environments.extend(items);
        }
    }
    let runner = SystemCommandRunner;
    let environment_id = harnessport_environments::local::host_environment_id(host)?;
    let mut runtimes = harnessport_runtimes::RuntimeInventory::default();
    for kind in [RuntimeKind::Docker, RuntimeKind::Podman] {
        let provider = CliRuntimeProvider::new(runner, kind, environment_id.clone());
        if let Ok(inventory) = provider.discover().await {
            runtimes.runtimes.extend(inventory.runtimes);
            runtimes.containers.extend(inventory.containers);
        }
    }
    state.set_inventory(harnessport_core::api::InventorySnapshot {
        environments,
        runtimes,
    });
    Ok(())
}

/// Собирает read-only отчёт: среды, кандидаты движков, runtime.
pub async fn doctor_report(
    roots: Vec<PathBuf>,
    _json: bool,
) -> Result<serde_json::Value, PortError> {
    let host = harnessport_environments::current_host();
    let default_roots = match host {
        HostOs::Windows => harnessport_environments::windows::default_roots(),
        HostOs::MacOs => harnessport_environments::macos::default_roots(),
        HostOs::Linux => harnessport_environments::linux::default_roots(),
    };
    let permitted_roots = if roots.is_empty() {
        default_roots
    } else {
        roots
    };
    let scope = DiscoveryScope {
        permitted_hosts: vec![host],
        permitted_roots: permitted_roots.clone(),
        include_stopped: true,
    };
    let local = LocalProvider::new(FsProbe, host);
    use harnessport_environments::EnvironmentProvider;
    let environments = local.discover(&scope).await?;
    let candidates: Vec<EngineCandidate> = local.discover_candidates(&scope).await?;
    let runner = SystemCommandRunner;
    let mut runtimes = Vec::new();
    for kind in [RuntimeKind::Docker, RuntimeKind::Podman] {
        let provider = CliRuntimeProvider::new(
            runner,
            kind,
            harnessport_environments::local::host_environment_id(host)?,
        );
        match provider.discover().await {
            Ok(inventory) => runtimes.push(serde_json::json!({
                "kind": kind,
                "status": "available",
                "containers": inventory.containers,
            })),
            Err(error) => runtimes.push(serde_json::json!({
                "kind": kind,
                "status": if error.code == harnessport_protocol::errors::ErrorCode::NotInstalled {
                    "not_installed"
                } else {
                    "error"
                },
                "message": error.message,
            })),
        }
    }
    let mut wsl = serde_json::json!(null);
    if host == HostOs::Windows {
        let wsl_path = PathBuf::from("wsl.exe");
        let spawner = NoSpawner;
        let provider = WslProvider::new(SystemCommandRunner, spawner, wsl_path, host);
        match provider
            .discover(&DiscoveryScope {
                permitted_hosts: vec![HostOs::Linux],
                permitted_roots: permitted_roots.clone(),
                include_stopped: true,
            })
            .await
        {
            Ok(items) => wsl = serde_json::json!(items),
            Err(error) => wsl = serde_json::json!({"error": error.message}),
        }
    }
    Ok(serde_json::json!({
        "readOnly": true,
        "host": format!("{:?}", host),
        "environments": environments,
        "engineCandidates": candidates,
        "runtimes": runtimes,
        "wsl": wsl,
    }))
}

/// Production spawner: только собственный helper, argv без shell.
pub struct SystemConnectorSpawner;

#[async_trait::async_trait]
impl harnessport_environments::wsl::ConnectorSpawner for SystemConnectorSpawner {
    async fn spawn(
        &self,
        executable: &std::path::Path,
        argv: &[std::ffi::OsString],
        environment_id: harnessport_protocol::identity::EnvironmentId,
    ) -> Result<harnessport_environments::wsl::ConnectorSession, PortError> {
        let mut command = tokio::process::Command::new(executable);
        command
            .args(argv)
            .env_clear()
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        let child = command.spawn().map_err(|error| {
            PortError::new(
                harnessport_protocol::errors::ErrorCode::NotInstalled,
                format!("connector spawn: {error}"),
            )
        })?;
        Ok(harnessport_environments::wsl::ConnectorSession::new(
            child,
            environment_id,
        ))
    }
}

/// Единый scoped connect: проверяет актуальный Core inventory, затем spawn.
pub async fn connect_environment(
    state: &harnessport_core::api::CoreState,
    grant: &harnessport_environments::wsl::ConnectorGrant,
    helper: &std::path::Path,
) -> Result<serde_json::Value, PortError> {
    if !grant.allow_connect {
        return Err(PortError::new(
            harnessport_protocol::errors::ErrorCode::PermissionRequired,
            "connect запрещён grant",
        ));
    }
    let canonical = std::fs::canonicalize(helper).map_err(|error| {
        PortError::new(
            harnessport_protocol::errors::ErrorCode::PermissionRequired,
            format!("helper недоступен: {error}"),
        )
    })?;
    let trusted = grant.trusted_helper_roots.iter().any(|root| {
        std::fs::canonicalize(root)
            .map(|root| canonical.starts_with(root))
            .unwrap_or(false)
    });
    if !trusted {
        return Err(PortError::new(
            harnessport_protocol::errors::ErrorCode::PermissionRequired,
            "helper вне trusted_helper_roots (canonical)",
        ));
    }
    let snapshot = state.inventory_snapshot();
    let environment = snapshot
        .environments
        .iter()
        .find(|environment| environment.id == grant.environment_id)
        .ok_or_else(|| {
            PortError::new(
                harnessport_protocol::errors::ErrorCode::SessionNotFound,
                "среда отсутствует в актуальном inventory",
            )
        })?;
    if environment.state != harnessport_protocol::identity::EnvironmentState::Online
        && !grant.allow_boot
    {
        return Err(PortError::new(
            harnessport_protocol::errors::ErrorCode::PermissionRequired,
            "среда offline/unknown; нужен allow_boot",
        ));
    }
    let argv = vec!["--stdio".into()];
    use harnessport_environments::wsl::ConnectorSpawner as _;
    let mut session = SystemConnectorSpawner
        .spawn(&canonical, &argv, grant.environment_id.clone())
        .await?;
    let info = session.initialize().await?;
    session.disconnect().await?;
    Ok(info)
}

struct NoSpawner;

#[async_trait::async_trait]
impl harnessport_environments::wsl::ConnectorSpawner for NoSpawner {
    async fn spawn(
        &self,
        _executable: &std::path::Path,
        _argv: &[std::ffi::OsString],
        _environment_id: harnessport_protocol::identity::EnvironmentId,
    ) -> Result<harnessport_environments::wsl::ConnectorSession, PortError> {
        Err(PortError::new(
            harnessport_protocol::errors::ErrorCode::Unsupported,
            "doctor не запускает connector",
        ))
    }
}
