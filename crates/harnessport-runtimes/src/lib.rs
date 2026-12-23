//! R2c: локальный read-only inventory Docker/Podman.
//!
//! Провайдер выполняет только `ps`/`info` через argv. Env, mounts и прочие
//! сырые поля не покидают крейт: наружу идут allowlisted-метаданные.

use async_trait::async_trait;
use harnessport_environments::command::{CommandOutput, CommandRunner};
use harnessport_protocol::errors::{ErrorCode, PortError};
use harnessport_protocol::identity::EnvironmentId;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

const CALL_TIMEOUT: Duration = Duration::from_secs(15);
const CALL_LIMIT: usize = 4 * 1024 * 1024;
const ALLOWED_LABELS: [&str; 4] = [
    "com.docker.compose.project",
    "com.docker.compose.service",
    "harnessport.engine",
    "io.podman.compose.project",
];
const ENGINE_HINTS: [&str; 4] = ["dsh", "pi", "opencode", "codex"];

/// Тип локального runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeKind {
    /// Docker.
    Docker,
    /// Podman.
    Podman,
}

impl RuntimeKind {
    fn executable(self) -> &'static str {
        match self {
            Self::Docker => "docker",
            Self::Podman => "podman",
        }
    }
}

/// Состояние контейнера.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContainerState {
    /// Работает.
    Running,
    /// Остановлен.
    Stopped,
    /// Неизвестно.
    Unknown,
}

/// Происхождение контейнера: всегда external в R2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// Внешний контейнер.
    External,
}

/// Управление: только наблюдение.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Control {
    /// Наблюдение без stop/remove.
    Observe,
}

/// Локальный runtime endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeRef {
    /// Среда, в которой найден runtime.
    pub environment_id: EnvironmentId,
    /// Тип runtime.
    pub kind: RuntimeKind,
    /// Идентичность endpoint (не путь произвольного context).
    pub endpoint: String,
}

/// Кандидат-контейнер. Не HarnessPort-owned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerCandidate {
    /// Короткий id.
    pub id: String,
    /// Имя.
    pub name: String,
    /// Образ.
    pub image: String,
    /// Состояние.
    pub state: ContainerState,
    /// Runtime endpoint.
    pub runtime_kind: RuntimeKind,
    /// Endpoint.
    pub endpoint: String,
    /// Всегда external.
    pub origin: Origin,
    /// Всегда observe.
    pub control: Control,
    /// Движки, угаданные по allowlisted-метаданным.
    pub engine_candidates: Vec<String>,
    /// Sanitized labels.
    pub labels: BTreeMap<String, String>,
}

/// Инвентарь локальных runtime.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeInventory {
    /// Runtime endpoints.
    pub runtimes: Vec<RuntimeRef>,
    /// Контейнеры.
    pub containers: Vec<ContainerCandidate>,
}

/// Провайдер runtime.
#[async_trait]
pub trait RuntimeProvider: Send + Sync {
    /// Read-only inventory.
    async fn discover(&self) -> Result<RuntimeInventory, PortError>;
}

/// CLI-провайдер конкретного runtime.
pub struct CliRuntimeProvider<R: CommandRunner> {
    runner: R,
    executable: PathBuf,
    kind: RuntimeKind,
    environment_id: EnvironmentId,
    /// Локальный socket задаётся оператором; тесты инжектируют его напрямую.
    podman_socket: Option<PathBuf>,
    /// Явный локальный Docker endpoint (например из HARNESSPORT_DOCKER_SOCKET).
    docker_endpoint: Option<String>,
}

impl<R: CommandRunner> CliRuntimeProvider<R> {
    /// Явный локальный Podman socket (без чтения process env).
    pub fn with_podman_socket(mut self, socket: Option<PathBuf>) -> Self {
        self.podman_socket = socket;
        self
    }

    /// Явный локальный Docker endpoint (без чтения process env).
    pub fn with_docker_endpoint(mut self, endpoint: Option<String>) -> Self {
        self.docker_endpoint = endpoint;
        self
    }

    /// Создаёт провайдер.
    pub fn new(runner: R, kind: RuntimeKind, environment_id: EnvironmentId) -> Self {
        Self {
            runner,
            executable: PathBuf::from(kind.executable()),
            podman_socket: None,
            docker_endpoint: None,
            kind,
            environment_id,
        }
    }

    async fn call(&self, argv: &[&str]) -> Result<CommandOutput, PortError> {
        let argv: Vec<OsString> = argv.iter().map(OsString::from).collect();
        self.runner
            .run(&self.executable, &argv, CALL_TIMEOUT, CALL_LIMIT)
            .await
    }

    async fn endpoint(&self) -> Result<(String, String), PortError> {
        // Docker: только default context и unix/npipe. Podman: свой local-only путь.
        let transport = match self.kind {
            RuntimeKind::Docker => {
                if let Some(endpoint) = &self.docker_endpoint {
                    validate_docker_endpoint(endpoint)?
                } else {
                    let context = self.call(&["context", "show"]).await?;
                    if context.status != 0 {
                        return Err(PortError::new(
                            ErrorCode::NotInstalled,
                            "context show недоступен",
                        ));
                    }
                    let selected = String::from_utf8_lossy(&context.stdout).trim().to_string();
                    if selected != "default" {
                        return Err(PortError::new(
                            ErrorCode::Unsupported,
                            format!("remote/неизвестный context отклонён: {selected}"),
                        ));
                    }
                    let host = self
                        .call(&[
                            "context",
                            "inspect",
                            "default",
                            "--format",
                            "{{.Endpoints.docker.Host}}",
                        ])
                        .await?;
                    let endpoint = String::from_utf8_lossy(&host.stdout).trim().to_string();
                    if host.status != 0 {
                        return Err(PortError::new(
                            ErrorCode::Unsupported,
                            "context inspect недоступен".to_string(),
                        ));
                    }
                    validate_docker_endpoint(&endpoint)?
                }
            }
            RuntimeKind::Podman => {
                // Local-only: explicit setting или локальный socket из FS.
                // Remote/daemonless без socket не поддерживаются.
                let explicit = self
                    .podman_socket
                    .as_ref()
                    .map(|path| path.to_string_lossy().into_owned());
                #[cfg(unix)]
                let rootless = std::fs::metadata("/proc/self")
                    .ok()
                    .map(|metadata| {
                        use std::os::unix::fs::MetadataExt;
                        metadata.uid()
                    })
                    .map(|uid| format!("/run/user/{uid}/podman/podman.sock"));
                #[cfg(not(unix))]
                let rootless: Option<String> = None;
                let candidate = explicit
                    .or_else(|| rootless.filter(|path| std::path::Path::new(path).exists()))
                    .or_else(|| {
                        let path = "/run/podman/podman.sock".to_string();
                        std::path::Path::new(&path).exists().then_some(path)
                    })
                    .ok_or_else(|| {
                        PortError::new(
                            ErrorCode::Unsupported,
                            "Podman local socket не найден: daemonless/remote unsupported",
                        )
                    })?;
                validate_podman_socket(&candidate)?
            }
        };
        let output = match self.kind {
            RuntimeKind::Docker => {
                self.call(&["-H", &transport, "info", "--format", "{{.ID}}"])
                    .await?
            }
            // Podman: pinned local socket для каждого вызова.
            RuntimeKind::Podman => {
                self.call(&["--url", &transport, "info", "--format", "{{.ID}}"])
                    .await?
            }
        };
        if output.status != 0 {
            return Err(PortError::new(
                ErrorCode::NotInstalled,
                format!("{}: info недоступен", self.kind.executable()),
            ));
        }
        let id = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if id.is_empty() {
            return Err(PortError::new(
                ErrorCode::EngineError,
                "runtime вернул пустой endpoint id",
            ));
        }
        Ok((transport, format!("local:{}:{id}", self.kind.executable())))
    }
}

