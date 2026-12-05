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
}

impl<R: CommandRunner> CliRuntimeProvider<R> {
    /// Явный локальный Podman socket (без чтения process env).
    pub fn with_podman_socket(mut self, socket: Option<PathBuf>) -> Self {
        self.podman_socket = socket;
        self
    }

    /// Создаёт провайдер.
    pub fn new(runner: R, kind: RuntimeKind, environment_id: EnvironmentId) -> Self {
        Self {
            runner,
            executable: PathBuf::from(kind.executable()),
            podman_socket: None,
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
