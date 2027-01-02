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
pub mod r9_ui;

/// Единая сборка роутера daemon: Core API + Connector lifecycle.
///
/// Signature preserved for existing callers/tests; R9 UI stays off by default.
pub fn daemon_router(
    core: harnessport_core::api::CoreState,
    trusted_roots: Vec<PathBuf>,
    allow_boot: bool,
) -> axum::Router {
    daemon_router_with_ui(core, trusted_roots, allow_boot, false)
}

/// Same router with an explicit opt-in for the compiled-in static R9 shell.
/// It is merged into the existing loopback listener; no new bind, port, CORS or
/// API auth change is introduced.
pub fn daemon_router_with_ui(
    core: harnessport_core::api::CoreState,
    trusted_roots: Vec<PathBuf>,
    allow_boot: bool,
    r9_ui: bool,
) -> axum::Router {
    let router = harnessport_core::api::build_router(core.clone()).merge(http::connector_router(
        core,
        trusted_roots,
        allow_boot,
    ));
    if r9_ui {
        router.merge(r9_ui::router())
    } else {
        router
    }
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
    ExecutionProfile, MountPolicy, R8aConfig, RuntimeGrant, RuntimeTestMode,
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
    /// Production opt-in. До фактической сертификации `true` всегда
    /// отклоняется (`NOT_VERIFIED`); default-deny сохраняется.
    #[serde(default)]
    pub allow_real_execution: bool,
    /// Ограниченный operator test mode для будущих disposable runtime-тестов
    /// (НЕ production certification). Требует явных acknowledgements.
    #[serde(default)]
    pub runtime_test_mode: Option<RuntimeTestModeFile>,
}

/// Disposable test mode одного runtime: позволяет будущим тестам T3–T5
/// использовать shipped API в одноразовой среде, но не является сертификацией
/// production runtime.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeTestModeFile {
    /// Единственный environment, в котором разрешён test mode.
    pub environment_id: String,
    /// `docker` | `podman`.
    pub runtime: String,
    /// Закреплённый локальный endpoint (совпадает с effective local endpoint).
    pub endpoint: String,
    /// Ожидаемый daemon id из `<runtime> info --format {{.ID}}`.
    pub daemon_id: String,
    /// Явное подтверждение одноразовой тестовой среды.
    pub acknowledge_disposable_environment: bool,
    /// Явное подтверждение, что test mode — не production certification.
    pub acknowledge_not_certified: bool,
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

const R8A_PERMISSIONS: [&str; 9] = [
    "container.probe",
    "container.attach",
    "container.inspect",
    "sandbox.create",
    "sandbox.approve",
    "sandbox.stop",
    "sandbox.remove",
    "sandbox.mount_write",
    "sandbox.reconcile",
];

/// Фактический локальный environment runtime provider (host environment Core):
/// тот же идентификатор, который `refresh_inventory` передаёт в
/// `CliRuntimeProvider` для локальных Docker/Podman.
pub fn local_runtime_environment_id()
-> Result<harnessport_protocol::identity::EnvironmentId, PortError> {
    let host = harnessport_environments::current_host();
    harnessport_environments::local::host_environment_id(host)
}

/// Загружает operator-конфигурацию R8a на shipped daemon boundary: проверяет
/// `runtime_test_mode.environment_id` против фактического локального
/// environment runtime provider.
pub fn load_r8a_config(path: &std::path::Path) -> Result<R8aConfig, PortError> {
    let actual_environment = local_runtime_environment_id()?;
    load_r8a_config_for_environment(path, &actual_environment)
}