/// Docker endpoint: абсолютный unix socket или канонический локальный pipe.
fn validate_docker_endpoint(raw: &str) -> Result<String, PortError> {
    let text = raw.trim();
    if let Some(path) = text.strip_prefix("unix://") {
        if path.is_empty()
            || !path.starts_with('/')
            || path.contains('\\')
            || path.split('/').any(|component| component == "..")
        {
            return Err(PortError::new(
                ErrorCode::Unsupported,
                format!("Docker unix socket небезопасен: {text}"),
            ));
        }
        return Ok(format!("unix://{path}"));
    }
    if let Some(rest) = text.strip_prefix("npipe://") {
        // Локальный Docker Engine pipe: npipe:////./pipe/<name>.
        if let Some(name) = rest.strip_prefix("//./pipe/")
            && !name.is_empty()
            && name
                .chars()
                .all(|symbol| symbol.is_ascii_alphanumeric() || "-_.".contains(symbol))
        {
            return Ok(format!("npipe:////./pipe/{name}"));
        }
        return Err(PortError::new(
            ErrorCode::Unsupported,
            format!("Docker npipe не локальный: {text}"),
        ));
    }
    Err(PortError::new(
        ErrorCode::Unsupported,
        format!("Docker endpoint не локальный: {text}"),
    ))
}

/// Принимает только локальный unix/npipe путь; remote transport — Unsupported.
fn validate_podman_socket(raw: &str) -> Result<String, PortError> {
    let text = raw.trim();
    let path = if let Some(rest) = text.strip_prefix("unix://") {
        rest
    } else if text.starts_with('/') {
        text
    } else {
        return Err(PortError::new(
            ErrorCode::Unsupported,
            format!("Podman transport не локальный unix: {text}"),
        ));
    };
    if path.is_empty()
        || !path.starts_with('/')
        || path.contains('\\')
        || path.split('/').any(|component| component == "..")
    {
        return Err(PortError::new(
            ErrorCode::Unsupported,
            format!("Podman unix socket небезопасен: {text}"),
        ));
    }
    Ok(format!("unix://{path}"))
}

fn parse_state(raw: &str) -> ContainerState {
    match raw.trim().to_ascii_lowercase().as_str() {
        "running" | "up" => ContainerState::Running,
        "exited" | "stopped" | "created" | "paused" => ContainerState::Stopped,
        _ => ContainerState::Unknown,
    }
}

fn valid_label_value(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .chars()
            .all(|symbol| symbol.is_ascii_alphanumeric() || "-_.:/@ ".contains(symbol))
}

fn sanitized_labels(raw: &str) -> BTreeMap<String, String> {
    let mut labels = BTreeMap::new();
    for pair in raw.split(',') {
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        if ALLOWED_LABELS.contains(&key) && valid_label_value(value) {
            if key == "harnessport.engine" && !ENGINE_HINTS.contains(&value) {
                continue;
            }
            labels.insert(key.to_string(), value.to_string());
        }
    }
    labels
}

fn engine_candidates(labels: &BTreeMap<String, String>, image: &str) -> Vec<String> {
    let mut engines: BTreeSet<String> = BTreeSet::new();
    if let Some(engine) = labels.get("harnessport.engine") {
        engines.insert(engine.trim().to_ascii_lowercase());
    }
    let image_lower = image.to_ascii_lowercase();
    for engine in ENGINE_HINTS {
        if image_lower.contains(engine) {
            engines.insert(engine.to_string());
        }
    }
    engines.into_iter().collect()
}

impl<R: CommandRunner> CliRuntimeProvider<R> {
    fn candidate(
        &self,
        endpoint: &str,
        id: &str,
        name: &str,
        image: &str,
        state: &str,
        labels: BTreeMap<String, String>,
    ) -> ContainerCandidate {
        ContainerCandidate {
            id: id.to_string(),
            name: name.to_string(),
            image: image.to_string(),
            state: parse_state(state),
            runtime_kind: self.kind,
            endpoint: endpoint.to_string(),
            origin: Origin::External,
            control: Control::Observe,
            engine_candidates: engine_candidates(&labels, image),
            labels,
        }
    }
}

#[async_trait]
impl<R: CommandRunner> RuntimeProvider for CliRuntimeProvider<R> {
    async fn discover(&self) -> Result<RuntimeInventory, PortError> {
        let (transport, endpoint) = self.endpoint().await?;
        let output = match self.kind {
            RuntimeKind::Docker => {
                self.call(&[
                    "-H",
                    &transport,
                    "ps",
                    "-a",
                    "--no-trunc",
                    "--format",
                    "{{json .}}",
                ])
                .await?
            }
            // Podman: pinned local socket для каждого вызова.
            RuntimeKind::Podman => {
                self.call(&["--url", &transport, "ps", "-a", "--format", "json"])
                    .await?
            }
        };
        if output.status != 0 {
            return Err(PortError::new(
                ErrorCode::NotInstalled,
                format!("{}: ps недоступен", self.kind.executable()),
            ));
        }
        let candidates = match self.kind {
            RuntimeKind::Docker => parse_docker_ps(&String::from_utf8_lossy(&output.stdout))?,
            RuntimeKind::Podman => parse_podman_ps(&String::from_utf8_lossy(&output.stdout))?,
        };
        let containers = candidates
            .into_iter()
            .map(|row| {
                self.candidate(
                    &endpoint, &row.id, &row.name, &row.image, &row.state, row.labels,
                )
            })
            .collect();
        Ok(RuntimeInventory {
            runtimes: vec![RuntimeRef {
                environment_id: self.environment_id.clone(),
                kind: self.kind,
                endpoint,
            }],
            containers,
        })
    }
}

