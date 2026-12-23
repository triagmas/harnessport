//! Headless Core daemon helpers: read-only doctor.

use harnessport_environments::DiscoveryScope;
use harnessport_environments::command::SystemCommandRunner;
use harnessport_environments::local::{EngineCandidate, FsProbe, LocalProvider};
use harnessport_environments::wsl::WslProvider;
use harnessport_protocol::errors::PortError;
use harnessport_protocol::identity::HostOs;
use harnessport_runtimes::{
    ApprovalGatedExecutor, CertifiedRuntimeExecutor, CliRuntimeProvider, RuntimeKind,
    RuntimeProvider,
};
use std::path::PathBuf;

/// Заполняет инвентарь Core при старте демона (read-only, без запуска движков).
pub async fn refresh_inventory(state: &harnessport_core::api::CoreState) -> Result<(), PortError> {
    refresh_inventory_with_runner(
        state,
        SystemCommandRunner,
        env_podman_socket(),
        env_docker_endpoint(),
    )
    .await
}

fn env_podman_socket() -> Option<PathBuf> {
    std::env::var_os("HARNESSPORT_PODMAN_SOCKET").map(PathBuf::from)
}

fn env_docker_endpoint() -> Option<String> {
    std::env::var("HARNESSPORT_DOCKER_SOCKET")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// То же с инжектируемым runner: тесты не вызывают реальные CLI.
pub async fn refresh_inventory_with_runner<R>(
    state: &harnessport_core::api::CoreState,
    runner: R,
    podman_socket: Option<PathBuf>,
    docker_endpoint: Option<String>,
) -> Result<(), PortError>
where
    R: harnessport_environments::command::CommandRunner + Clone,
{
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
            runner.clone(),
            SystemConnectorSpawner,
            PathBuf::from("wsl.exe"),
            host,
        );
        if let Ok(items) = provider.discover(&wsl_scope).await {
            environments.extend(items);
        }
    }
    let environment_id = harnessport_environments::local::host_environment_id(host)?;
    let mut runtimes = harnessport_runtimes::RuntimeInventory::default();
    for kind in [RuntimeKind::Docker, RuntimeKind::Podman] {
        let provider = CliRuntimeProvider::new(runner.clone(), kind, environment_id.clone())
            .with_podman_socket(podman_socket.clone())
            .with_docker_endpoint(docker_endpoint.clone());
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
    json: bool,
) -> Result<serde_json::Value, PortError> {
    doctor_report_with_runner(
        roots,
        json,
        SystemCommandRunner,
        env_podman_socket(),
        env_docker_endpoint(),
    )
    .await
}