/// То же с инжектированной identity фактического локального environment
/// runtime provider (герметичные тесты без привязки к host OS).
pub fn load_r8a_config_for_environment(
    path: &std::path::Path,
    actual_environment: &harnessport_protocol::identity::EnvironmentId,
) -> Result<R8aConfig, PortError> {
    // Загружает и валидирует operator-конфигурацию R8a. Fail-closed: любая ошибка
    // останавливает daemon. Production default-deny сохраняется: `allow_real_execution=true`
    // всегда отклоняется до фактической сертификации; отдельный ограниченный
    // `runtime_test_mode` (disposable tests, НЕ certification) создаёт test executor.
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
    if file.allow_real_execution {
        return Err(PortError::new(
            ErrorCode::NotVerified,
            "production runtime certification не выполнена: allow_real_execution=true запрещено; \
             допустим только ограниченный runtime_test_mode для disposable-тестов (не certification)",
        ));
    }
    let mount_policy = MountPolicy {
        allowed_roots: file.mount_roots.clone(),
    };
    // Effective local endpoints задают host sockets, недоступные для bind
    // mount в sandbox (включая env-overridden пути).
    let docker_endpoint = harnessport_runtimes::local_endpoint(RuntimeKind::Docker)?;
    let mut effective_endpoints = vec![docker_endpoint];
    match harnessport_runtimes::local_endpoint(RuntimeKind::Podman) {
        Ok(endpoint) => effective_endpoints.push(endpoint),
        Err(error) => {
            if std::env::var_os("HARNESSPORT_PODMAN_SOCKET").is_some() {
                return Err(error);
            }
        }
    }
    let runtime_sockets =
        harnessport_runtimes::runtime_socket_paths_for_endpoints(&effective_endpoints);
    for profile in &file.profiles {
        profile
            .validate_with_runtime_sockets(&mount_policy, &runtime_sockets)
            .map_err(|error| {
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
    let (executor, runtime_test_mode): (
        std::sync::Arc<dyn harnessport_runtimes::ContainerExecutor>,
        Option<RuntimeTestMode>,
    ) = match file.runtime_test_mode.as_ref() {
        Some(test_file) => {
            if !test_file.acknowledge_disposable_environment {
                return Err(PortError::new(
                    ErrorCode::NotVerified,
                    "runtime_test_mode требует acknowledge_disposable_environment=true",
                ));
            }
            if !test_file.acknowledge_not_certified {
                return Err(PortError::new(
                    ErrorCode::NotVerified,
                    "runtime_test_mode требует acknowledge_not_certified=true (это не production certification)",
                ));
            }
            let runtime = match test_file.runtime.as_str() {
                "docker" => harnessport_runtimes::RuntimeKind::Docker,
                "podman" => harnessport_runtimes::RuntimeKind::Podman,
                _ => {
                    return Err(PortError::invalid_input(
                        "runtime_test_mode.runtime должен быть docker|podman",
                    ));
                }
            };
            let environment_id =
                harnessport_protocol::identity::EnvironmentId::new(&test_file.environment_id)
                    .map_err(|error| {
                        PortError::invalid_input(format!(
                            "runtime_test_mode.environment_id невалиден: {error}"
                        ))
                    })?;
            if &environment_id != actual_environment {
                return Err(PortError::invalid_input(format!(
                    "runtime_test_mode.environment_id '{}' не совпадает с фактическим локальным environment runtime provider '{}'",
                    environment_id.as_str(),
                    actual_environment.as_str()
                )));
            }
            let effective = harnessport_runtimes::local_endpoint(runtime)?;
            if effective != test_file.endpoint {
                return Err(PortError::invalid_input(
                    "runtime_test_mode.endpoint не совпадает с effective local endpoint",
                ));
            }
            let certified = CertifiedRuntimeExecutor::new(
                SystemCommandRunner,
                runtime,
                &effective,
                &test_file.daemon_id,
            )?;
            let mode = RuntimeTestMode {
                environment_id,
                runtime,
                endpoint: effective,
                daemon_id: test_file.daemon_id.trim().to_string(),
            };
            (std::sync::Arc::new(certified), Some(mode))
        }
        None => (std::sync::Arc::new(ApprovalGatedExecutor), None),
    };
    Ok(R8aConfig {
        executor,
        mount_policy,
        profiles: file.profiles,
        grants,
        runtime_test_mode,
        runtime_sockets,
        execution_timeout: std::time::Duration::from_secs(120),
        inspect_timeout: std::time::Duration::from_secs(15),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const IMAGE: &str = "ghcr.io/acme/sandbox@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn temp_dir() -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "harnessport-r8a-config-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|value| value.as_nanos())
                .unwrap_or(0),
            IMAGE.len()
        ));
        std::fs::create_dir_all(&path).expect("dir");
        path
    }

    fn write_json(name: &str, value: &serde_json::Value) -> PathBuf {
        let dir = temp_dir();
        let path = dir.join(name);
        std::fs::write(&path, value.to_string()).expect("write");
        path
    }

    fn endpoint() -> String {
        harnessport_runtimes::local_endpoint(RuntimeKind::Docker).expect("endpoint")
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

    fn injected_environment_id() -> harnessport_protocol::identity::EnvironmentId {
        harnessport_protocol::identity::EnvironmentId::new("provider-actual-env")
            .expect("injected environment")
    }

    fn load_with_injected_environment(path: &std::path::Path) -> Result<R8aConfig, PortError> {
        load_r8a_config_for_environment(path, &injected_environment_id())
    }

    fn test_mode_json() -> serde_json::Value {
        serde_json::json!({
            "environment_id": "provider-actual-env",
            "runtime": "docker",
            "endpoint": endpoint(),
            "daemon_id": "daemon-abc",
            "acknowledge_disposable_environment": true,
            "acknowledge_not_certified": true
        })
    }

    #[test]
    fn valid_config_loads_gated_by_default() {
        // Собственный временный root вместо машинно-зависимого пути
        // разработчика: тест обязан работать на Windows/macOS/Linux.
        let root = temp_dir();
        let path = write_json(
            "r8a.json",
            &serde_json::json!({
                "mount_roots": [root.to_string_lossy().to_string()],
                "profiles": profile_json(),
                "grants": [{"permission": "sandbox.create", "environment_id": "env-host"}]
            }),
        );
        let config = load_r8a_config(&path).expect("config");
        assert!(!config.executor.requires_runtime(), "default ApprovalGated");
        assert_eq!(config.runtime_test_mode, None);
        assert_eq!(config.profiles.len(), 1);
        assert_eq!(config.grants.len(), 1);
        assert!(
            config
                .runtime_sockets
                .contains(&PathBuf::from("/var/run/docker.sock"))
        );
    }

    #[test]
    fn broad_mount_root_is_rejected_at_config_load() {
        for root in ["/", "/home", "/root", "/var", "/run"] {
            let path = write_json(
                "broad-root.json",
                &serde_json::json!({
                    "mount_roots": [root],
                    "profiles": profile_json(),
                    "grants": [{"permission": "sandbox.create", "environment_id": "env-host"}]
                }),
            );
            let error = load_r8a_config(&path).expect_err("broad mount root");
            assert_eq!(
                error.code,
                ErrorCode::PermissionRequired,
                "{root}: {error:?}"
            );
        }
    }

    #[test]
    fn production_real_execution_is_always_rejected_even_with_test_fields() {
        let alone = write_json(
            "alone.json",
            &serde_json::json!({"allow_real_execution": true}),
        );
        assert_eq!(
            load_r8a_config(&alone).expect_err("blocked").code,
            ErrorCode::NotVerified
        );
        let with_test_mode = write_json(
            "with-test.json",
            &serde_json::json!({
                "allow_real_execution": true,
                "runtime_test_mode": test_mode_json(),
                "profiles": profile_json()
            }),
        );
        let error = load_r8a_config(&with_test_mode).expect_err("blocked");
        assert_eq!(error.code, ErrorCode::NotVerified);
        assert!(error.message.contains("certification"), "{error:?}");
    }

    #[test]
    fn valid_runtime_test_mode_enables_only_test_executor_and_marks_not_certified() {
        let path = write_json(
            "test-mode.json",
            &serde_json::json!({
                "runtime_test_mode": test_mode_json(),
                "profiles": profile_json(),
                "grants": [{"permission": "sandbox.create", "environment_id": "env-host"}]
            }),
        );
        let config = load_with_injected_environment(&path).expect("test mode config");
        assert!(config.executor.requires_runtime());
        assert_eq!(
            config.runtime_test_mode,
            Some(RuntimeTestMode {
                environment_id: injected_environment_id(),
                runtime: RuntimeKind::Docker,
                endpoint: endpoint(),
                daemon_id: "daemon-abc".to_string(),
            })
        );
        let socket = harnessport_runtimes::endpoint_socket_path(&endpoint());
        if let Some(socket) = socket {
            assert!(
                config.runtime_sockets.contains(&socket),
                "effective endpoint socket включён в запретные mount-пути"
            );
        }
    }

    #[test]
    fn runtime_test_mode_rejects_missing_ack_bad_endpoint_and_legacy_cert_field() {
        let base = serde_json::json!({
            "runtime_test_mode": test_mode_json(),
            "profiles": profile_json()
        });

        for (name, mutate) in [
            ("no-ack-disposable", "acknowledge_disposable_environment"),
            ("no-ack-not-certified", "acknowledge_not_certified"),
        ] {
            let mut value = base.clone();
            value["runtime_test_mode"][mutate] = serde_json::json!(false);
            assert_eq!(
                load_with_injected_environment(&write_json(name, &value))
                    .expect_err(name)
                    .code,
                ErrorCode::NotVerified,
                "{name}"
            );
        }

        let mut wrong_endpoint = base.clone();
        wrong_endpoint["runtime_test_mode"]["endpoint"] =
            serde_json::json!("unix:///run/other.sock");
        assert_eq!(
            load_with_injected_environment(&write_json("endpoint", &wrong_endpoint))
                .expect_err("endpoint")
                .code,
            ErrorCode::InvalidInput
        );

        let mut bad_runtime = base.clone();
        bad_runtime["runtime_test_mode"]["runtime"] = serde_json::json!("lxc");
        assert_eq!(
            load_with_injected_environment(&write_json("runtime", &bad_runtime))
                .expect_err("runtime")
                .code,
            ErrorCode::InvalidInput
        );

        let mut bad_daemon = base.clone();
        bad_daemon["runtime_test_mode"]["daemon_id"] = serde_json::json!("bad id");
        assert_eq!(
            load_with_injected_environment(&write_json("daemon", &bad_daemon))
                .expect_err("daemon")
                .code,
            ErrorCode::InvalidInput
        );

        let mut bad_environment = base.clone();
        bad_environment["runtime_test_mode"]["environment_id"] = serde_json::json!("");
        assert_eq!(
            load_with_injected_environment(&write_json("environment", &bad_environment))
                .expect_err("environment")
                .code,
            ErrorCode::InvalidInput
        );

        let mut unknown_field = base;
        unknown_field["runtime_test_mode"]["extra"] = serde_json::json!(true);
        assert!(load_with_injected_environment(&write_json("unknown", &unknown_field)).is_err());

        let legacy = write_json(
            "legacy-cert.json",
            &serde_json::json!({
                "allow_real_execution": true,
                "runtime_certification": {
                    "runtime": "docker",
                    "endpoint": endpoint(),
                    "daemon_id": "daemon-abc",
                    "acknowledge_disposable_environment": true
                }
            }),
        );
        assert!(
            load_with_injected_environment(&legacy).is_err(),
            "старое поле отклонено"
        );
    }

    #[test]
    fn runtime_test_mode_environment_must_match_actual_local_provider() {
        let base = serde_json::json!({
            "runtime_test_mode": test_mode_json(),
            "profiles": profile_json()
        });

        // Инжектированная фактическая identity provider: совпадение проходит.
        let matching = load_with_injected_environment(&write_json("provider-match", &base))
            .expect("matching injected provider environment");
        assert_eq!(
            matching
                .runtime_test_mode
                .as_ref()
                .map(|mode| mode.environment_id.as_str()),
            Some(injected_environment_id().as_str())
        );

        // Синтаксически валидный, но чужой environment_id отклоняется.
        let mut foreign = base.clone();
        foreign["runtime_test_mode"]["environment_id"] = serde_json::json!("env-foreign-valid");
        let injected_error =
            load_with_injected_environment(&write_json("foreign-injected", &foreign))
                .expect_err("valid but foreign environment");
        assert_eq!(injected_error.code, ErrorCode::InvalidInput);
        assert!(
            injected_error
                .message
                .contains("фактическим локальным environment runtime provider"),
            "{injected_error:?}"
        );

        // Shipped boundary: фактический host environment принимается, чужой —
        // отклоняется (без вызова Docker/Podman CLI).
        let actual = local_runtime_environment_id().expect("actual local provider environment");
        assert_ne!(actual.as_str(), "env-foreign-valid");
        let mut matching_host = base;
        matching_host["runtime_test_mode"]["environment_id"] = serde_json::json!(actual.as_str());
        let loaded = load_r8a_config(&write_json("host-env-match", &matching_host))
            .expect("matching actual local environment");
        assert_eq!(
            loaded
                .runtime_test_mode
                .as_ref()
                .map(|mode| mode.environment_id.as_str()),
            Some(actual.as_str())
        );
        assert_eq!(
            load_r8a_config(&write_json("host-env-foreign", &foreign))
                .expect_err("foreign via shipped boundary")
                .code,
            ErrorCode::InvalidInput
        );
    }

    #[test]
    fn root_profile_and_unknown_fields_fail_closed() {
        let path = write_json(
            "root.json",
            &serde_json::json!({
                "profiles": [{
                    "id": "bad", "image": IMAGE, "network": "none", "cpu_millis": 500,
                    "memory_mb": 512, "pids": 64, "user": "0:0", "mounts": [], "writable_root": true
                }]
            }),
        );
        assert_eq!(
            load_r8a_config(&path).expect_err("root").code,
            ErrorCode::PermissionRequired
        );

        let unknown = write_json("unknown.json", &serde_json::json!({"unknown": 1}));
        assert!(load_r8a_config(&unknown).is_err());

        let bad_permission = write_json(
            "perm.json",
            &serde_json::json!({"grants":[{"permission":"container.destroy","environment_id":"env-host"}]}),
        );
        assert_eq!(
            load_r8a_config(&bad_permission)
                .expect_err("permission")
                .code,
            ErrorCode::Unsupported
        );
    }
}