#[derive(Debug)]
struct RawRow {
    id: String,
    name: String,
    image: String,
    state: String,
    labels: BTreeMap<String, String>,
}

/// Names может быть строкой или массивом (Podman JSON).
fn names_value(value: &serde_json::Value) -> String {
    match value.get("Names").or_else(|| value.get("Name")) {
        Some(serde_json::Value::String(text)) => text.clone(),
        Some(serde_json::Value::Array(items)) => items
            .first()
            .and_then(|item| item.as_str())
            .unwrap_or_default()
            .to_string(),
        _ => String::new(),
    }
}

fn valid_container_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|symbol| symbol.is_ascii_alphanumeric() || symbol == '-' || symbol == '_')
}

fn parse_docker_ps(text: &str) -> Result<Vec<RawRow>, PortError> {
    let mut rows = Vec::new();
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let value: serde_json::Value = serde_json::from_str(line).map_err(|error| {
            PortError::new(ErrorCode::EngineError, format!("docker ps JSON: {error}"))
        })?;
        let field = |name: &str| {
            value
                .get(name)
                .and_then(|item| item.as_str())
                .unwrap_or_default()
                .to_string()
        };
        let id = field("ID");
        if !valid_container_id(&id) {
            continue;
        }
        let labels_raw = field("Labels");
        rows.push(RawRow {
            id,
            name: names_value(&value),
            image: field("Image"),
            state: field("State"),
            labels: sanitized_labels(&labels_raw),
        });
    }
    Ok(rows)
}

fn parse_podman_ps(text: &str) -> Result<Vec<RawRow>, PortError> {
    let values: Vec<serde_json::Value> = serde_json::from_str(text).map_err(|error| {
        PortError::new(ErrorCode::EngineError, format!("podman ps JSON: {error}"))
    })?;
    let mut rows = Vec::new();
    for value in values {
        let field = |name: &str| {
            value
                .get(name)
                .and_then(|item| item.as_str())
                .unwrap_or_default()
                .to_string()
        };
        let labels_value = value.get("Labels");
        let labels_raw = match labels_value {
            Some(serde_json::Value::Object(map)) => map
                .iter()
                .filter(|(key, _)| ALLOWED_LABELS.contains(&key.as_str()))
                .filter_map(|(key, value)| value.as_str().map(|text| format!("{key}={text}")))
                .collect::<Vec<_>>()
                .join(","),
            Some(serde_json::Value::String(text)) => text.clone(),
            _ => String::new(),
        };
        let pick = |first: &str, second: &str| {
            let value = field(first);
            if value.is_empty() {
                field(second)
            } else {
                value
            }
        };
        let id = pick("Id", "ID");
        if !valid_container_id(&id) {
            continue;
        }
        rows.push(RawRow {
            id,
            name: names_value(&value),
            image: field("Image"),
            state: pick("State", "Status"),
            labels: sanitized_labels(&labels_raw),
        });
    }
    Ok(rows)
}

/// Удаляет дубликаты runtime по (kind, endpoint). Win/WSL с одним daemon
/// остаются одним endpoint только при совпадении доказанной идентичности.
pub fn dedup_inventory(inventories: Vec<RuntimeInventory>) -> RuntimeInventory {
    let mut seen: BTreeSet<(RuntimeKind, String)> = BTreeSet::new();
    let mut result = RuntimeInventory::default();
    for inventory in inventories {
        for runtime in inventory.runtimes {
            if seen.insert((runtime.kind, runtime.endpoint.clone())) {
                result.runtimes.push(runtime);
            }
        }
        for container in inventory.containers {
            if !seen.contains(&(container.runtime_kind, container.endpoint.clone())) {
                continue;
            }
            if !result.containers.iter().any(|item| {
                item.id == container.id
                    && item.runtime_kind == container.runtime_kind
                    && item.endpoint == container.endpoint
            }) {
                result.containers.push(container);
            }
        }
    }
    result
}

#[cfg(test)]
mod podman_transport_tests {
    use super::validate_podman_socket;

    #[test]
    fn docker_local_endpoints_are_accepted_and_remote_rejected() {
        use super::validate_docker_endpoint;
        assert_eq!(
            validate_docker_endpoint("unix:///var/run/docker.sock").expect("unix"),
            "unix:///var/run/docker.sock"
        );
        assert_eq!(
            validate_docker_endpoint("npipe:////./pipe/docker_engine").expect("npipe"),
            "npipe:////./pipe/docker_engine"
        );
        for remote in [
            "npipe://server/pipe/docker_engine",
            "npipe:////./pipe/",
            "npipe:////./pipe/bad name",
            "unix://relative.sock",
            "unix://",
            "unix:///run/../x.sock",
            "tcp://host:2375",
            "",
        ] {
            let error = validate_docker_endpoint(remote).expect_err(remote);
            assert_eq!(
                error.code,
                harnessport_protocol::errors::ErrorCode::Unsupported,
                "{remote}"
            );
        }
    }