/// Doctor с инжектируемым runner для герметичных тестов.
pub async fn doctor_report_with_runner<R>(
    roots: Vec<PathBuf>,
    _json: bool,
    runner: R,
    podman_socket: Option<PathBuf>,
    docker_endpoint: Option<String>,
) -> Result<serde_json::Value, PortError>
where
    R: harnessport_environments::command::CommandRunner + Clone,
{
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
    let mut runtimes = Vec::new();
    for kind in [RuntimeKind::Docker, RuntimeKind::Podman] {
        let provider = CliRuntimeProvider::new(
            runner.clone(),
            kind,
            harnessport_environments::local::host_environment_id(host)?,
        )
        .with_podman_socket(podman_socket.clone())
        .with_docker_endpoint(docker_endpoint.clone());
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
        let provider = WslProvider::new(runner.clone(), spawner, wsl_path, host);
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

/// Маршрут запуска определяется выбранной средой, а не только helper-путём.
pub fn connector_route(
    environment: &harnessport_protocol::identity::EnvironmentDescriptor,
    helper: &std::path::Path,
) -> (std::path::PathBuf, Vec<std::ffi::OsString>) {
    use harnessport_protocol::identity::EnvironmentKind;
    match environment.kind {
        EnvironmentKind::WslDistro => {
            let distro = environment
                .locator
                .strip_prefix("wsl://")
                .unwrap_or(&environment.locator)
                .to_string();
            let wsl = std::env::var_os("SystemRoot")
                .map(|root| {
                    std::path::PathBuf::from(root)
                        .join("System32")
                        .join("wsl.exe")
                })
                .filter(|path| path.exists())
                .unwrap_or_else(|| std::path::PathBuf::from("wsl.exe"));
            (
                wsl,
                vec![
                    "-d".into(),
                    distro.into(),
                    "--exec".into(),
                    helper.as_os_str().to_owned(),
                    "--stdio".into(),
                ],
            )
        }
        _ => (helper.to_path_buf(), vec!["--stdio".into()]),
    }
}

/// Единый scoped connect: проверяет актуальный Core inventory, затем spawn.
pub async fn connect_environment(
    state: &harnessport_core::api::CoreState,
    grant: &harnessport_environments::wsl::ConnectorGrant,
    helper: &std::path::Path,
) -> Result<serde_json::Value, PortError> {
    connect_with_spawner(state, grant, helper, &SystemConnectorSpawner).await
}

/// Lifecycle: connect занимает слот среды; повторный connect отклоняется.
pub async fn connect_with_spawner<S: harnessport_environments::wsl::ConnectorSpawner>(
    state: &harnessport_core::api::CoreState,
    grant: &harnessport_environments::wsl::ConnectorGrant,
    helper: &std::path::Path,
    spawner: &S,
) -> Result<serde_json::Value, PortError> {
    if !grant.allow_connect {
        return Err(PortError::new(
            harnessport_protocol::errors::ErrorCode::PermissionRequired,
            "connect запрещён grant",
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
    use harnessport_protocol::identity::EnvironmentKind;
    if environment.kind == EnvironmentKind::WslDistro && !grant.allow_boot {
        // wsl -d может загрузить дистрибутив: нужен явный consent на boot.
        return Err(PortError::new(
            harnessport_protocol::errors::ErrorCode::PermissionRequired,
            "WSL может загрузить дистрибутив: нужен allow_boot",
        ));
    }
    let (executable, argv) = match environment.kind {
        EnvironmentKind::WslDistro => {
            let text = helper.to_string_lossy();
            if !text.starts_with('/') || text.contains('\\') {
                return Err(PortError::new(
                    harnessport_protocol::errors::ErrorCode::EngineError,
                    "helper: нужен absolute Linux-путь (/...)",
                ));
            }
            // Для WSL запись grant — точный approved helper, не префикс.
            let approved = grant.trusted_helper_roots.iter().any(|root| helper == root);
            if !approved {
                return Err(PortError::new(
                    harnessport_protocol::errors::ErrorCode::PermissionRequired,
                    "helper не входит в approved список",
                ));
            }
            connector_route(environment, helper)
        }
        _ => {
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
            connector_route(environment, &canonical)
        }
    };
    // Слот резервируется ДО spawn и снимается при любой ошибке (RAII).
    state.connectors.reserve(&grant.environment_id)?;
    struct SlotGuard<'a> {
        state: &'a harnessport_core::api::CoreState,
        id: harnessport_protocol::identity::EnvironmentId,
        armed: bool,
    }
    impl Drop for SlotGuard<'_> {
        fn drop(&mut self) {
            if self.armed {
                self.state.connectors.release(&self.id);
            }
        }
    }
    let mut guard = SlotGuard {
        state,
        id: grant.environment_id.clone(),
        armed: true,
    };
    let mut session = spawner
        .spawn(&executable, &argv, grant.environment_id.clone())
        .await?;
    let info = match session.initialize().await {
        Ok(info) => info,
        Err(error) => {
            let _ = session.disconnect().await;
            return Err(error);
        }
    };
    state.connectors.activate(session)?;
    guard.armed = false;
    Ok(info)
}

/// Закрывает сессию среды; без активной сессии — SessionNotFound.
pub async fn disconnect_environment(
    state: &harnessport_core::api::CoreState,
    environment_id: &harnessport_protocol::identity::EnvironmentId,
) -> Result<(), PortError> {
    let session = state.connectors.take(environment_id).ok_or_else(|| {
        PortError::new(
            harnessport_protocol::errors::ErrorCode::SessionNotFound,
            "активной Connector-сессии нет",
        )
    })?;
    let mut guard = session.lock().await;
    guard.disconnect().await
}

pub mod http;

/// Единая сборка роутера daemon: Core API + Connector lifecycle.
pub fn daemon_router(
    core: harnessport_core::api::CoreState,
    trusted_roots: Vec<PathBuf>,
    allow_boot: bool,
) -> axum::Router {
    harnessport_core::api::build_router(core.clone()).merge(http::connector_router(
        core,
        trusted_roots,
        allow_boot,
    ))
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

// ---------------------------------------------------------------------------
// R8a operator configuration.
// ---------------------------------------------------------------------------

use harnessport_core::r8a::{
    ExecutionProfile, MountPolicy, R8aConfig, RuntimeCertification, RuntimeGrant,
};
use harnessport_protocol::errors::ErrorCode;
use serde::Deserialize;

/// Файл operator-конфигурации R8a (`--r8a-config`).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct R8aConfigFile {
    /// Корни, разрешённые для mounts.
    #[serde(default)]
    pub mount_roots: Vec<PathBuf>,
    /// Разрешённые ExecutionProfile.
    #[serde(default)]
    pub profiles: Vec<ExecutionProfile>,
    /// Явные grants.
    #[serde(default)]
    pub grants: Vec<R8aGrantFile>,
    /// Явный opt-in на реальное исполнение согласованных планов.
    #[serde(default)]
    pub allow_real_execution: bool,
    /// Сертификация реального исполнения (обязательна при allow_real_execution).
    #[serde(default)]
    pub runtime_certification: Option<RuntimeCertificationFile>,
}

/// Operator-сертификация одного runtime для disposable test environment.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeCertificationFile {
    /// `docker` | `podman`.
    pub runtime: String,
    /// Закреплённый локальный endpoint (совпадает с effective local endpoint).
    pub endpoint: String,
    /// Ожидаемый daemon id из `<runtime> info --format {{.ID}}`.
    pub daemon_id: String,
    /// Явное подтверждение одноразовой тестовой среды.
    pub acknowledge_disposable_environment: bool,
}

/// Grant в operator-конфигурации.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct R8aGrantFile {
    /// Одно из разрешённых действий R8a.
    pub permission: String,
    /// Среда.
    pub environment_id: String,
    /// Контейнер (external).
    #[serde(default)]
    pub container_id: Option<String>,
    /// Task-scope.
    #[serde(default)]
    pub task_id: Option<String>,
}

const R8A_PERMISSIONS: [&str; 7] = [
    "container.probe",
    "container.attach",
    "sandbox.create",
    "sandbox.approve",
    "sandbox.stop",
    "sandbox.remove",
    "sandbox.mount_write",
];

/// Загружает и валидирует operator-конфигурацию R8a. Fail-closed: любая ошибка
/// останавливает daemon. Возвращает `(config, real_execution_enabled)`.
pub fn load_r8a_config(path: &std::path::Path) -> Result<(R8aConfig, bool), PortError> {
    let bytes = std::fs::read(path).map_err(|error| {
        PortError::new(
            ErrorCode::EngineError,
            format!("r8a-config {}: {error}", path.display()),
        )
    })?;
    let file: R8aConfigFile = serde_json::from_slice(&bytes).map_err(|error| {
        PortError::new(
            ErrorCode::EngineError,
            format!("r8a-config {}: {error}", path.display()),
        )
    })?;
    let mount_policy = MountPolicy {
        allowed_roots: file.mount_roots.clone(),
    };
    for profile in &file.profiles {
        profile.validate(&mount_policy).map_err(|error| {
            PortError::new(
                error.code,
                format!("профиль {}: {}", profile.id, error.message),
            )
        })?;
    }
    let mut grants = Vec::with_capacity(file.grants.len());
    for grant in &file.grants {
        if !R8A_PERMISSIONS.contains(&grant.permission.as_str()) {
            return Err(PortError::new(
                ErrorCode::Unsupported,
                format!(
                    "разрешённые R8a permissions: {}",
                    R8A_PERMISSIONS.join(", ")
                ),
            ));
        }
        let environment = harnessport_protocol::identity::EnvironmentId::new(&grant.environment_id)
            .map_err(|error| {
                PortError::new(
                    ErrorCode::EngineError,
                    format!("grant environment_id: {error}"),
                )
            })?;
        grants.push(RuntimeGrant {
            permission: grant.permission.clone(),
            environment_id: environment,
            container_id: grant.container_id.clone(),
            task_id: grant.task_id.clone(),
        });
    }
    let mut certification = None;
    let executor: std::sync::Arc<dyn harnessport_runtimes::ContainerExecutor> = if file
        .allow_real_execution
    {
        // Реальное исполнение допускается только с явной операторской
        // сертификацией: один runtime, закреплённый local endpoint,
        // ожидаемый daemon id и подтверждение одноразовой среды.
        let Some(cert_file) = file.runtime_certification.as_ref() else {
            return Err(PortError::new(
                ErrorCode::NotVerified,
                "allow_real_execution=true требует runtime_certification runtime/endpoint/daemon_id",
            ));
        };
        if !cert_file.acknowledge_disposable_environment {
            return Err(PortError::new(
                ErrorCode::NotVerified,
                "runtime_certification требует acknowledge_disposable_environment=true",
            ));
        }
        let runtime = match cert_file.runtime.as_str() {
            "docker" => harnessport_runtimes::RuntimeKind::Docker,
            "podman" => harnessport_runtimes::RuntimeKind::Podman,
            _ => {
                return Err(PortError::invalid_input(
                    "runtime_certification.runtime должен быть docker|podman",
                ));
            }
        };
        let effective = harnessport_runtimes::local_endpoint(runtime)?;
        if effective != cert_file.endpoint {
            return Err(PortError::invalid_input(
                "runtime_certification.endpoint не совпадает с effective local endpoint",
            ));
        }
        let executor = CertifiedRuntimeExecutor::new(
            SystemCommandRunner,
            runtime,
            &effective,
            &cert_file.daemon_id,
        )?;
        certification = Some(RuntimeCertification {
            runtime,
            endpoint: effective,
            daemon_id: cert_file.daemon_id.trim().to_string(),
        });
        std::sync::Arc::new(executor)
    } else {
        if file.runtime_certification.is_some() {
            return Err(PortError::invalid_input(
                "runtime_certification допустима только при allow_real_execution=true",
            ));
        }
        std::sync::Arc::new(ApprovalGatedExecutor)
    };
    Ok((
        R8aConfig {
            executor,
            mount_policy,
            profiles: file.profiles,
            grants,
            certification,
        },
        file.allow_real_execution,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir() -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "harnessport-r8a-config-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|value| value.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&path).expect("dir");
        path
    }

    const IMAGE: &str = "ghcr.io/acme/sandbox@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    #[test]
    fn valid_config_loads_gated_by_default() {
        let dir = temp_dir();
        let path = dir.join("r8a.json");
        std::fs::write(
            &path,
            format!(
                r#"{{"mount_roots":["/mnt/f/_Project"],"profiles":[{{"id":"sandbox-basic","image":"{IMAGE}","network":"none","cpu_millis":500,"memory_mb":512,"pids":64,"user":"65532:65532","mounts":[],"writable_root":true}}],"grants":[{{"permission":"sandbox.create","environment_id":"env-host"}}]}}"#
            ),
        )
        .expect("write");
        let (config, real) = load_r8a_config(&path).expect("config");
        assert!(!real, "реальное исполнение заблокировано");
        assert_eq!(config.profiles.len(), 1);
        assert_eq!(config.grants.len(), 1);
    }

    #[test]
    fn real_execution_is_blocked_until_certified() {
        let dir = temp_dir();
        let path = dir.join("r8a.json");
        std::fs::write(&path, r#"{"allow_real_execution":true}"#).expect("write");
        let error = load_r8a_config(&path).expect_err("blocked");
        assert_eq!(error.code, ErrorCode::NotVerified);
    }

    #[test]
    fn root_profile_and_unknown_fields_fail_closed() {
        let dir = temp_dir();
        let path = dir.join("root.json");
        std::fs::write(
            &path,
            format!(
                r#"{{"profiles":[{{"id":"bad","image":"{IMAGE}","network":"none","cpu_millis":500,"memory_mb":512,"pids":64,"user":"0:0","mounts":[],"writable_root":true}}]}}"#
            ),
        )
        .expect("write");
        let error = load_r8a_config(&path).expect_err("root");
        assert_eq!(error.code, ErrorCode::PermissionRequired);

        let unknown = dir.join("unknown.json");
        std::fs::write(&unknown, r#"{"unknown":1}"#).expect("write");
        assert!(load_r8a_config(&unknown).is_err());

        let bad_permission = dir.join("perm.json");
        std::fs::write(
            &bad_permission,
            r#"{"grants":[{"permission":"container.destroy","environment_id":"env-host"}]}"#,
        )
        .expect("write");
        let error = load_r8a_config(&bad_permission).expect_err("permission");
        assert_eq!(error.code, ErrorCode::Unsupported);
    }
}

#[cfg(test)]
mod certification_tests {
    use super::*;

    const IMAGE: &str = "ghcr.io/acme/sandbox@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn endpoint() -> String {
        harnessport_runtimes::local_endpoint(RuntimeKind::Docker).expect("endpoint")
    }

    fn config_path(name: &str, config: &serde_json::Value) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "harnessport-r8a-cert-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|value| value.as_nanos())
                .unwrap_or(0),
            name
        ));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("r8a.json");
        std::fs::write(&path, config.to_string()).expect("write");
        path
    }

    fn profile_json() -> serde_json::Value {
        serde_json::json!([{
            "id": "sandbox-basic",
            "image": IMAGE,
            "network": "none",
            "cpu_millis": 500,
            "memory_mb": 512,
            "pids": 64,
            "user": "65532:65532",
            "mounts": [],
            "writable_root": true
        }])
    }

    fn cert_json() -> serde_json::Value {
        serde_json::json!({
            "runtime": "docker",
            "endpoint": endpoint(),
            "daemon_id": "daemon-abc",
            "acknowledge_disposable_environment": true
        })
    }

    #[test]
    fn valid_runtime_certification_enables_only_certified_executor() {
        let path = config_path(
            "valid",
            &serde_json::json!({
                "allow_real_execution": true,
                "runtime_certification": cert_json(),
                "profiles": profile_json(),
                "grants": [{"permission": "sandbox.create", "environment_id": "env-host"}]
            }),
        );
        let (config, real) = load_r8a_config(&path).expect("config");
        assert!(real);
        assert!(config.executor.requires_runtime());
        assert_eq!(
            config.certification,
            Some(RuntimeCertification {
                runtime: RuntimeKind::Docker,
                endpoint: endpoint(),
                daemon_id: "daemon-abc".to_string(),
            })
        );
    }

    #[test]
    fn runtime_certification_rejects_incomplete_or_mismatched_fields() {
        let base = serde_json::json!({
            "allow_real_execution": true,
            "runtime_certification": cert_json(),
            "profiles": profile_json()
        });

        let mut no_ack = base.clone();
        no_ack["runtime_certification"]["acknowledge_disposable_environment"] =
            serde_json::json!(false);
        assert_eq!(
            load_r8a_config(&config_path("no-ack", &no_ack))
                .expect_err("no ack")
                .code,
            ErrorCode::NotVerified
        );

        let mut wrong_endpoint = base.clone();
        wrong_endpoint["runtime_certification"]["endpoint"] =
            serde_json::json!("unix:///run/other.sock");
        assert_eq!(
            load_r8a_config(&config_path("endpoint", &wrong_endpoint))
                .expect_err("endpoint")
                .code,
            ErrorCode::InvalidInput
        );

        let mut bad_runtime = base.clone();
        bad_runtime["runtime_certification"]["runtime"] = serde_json::json!("lxc");
        assert_eq!(
            load_r8a_config(&config_path("runtime", &bad_runtime))
                .expect_err("runtime")
                .code,
            ErrorCode::InvalidInput
        );

        let mut bad_daemon = base.clone();
        bad_daemon["runtime_certification"]["daemon_id"] = serde_json::json!("bad id");
        assert_eq!(
            load_r8a_config(&config_path("daemon", &bad_daemon))
                .expect_err("daemon")
                .code,
            ErrorCode::InvalidInput
        );

        let mut without_allow = base.clone();
        without_allow["allow_real_execution"] = serde_json::json!(false);
        assert_eq!(
            load_r8a_config(&config_path("no-allow", &without_allow))
                .expect_err("cert without allow")
                .code,
            ErrorCode::InvalidInput
        );

        let mut unknown_field = base;
        unknown_field["runtime_certification"]["extra"] = serde_json::json!(true);
        assert!(load_r8a_config(&config_path("unknown", &unknown_field)).is_err());
    }
}