    #[test]
    fn local_paths_are_accepted_and_remote_rejected() {
        assert_eq!(
            validate_podman_socket("/run/podman/podman.sock").expect("local"),
            "unix:///run/podman/podman.sock"
        );
        for remote in [
            "tcp://host:2376",
            "ssh://host/socket",
            "",
            "relative.sock",
            "npipe:////./pipe/podman",
            "unix://",
            "unix:///run/../x.sock",
        ] {
            let error = validate_podman_socket(remote).expect_err(remote);
            assert_eq!(
                error.code,
                harnessport_protocol::errors::ErrorCode::Unsupported,
                "{remote}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// R8a: локальные runtime, execution profiles и планы действий с контейнерами.
//
// Контракт разделяет «построить точный план» и «выполнить»: CLI-провайдер
// никогда не выполняет мутирующую операцию без отдельного согласования, а
// возвращает типизированный APPROVAL_REQUIRED с точным argv.
// ---------------------------------------------------------------------------

/// Версия контракта R8a.
pub const R8A_API_VERSION: &str = "r8a/1";

/// Локальные root-каталоги, которые нельзя монтировать в sandbox.
const FORBIDDEN_HOST_PATHS: [&str; 6] = [
    "/proc",
    "/sys",
    "/dev",
    "/var/run/docker.sock",
    "/run/podman/podman.sock",
    "/run/user",
];

/// Pinned локальный endpoint для runtime; remote endpoints запрещены.
pub fn local_endpoint(kind: RuntimeKind) -> Result<String, PortError> {
    match kind {
        RuntimeKind::Docker => {
            #[cfg(windows)]
            {
                Ok("npipe:////./pipe/docker_engine".to_string())
            }
            #[cfg(not(windows))]
            {
                match std::env::var("HARNESSPORT_DOCKER_SOCKET") {
                    Ok(value) => {
                        let value = value.trim().to_string();
                        if !is_local_endpoint(&value) {
                            return Err(PortError::unsupported(
                                "HARNESSPORT_DOCKER_SOCKET должен быть локальным unix endpoint",
                            ));
                        }
                        Ok(value)
                    }
                    Err(_) => Ok("unix:///var/run/docker.sock".to_string()),
                }
            }
        }
        RuntimeKind::Podman => {
            #[cfg(windows)]
            {
                Err(PortError::unsupported(
                    "podman endpoint не сконфигурирован: нужен явный локальный socket",
                ))
            }
            #[cfg(not(windows))]
            {
                Ok(std::env::var("HARNESSPORT_PODMAN_SOCKET")
                    .ok()
                    .filter(|value| is_local_endpoint(value))
                    .unwrap_or_else(|| "unix:///run/podman/podman.sock".to_string()))
            }
        }
    }
}

/// Разрешены только локальные unix/npipe endpoints.
pub fn is_local_endpoint(endpoint: &str) -> bool {
    let endpoint = endpoint.trim();
    (endpoint.starts_with("unix:///") || endpoint.starts_with("npipe:////"))
        && !endpoint.contains("..")
        && !endpoint.contains("tcp://")
        && !endpoint.contains("ssh://")
        && endpoint.len() > 9
}

/// Доступность локального CLI конкретного runtime (только поиск в PATH).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeAvailability {
    /// Runtime.
    pub kind: RuntimeKind,
    /// Ожидаемый executable.
    pub executable: String,
    /// Найден в PATH.
    pub available: bool,
    /// Причина недоступности или пометка.
    pub detail: String,
    /// Что разрешено в R8a для external контейнеров.
    pub external_control: String,
    /// Что требуется для owned sandbox.
    pub owned_sandbox: String,
}

fn executable_in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for directory in std::env::split_paths(&path) {
        let candidate = directory.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        let candidate = directory.join(format!("{name}.exe"));
        #[cfg(windows)]
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Проверяет только наличие CLI; runtime не запускается и не изменяется.
pub fn runtime_availability(kind: RuntimeKind) -> RuntimeAvailability {
    let executable = kind.executable().to_string();
    match executable_in_path(&executable) {
        Some(path) => RuntimeAvailability {
            kind,
            executable,
            available: true,
            detail: format!("найден: {}", path.display()),
            external_control: "observe-only (attach/detach без stop/remove)".to_string(),
            owned_sandbox: "требуется отдельное согласование владельца".to_string(),
        },
        None => RuntimeAvailability {
            kind,
            executable,
            available: false,
            detail: "CLI не найден в PATH: установка автоматически не выполняется".to_string(),
            external_control: "NOT_VERIFIED".to_string(),
            owned_sandbox: "BLOCKED".to_string(),
        },
    }
}

/// Сетевой режим sandbox: в R8a разрешён только none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkMode {
    /// Сеть полностью отключена.
    None,
}

/// Разрешённый mount в sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileMount {
    /// Разрешённый operator-каталог.
    pub source: PathBuf,
    /// Абсолютный путь внутри контейнера.
    pub target: PathBuf,
    /// Только чтение.
    pub read_only: bool,
}

/// Политика монтирования: только эти каталоги хоста.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountPolicy {
    /// Корни, разрешённые оператором.
    pub allowed_roots: Vec<PathBuf>,
}

/// ExecutionProfile owned sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionProfile {
    /// Идентификатор профиля (operator-defined).
    pub id: String,
    /// Образ, закреплённый digest-ом (`repo@sha256:<64 hex>`).
    pub image: String,
    /// Сеть.
    pub network: NetworkMode,
    /// CPU в millicores (100..=8000).
    pub cpu_millis: u32,
    /// Память MiB (64..=16384).
    pub memory_mb: u32,
    /// Лимит PIDs (16..=4096).
    pub pids: u32,
    /// Пользователь контейнера; UID 0 запрещён.
    pub user: String,
    /// Явные mounts.
    pub mounts: Vec<ProfileMount>,
    /// Writable root-layer (ephemeral, не host).
    pub writable_root: bool,
    /// Явный argv после образа (пусто = default CMD образа).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
}

impl ExecutionProfile {
    /// Базовый профиль с заданным digest-образом.
    pub fn basic(image: impl Into<String>) -> Self {
        Self {
            id: "sandbox-basic".to_string(),
            image: image.into(),
            network: NetworkMode::None,
            cpu_millis: 500,
            memory_mb: 512,
            pids: 64,
            user: "65532:65532".to_string(),
            mounts: Vec::new(),
            writable_root: true,
            command: Vec::new(),
        }
    }

    /// Валидация всех ограничений. Возвращает типизированную ошибку.
    pub fn validate(&self, policy: &MountPolicy) -> Result<(), PortError> {
        if self.id.is_empty() || self.id.len() > 64 {
            return Err(PortError::invalid_input(
                "profile.id пуст или слишком длинный",
            ));
        }
        validate_pinned_image(&self.image)?;
        if self.cpu_millis < 100 || self.cpu_millis > 8000 {
            return Err(PortError::invalid_input("cpu_millis вне 100..=8000"));
        }
        if self.memory_mb < 64 || self.memory_mb > 16_384 {
            return Err(PortError::invalid_input("memory_mb вне 64..=16384"));
        }
        if self.pids < 16 || self.pids > 4096 {
            return Err(PortError::invalid_input("pids вне 16..=4096"));
        }
        let uid = parse_linux_id(&self.user, "user")?;
        if uid == 0 {
            return Err(PortError::permission_required("root-пользователь запрещён"));
        }
        if self.command.len() > 16 {
            return Err(PortError::invalid_input("command: не более 16 аргументов"));
        }
        for argument in &self.command {
            if argument.is_empty()
                || argument.len() > 256
                || argument.chars().any(|symbol| symbol.is_control())
            {
                return Err(PortError::invalid_input(
                    "command: аргумент пуст, длиннее 256 или содержит control-символы",
                ));
            }
        }
        let mut targets = BTreeSet::new();
        for mount in &self.mounts {
            validate_mount(mount, policy)?;
            if !targets.insert(mount.target.clone()) {
                return Err(PortError::invalid_input("дубликат target в mounts"));
            }
        }
        Ok(())
    }
}

fn validate_pinned_image(image: &str) -> Result<(), PortError> {
    let Some((repository, digest)) = image.split_once("@sha256:") else {
        return Err(PortError::new(
            ErrorCode::Unsupported,
            "образ должен быть закреплён digest-ом repo@sha256:<64 hex>",
        ));
    };
    let valid_repo = !repository.is_empty()
        && repository.len() <= 255
        && repository
            .chars()
            .all(|symbol| symbol.is_ascii_alphanumeric() || "-_.:/@".contains(symbol));
    let valid_digest =
        digest.len() == 64 && digest.chars().all(|symbol| symbol.is_ascii_hexdigit());
    if !valid_repo || !valid_digest {
        return Err(PortError::new(
            ErrorCode::Unsupported,
            "образ должен быть закреплён digest-ом repo@sha256:<64 hex>",
        ));
    }
    Ok(())
}

const BROAD_ROOTS: [&str; 8] = [
    "/", "/home", "/root", "/etc", "/usr", "/var", "/var/run", "/run",
];

fn parse_linux_id(value: &str, field: &str) -> Result<u32, PortError> {
    let parts: Vec<&str> = value.split(':').collect();
    if parts.is_empty()
        || parts.len() > 2
        || parts.iter().any(|part| {
            part.is_empty()
                || !part.chars().all(|symbol| symbol.is_ascii_digit())
                || part.parse::<u32>().is_err()
        })
    {
        return Err(PortError::invalid_input(format!(
            "{field} должен быть числовым uid или uid:gid"
        )));
    }
    parts[0]
        .parse::<u32>()
        .map_err(|_| PortError::invalid_input(format!("{field}: uid вне диапазона")))
}

fn reject_unsafe_path(path: &std::path::Path, label: &str) -> Result<(), PortError> {
    let text = path.to_string_lossy();
    if text.contains(',') {
        return Err(PortError::invalid_input(format!(
            "{label} не должен содержать запятую (неоднозначный mount CSV)"
        )));
    }
    if path
        .components()
        .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err(PortError::unsupported(format!("{label} содержит ..")));
    }
    Ok(())
}

fn canonical_root(root: &std::path::Path) -> Result<PathBuf, PortError> {
    if !root.is_absolute() {
        return Err(PortError::unsupported(
            "operator mount root должен быть абсолютным",
        ));
    }
    std::fs::canonicalize(root).map_err(|error| {
        PortError::unsupported(format!("operator mount root {}: {error}", root.display()))
    })
}

fn validate_mount(mount: &ProfileMount, policy: &MountPolicy) -> Result<(), PortError> {
    let source = &mount.source;
    reject_unsafe_path(source, "mount source")?;
    reject_unsafe_path(&mount.target, "mount target")?;
    if mount.target != std::path::Path::new("/workspace")
        && mount.target != std::path::Path::new("/data")
    {
        return Err(PortError::invalid_input(
            "target допускается только /workspace или /data",
        ));
    }
    if FORBIDDEN_HOST_PATHS
        .iter()
        .any(|forbidden| source.starts_with(forbidden))
    {
        return Err(PortError::permission_required(format!(
            "запрещённый host path: {}",
            source.display()
        )));
    }
    // Broad roots проверяются до платформенной абсолютности: "/" не absolute
    // на Windows, но всё равно запрещён.
    let normalized = source.to_string_lossy().replace('\\', "/");
    for root in BROAD_ROOTS {
        if normalized == root {
            return Err(PortError::permission_required(format!(
                "слишком широкий mount root: {root}"
            )));
        }
    }
    if !source.is_absolute() {
        return Err(PortError::unsupported(
            "mount source должен быть абсолютным",
        ));
    }
    let metadata = std::fs::symlink_metadata(source).map_err(|error| {
        PortError::unsupported(format!("mount source {}: {error}", source.display()))
    })?;
    if metadata.file_type().is_symlink() {
        return Err(PortError::permission_required(format!(
            "mount source не должен быть симлинком: {}",
            source.display()
        )));
    }
    if !policy
        .allowed_roots
        .iter()
        .any(|root| source.starts_with(root))
    {
        return Err(PortError::permission_required(format!(
            "mount вне operator-allowlist: {}",
            source.display()
        )));
    }
    // Каноническая проверка: symlink/reparse внутри пути не должен вывести за
    // пределы доверенного корня.
    let canonical = std::fs::canonicalize(source).map_err(|error| {
        PortError::unsupported(format!("mount source {}: {error}", source.display()))
    })?;
    for root in &policy.allowed_roots {
        if canonical.starts_with(canonical_root(root)?) {
            return Ok(());
        }
    }
    Err(PortError::permission_required(format!(
        "canonical mount вне operator-allowlist: {}",
        canonical.display()
    )))
}

/// Действие плана с контейнером.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanAction {
    /// Создание owned sandbox.
    Create,
    /// Запуск owned sandbox.
    Start,
    /// Инспекция (read-only).
    Inspect,
    /// Остановка owned sandbox.
    Stop,
    /// Удаление owned sandbox.
    Remove,
    /// Probe внешнего контейнера (exec, отдельное согласование).
    Probe,
}

/// Точный план действия: argv без shell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionPlan {
    /// Runtime.
    pub kind: RuntimeKind,
    /// Действие.
    pub action: PlanAction,
    /// Точный argv (executable уже первый элемент).
    pub argv: Vec<String>,
    /// Всегда true: план не исполняется без отдельного согласования.
    pub requires_approval: bool,
    /// Идентификатор контейнера, если известен.
    pub container_id: Option<String>,
    /// Короткое человекочитаемое описание без секретов.
    pub summary: String,
}

impl ActionPlan {
    fn new(
        kind: RuntimeKind,
        action: PlanAction,
        argv: Vec<String>,
        container_id: Option<String>,
        summary: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            action,
            argv,
            requires_approval: true,
            container_id,
            summary: summary.into(),
        }
    }

    /// Строка для логов и отчётов (те же argv, без shell).
    pub fn command_line(&self) -> String {
        self.argv.join(" ")
    }
}

/// План создания owned sandbox.
pub fn sandbox_create_argv(
    kind: RuntimeKind,
    profile: &ExecutionProfile,
    name: &str,
    request_key: &str,
) -> Vec<String> {
    let mut argv: Vec<String> = vec![kind.executable().to_string(), "create".to_string()];
    argv.push("--name".to_string());
    argv.push(name.to_string());
    argv.push("--label".to_string());
    argv.push("harnessport.owner=core".to_string());
    argv.push("--label".to_string());
    argv.push(format!("harnessport.sandbox={request_key}"));
    argv.push("--network".to_string());
    argv.push("none".to_string());
    argv.push("--user".to_string());
    argv.push(profile.user.clone());
    argv.push("--cap-drop".to_string());
    argv.push("ALL".to_string());
    argv.push("--security-opt".to_string());
    argv.push("no-new-privileges".to_string());
    argv.push("--pids-limit".to_string());
    argv.push(profile.pids.to_string());
    argv.push("--cpus".to_string());
    argv.push(format!(
        "{}.{:03}",
        profile.cpu_millis / 1000,
        profile.cpu_millis % 1000
    ));
    argv.push("--memory".to_string());
    argv.push(format!("{}m", profile.memory_mb));
    argv.push("--tmpfs".to_string());
    argv.push("/tmp:rw,noexec,nosuid,nodev,size=64m".to_string());
    // Образ обязан присутствовать локально: неявный pull запрещён.
    argv.push("--pull".to_string());
    argv.push("never".to_string());
    if !profile.writable_root {
        argv.push("--read-only".to_string());
    }
    for mount in &profile.mounts {
        let mut spec = format!(
            "type=bind,source={},target={}",
            mount.source.display(),
            mount.target.display()
        );
        if mount.read_only {
            spec.push_str(",readonly");
        }
        argv.push("--mount".to_string());
        argv.push(spec);
    }
    argv.push(profile.image.clone());
    argv.extend(profile.command.iter().cloned());
    argv
}

/// План запуска owned sandbox.
pub fn sandbox_start_plan(kind: RuntimeKind, container_id: &str) -> ActionPlan {
    ActionPlan::new(
        kind,
        PlanAction::Start,
        vec![
            kind.executable().to_string(),
            "start".to_string(),
            container_id.to_string(),
        ],
        Some(container_id.to_string()),
        "start owned sandbox",
    )
}

/// План инспекции контейнера.
pub fn container_inspect_plan(kind: RuntimeKind, container_id: &str) -> ActionPlan {
    ActionPlan::new(
        kind,
        PlanAction::Inspect,
        vec![
            kind.executable().to_string(),
            "inspect".to_string(),
            container_id.to_string(),
        ],
        Some(container_id.to_string()),
        "inspect container",
    )
}

/// План остановки owned sandbox.
pub fn sandbox_stop_plan(kind: RuntimeKind, container_id: &str) -> ActionPlan {
    ActionPlan::new(
        kind,
        PlanAction::Stop,
        vec![
            kind.executable().to_string(),
            "stop".to_string(),
            container_id.to_string(),
        ],
        Some(container_id.to_string()),
        "stop owned sandbox",
    )
}

/// План удаления owned sandbox (без force).
pub fn sandbox_remove_plan(kind: RuntimeKind, container_id: &str) -> ActionPlan {
    ActionPlan::new(
        kind,
        PlanAction::Remove,
        vec![
            kind.executable().to_string(),
            "rm".to_string(),
            container_id.to_string(),
        ],
        Some(container_id.to_string()),
        "remove owned sandbox",
    )
}

/// План probe внешнего контейнера: только фиксированная read-only команда.
pub fn container_probe_plan(
    kind: RuntimeKind,
    container_id: &str,
    engine: &str,
) -> Result<ActionPlan, PortError> {
    let command = match engine {
        "dsh" => vec!["--version"],
        "pi" => vec!["--version"],
        "opencode" => vec!["--version"],
        "codex" => vec!["--version"],
        _ => {
            return Err(PortError::unsupported(
                "probe поддерживает только allowlisted engine hints",
            ));
        }
    };
    let mut argv = vec![
        kind.executable().to_string(),
        "exec".to_string(),
        container_id.to_string(),
        engine.to_string(),
    ];
    argv.extend(command.into_iter().map(ToString::to_string));
    Ok(ActionPlan::new(
        kind,
        PlanAction::Probe,
        argv,
        Some(container_id.to_string()),
        format!("read-only probe engine {engine}"),
    ))
}

/// Результат выполнения плана.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionOutcome {
    /// Действие.
    pub action: PlanAction,
    /// Идентификатор контейнера, если есть.
    pub container_id: Option<String>,
    /// Безопасное описание результата (без raw inspect/env).
    pub detail: String,
}

/// Исполнитель планов.
#[async_trait]
pub trait ContainerExecutor: Send + Sync {
    /// Выполняет ровно переданный план. Реализация обязана проверить, что
    /// план не был изменён и что операция разрешена.
    async fn execute(&self, plan: &ActionPlan) -> Result<ActionOutcome, PortError>;

    /// Требуется ли установленный runtime: настоящий executor обязан
    /// проверять доступность до dispatch и падать fail-closed.
    fn requires_runtime(&self) -> bool {
        false
    }
}

/// Реальный исполнитель R8a: никогда не выполняет мутирующие операции —
/// возвращает APPROVAL_REQUIRED с точным argv для отдельного согласования.
#[derive(Debug, Clone, Copy, Default)]
pub struct ApprovalGatedExecutor;

#[async_trait]
impl ContainerExecutor for ApprovalGatedExecutor {
    async fn execute(&self, plan: &ActionPlan) -> Result<ActionOutcome, PortError> {
        Err(PortError::new(
            ErrorCode::ApprovalRequired,
            format!(
                "требуется отдельное согласование владельца: {}",
                plan.command_line()
            ),
        ))
    }
}

/// Исполнитель, который реально запускает ровно переданный argv через
/// инжектируемый `CommandRunner`. Создаётся только при явном operator-opt-in;
/// по умолчанию используется `ApprovalGatedExecutor`.
pub struct OperatorExecutor<R: CommandRunner + Clone> {
    runner: R,
    timeout: Duration,
    max_bytes: usize,
}

impl<R: CommandRunner + Clone> OperatorExecutor<R> {
    /// Создаёт executor с ограниченным таймаутом и размером вывода.
    pub fn new(runner: R) -> Self {
        Self {
            runner,
            timeout: Duration::from_secs(120),
            max_bytes: 1024 * 1024,
        }
    }
}

#[async_trait]
impl<R: CommandRunner + Clone + 'static> ContainerExecutor for OperatorExecutor<R> {
    fn requires_runtime(&self) -> bool {
        true
    }

    async fn execute(&self, plan: &ActionPlan) -> Result<ActionOutcome, PortError> {
        let Some((executable, argv)) = plan.argv.split_first() else {
            return Err(PortError::invalid_input("план не содержит executable"));
        };
        if executable.contains('/') || executable.contains('\\') || executable.contains("..") {
            return Err(PortError::invalid_input(
                "executable в плане должен быть именем из PATH",
            ));
        }
        let arguments: Vec<OsString> = argv.iter().map(OsString::from).collect();
        let output = self
            .runner
            .run(
                std::path::Path::new(executable),
                &arguments,
                self.timeout,
                self.max_bytes,
            )
            .await?;
        if output.status != 0 {
            return Err(PortError::new(
                ErrorCode::EngineError,
                format!("runtime {executable} завершился с кодом {}", output.status),
            ));
        }
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let container_id = match plan.action {
            PlanAction::Create => {
                let id = stdout.lines().last().unwrap_or("").trim().to_string();
                if id.is_empty() || !id.chars().all(|symbol| symbol.is_ascii_alphanumeric()) {
                    return Err(PortError::new(
                        ErrorCode::EngineError,
                        "runtime не вернул container id",
                    ));
                }
                Some(id)
            }
            _ => plan.container_id.clone(),
        };
        Ok(ActionOutcome {
            action: plan.action,
            container_id,
            detail: format!("{executable} {:?}: ok", plan.action),
        })
    }
}

/// Сертификационный исполнитель: перед каждой мутацией проверяет identity
/// daemon по pinned local endpoint, затем исполняет ровно переданный argv.
/// Любое расхождение — `NOT_VERIFIED` до вызова мутирующей команды.
pub struct CertifiedRuntimeExecutor<R: CommandRunner + Clone> {
    runner: R,
    runtime: RuntimeKind,
    endpoint: String,
    daemon_id: String,
}

impl<R: CommandRunner + Clone> CertifiedRuntimeExecutor<R> {
    /// Создаёт исполнитель с проверенными endpoint и daemon id.
    pub fn new(
        runner: R,
        runtime: RuntimeKind,
        endpoint: &str,
        daemon_id: &str,
    ) -> Result<Self, PortError> {
        let endpoint = match runtime {
            RuntimeKind::Docker => validate_docker_endpoint(endpoint)?,
            RuntimeKind::Podman => validate_podman_socket(endpoint)?,
        };
        let daemon_id = daemon_id.trim().to_string();
        if daemon_id.is_empty()
            || daemon_id.len() > 128
            || !daemon_id
                .chars()
                .all(|symbol| symbol.is_ascii_alphanumeric() || "-_.:".contains(symbol))
        {
            return Err(PortError::invalid_input(
                "daemon_id пуст, длиннее 128 или содержит недопустимые символы",
            ));
        }
        Ok(Self {
            runner,
            runtime,
            endpoint,
            daemon_id,
        })
    }

    fn plan_endpoint_matches(&self, plan: &ActionPlan) -> bool {
        let flag = match self.runtime {
            RuntimeKind::Docker => "-H",
            RuntimeKind::Podman => "--url",
        };
        let matched = plan
            .argv
            .windows(2)
            .filter(|pair| pair[0] == flag && pair[1] == self.endpoint)
            .count();
        matched == 1
    }

    async fn verify_daemon(&self) -> Result<(), PortError> {
        let mut argv: Vec<OsString> = Vec::new();
        match self.runtime {
            RuntimeKind::Docker => {
                argv.push(OsString::from("-H"));
                argv.push(OsString::from(&self.endpoint));
            }
            RuntimeKind::Podman => {
                argv.push(OsString::from("--url"));
                argv.push(OsString::from(&self.endpoint));
            }
        }
        argv.push(OsString::from("info"));
        argv.push(OsString::from("--format"));
        argv.push(OsString::from("{{.ID}}"));
        let output = self
            .runner
            .run(
                std::path::Path::new(self.runtime.executable()),
                &argv,
                Duration::from_secs(15),
                4 * 1024 * 1024,
            )
            .await
            .map_err(|error| {
                PortError::new(
                    ErrorCode::NotVerified,
                    format!("проверка daemon id не выполнена: {}", error.message),
                )
            })?;
        if output.status != 0 {
            return Err(PortError::new(
                ErrorCode::NotVerified,
                "runtime info недоступен: daemon не сертифицирован",
            ));
        }
        let actual = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if actual != self.daemon_id {
            return Err(PortError::new(
                ErrorCode::NotVerified,
                "daemon id не совпадает с сертифицированным",
            ));
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl<R: CommandRunner + Clone + 'static> ContainerExecutor for CertifiedRuntimeExecutor<R> {
    fn requires_runtime(&self) -> bool {
        true
    }

    async fn execute(&self, plan: &ActionPlan) -> Result<ActionOutcome, PortError> {
        if plan.kind != self.runtime {
            return Err(PortError::new(
                ErrorCode::NotVerified,
                "runtime плана не совпадает с сертифицированным",
            ));
        }
        if !self.plan_endpoint_matches(plan) {
            return Err(PortError::new(
                ErrorCode::NotVerified,
                "endpoint плана не совпадает с сертифицированным",
            ));
        }
        self.verify_daemon().await?;
        OperatorExecutor::new(self.runner.clone())
            .execute(plan)
            .await
    }
}

#[cfg(test)]
mod certified_tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Clone)]
    struct CertRunner {
        calls: Arc<Mutex<Vec<Vec<String>>>>,
        info: Arc<Mutex<(i32, String)>>,
    }

    impl CertRunner {
        fn new(status: i32, id: &str) -> Self {
            Self {
                calls: Arc::new(Mutex::new(Vec::new())),
                info: Arc::new(Mutex::new((status, id.to_string()))),
            }
        }
    }

    #[async_trait::async_trait]
    impl CommandRunner for CertRunner {
        async fn run(
            &self,
            _executable: &std::path::Path,
            argv: &[OsString],
            _timeout: Duration,
            _max_bytes: usize,
        ) -> Result<CommandOutput, PortError> {
            let values: Vec<String> = argv
                .iter()
                .map(|value| value.to_string_lossy().into_owned())
                .collect();
            self.calls.lock().expect("calls").push(values.clone());
            if values.iter().any(|value| value == "info") {
                let (status, id) = self.info.lock().expect("info").clone();
                return Ok(CommandOutput {
                    status,
                    stdout: id.into_bytes(),
                    truncated: false,
                });
            }
            if values.iter().any(|value| value == "ps") {
                return Ok(CommandOutput {
                    status: 0,
                    stdout: Vec::new(),
                    truncated: false,
                });
            }
            Ok(CommandOutput {
                status: 0,
                stdout: b"ctr1\n".to_vec(),
                truncated: false,
            })
        }
    }

    fn plan(kind: RuntimeKind, endpoint: &str) -> ActionPlan {
        let flag = match kind {
            RuntimeKind::Docker => "-H",
            RuntimeKind::Podman => "--url",
        };
        ActionPlan::new(
            kind,
            PlanAction::Create,
            vec![
                kind.executable().to_string(),
                flag.to_string(),
                endpoint.to_string(),
                "create".to_string(),
            ],
            None,
            "create",
        )
    }

    #[tokio::test]
    async fn identity_mismatch_blocks_mutation() {
        let runner = CertRunner::new(0, "daemon-other");
        let executor = CertifiedRuntimeExecutor::new(
            runner.clone(),
            RuntimeKind::Docker,
            "unix:///var/run/docker.sock",
            "daemon-1",
        )
        .expect("executor");
        let error = executor
            .execute(&plan(RuntimeKind::Docker, "unix:///var/run/docker.sock"))
            .await
            .expect_err("mismatch");
        assert_eq!(error.code, ErrorCode::NotVerified);
        let calls = runner.calls.lock().expect("calls");
        assert_eq!(calls.len(), 1, "только info, без мутации: {calls:?}");
        assert!(calls[0].iter().any(|value| value == "info"));
    }

    #[tokio::test]
    async fn matching_identity_runs_info_then_exact_plan() {
        let runner = CertRunner::new(0, "daemon-1\n");
        let executor = CertifiedRuntimeExecutor::new(
            runner.clone(),
            RuntimeKind::Docker,
            "unix:///var/run/docker.sock",
            "daemon-1",
        )
        .expect("executor");
        let outcome = executor
            .execute(&plan(RuntimeKind::Docker, "unix:///var/run/docker.sock"))
            .await
            .expect("ok");
        assert_eq!(outcome.container_id.as_deref(), Some("ctr1"));
        let calls = runner.calls.lock().expect("calls");
        assert_eq!(calls.len(), 2, "info + create: {calls:?}");
        assert!(calls[0].iter().any(|value| value == "info"));
        assert!(calls[1].iter().any(|value| value == "create"));
    }

    #[tokio::test]
    async fn endpoint_or_kind_mismatch_blocks_before_any_call() {
        let runner = CertRunner::new(0, "daemon-1");
        let executor = CertifiedRuntimeExecutor::new(
            runner.clone(),
            RuntimeKind::Docker,
            "unix:///var/run/docker.sock",
            "daemon-1",
        )
        .expect("executor");
        let error = executor
            .execute(&plan(RuntimeKind::Docker, "unix:///run/other.sock"))
            .await
            .expect_err("endpoint");
        assert_eq!(error.code, ErrorCode::NotVerified);
        let error = executor
            .execute(&plan(RuntimeKind::Podman, "unix:///run/podman/podman.sock"))
            .await
            .expect_err("kind");
        assert_eq!(error.code, ErrorCode::NotVerified);
        assert!(runner.calls.lock().expect("calls").is_empty());
    }

    #[test]
    fn profile_command_is_validated_and_appended_after_image() {
        let policy = MountPolicy::default();
        let mut profile = ExecutionProfile::basic(format!(
            "docker.io/library/alpine@sha256:{}",
            "a".repeat(64)
        ));
        profile.command = vec!["/bin/sleep".to_string(), "300".to_string()];
        profile.validate(&policy).expect("valid");
        let argv = sandbox_create_argv(RuntimeKind::Docker, &profile, "n", "req");
        assert_eq!(&argv[argv.len() - 2..], ["/bin/sleep", "300"]);
        let mut bad = profile.clone();
        bad.command = vec!["bad\u{0007}arg".to_string()];
        assert_eq!(
            bad.validate(&policy).expect_err("control").code,
            ErrorCode::InvalidInput
        );
        let mut bad = profile;
        bad.command = vec!["x".to_string(); 17];
        assert_eq!(
            bad.validate(&policy).expect_err("too many").code,
            ErrorCode::InvalidInput
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn docker_endpoint_env_override_is_used_and_local_only() {
        // SAFETY: тест держит единственную модификацию env в этом процессе
        // и не читает его из других потоков параллельно.
        unsafe {
            std::env::set_var(
                "HARNESSPORT_DOCKER_SOCKET",
                "unix:///run/user/1000/docker.sock",
            );
        }
        assert_eq!(
            local_endpoint(RuntimeKind::Docker).expect("env endpoint"),
            "unix:///run/user/1000/docker.sock"
        );
        unsafe {
            std::env::set_var("HARNESSPORT_DOCKER_SOCKET", "tcp://127.0.0.1:2375");
        }
        assert_eq!(
            local_endpoint(RuntimeKind::Docker)
                .expect_err("remote endpoint")
                .code,
            ErrorCode::Unsupported
        );
        unsafe {
            std::env::remove_var("HARNESSPORT_DOCKER_SOCKET");
        }
        assert_eq!(
            local_endpoint(RuntimeKind::Docker).expect("default endpoint"),
            "unix:///var/run/docker.sock"
        );
    }

    #[tokio::test]
    async fn provider_uses_injected_docker_endpoint() {
        let runner = CertRunner::new(0, "daemon-1");
        let provider = CliRuntimeProvider::new(
            runner.clone(),
            RuntimeKind::Docker,
            EnvironmentId::new("env-host").expect("env"),
        )
        .with_docker_endpoint(Some("unix:///run/custom.sock".to_string()));
        let inventory = provider.discover().await.expect("inventory");
        assert_eq!(inventory.runtimes[0].endpoint, "local:docker:daemon-1");
        let calls = runner.calls.lock().expect("calls");
        assert!(!calls.is_empty());
        assert!(
            calls
                .iter()
                .all(|argv| argv.iter().any(|value| value == "unix:///run/custom.sock")),
            "все вызовы на injected endpoint: {calls:?}"
        );
    }
}
