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

    /// Явный абсолютный путь к CLI (используется remote connector allowlist).
    pub fn with_executable(mut self, executable: PathBuf) -> Self {
        self.executable = executable;
        self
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
                    // Docker Desktop на macOS/Linux использует context
                    // `desktop-linux` (Windows-контейнеры — `desktop-windows`),
                    // а не только `default`. Принимаем только известные
                    // локальные context-имена и всё равно проверяем endpoint
                    // как строго локальный unix/npipe ниже.
                    if !matches!(
                        selected.as_str(),
                        "default" | "desktop-linux" | "desktop-windows"
                    ) {
                        return Err(PortError::new(
                            ErrorCode::Unsupported,
                            format!("remote/неизвестный context отклонён: {selected}"),
                        ));
                    }
                    let host = self
                        .call(&[
                            "context",
                            "inspect",
                            selected.as_str(),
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
            // Podman: pinned local socket для каждого вызова. `{{.ID}}` не
            // является полем Podman info (официальный Go-template контракт
            // использует `.Host.Hostname`); иначе info всегда пустой.
            RuntimeKind::Podman => {
                self.call(&[
                    "--url",
                    &transport,
                    "info",
                    "--format",
                    "{{.Host.Hostname}}",
                ])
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

/// Токены образа, а не произвольные подстроки: `postgres:16-alpine` не
/// должен становиться кандидатом `pi` из-за «al**pi**ne».
fn image_engine_tokens(image: &str) -> BTreeSet<String> {
    image
        .split(|symbol: char| !symbol.is_ascii_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

fn engine_candidates(labels: &BTreeMap<String, String>, image: &str) -> Vec<String> {
    let mut engines: BTreeSet<String> = BTreeSet::new();
    if let Some(engine) = labels.get("harnessport.engine") {
        let value = engine.trim().to_ascii_lowercase();
        if ENGINE_HINTS.contains(&value.as_str()) {
            engines.insert(value);
        }
    }
    let tokens = image_engine_tokens(image);
    for engine in ENGINE_HINTS {
        if tokens.contains(engine) {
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

/// Строгая проверка локального endpoint (unix absolute socket или canonical
/// Windows Docker npipe). Remote/control/пути с `..`/`.`/пустыми сегментами
/// отклоняются. Единая функция для обоих runtime, config, планов и сокетов.
pub fn validate_local_endpoint(raw: &str) -> Result<String, PortError> {
    let text = raw.trim();
    if text.is_empty()
        || text.len() > 256
        || text
            .chars()
            .any(|symbol| symbol.is_control() || symbol.is_whitespace())
    {
        return Err(PortError::unsupported(
            "endpoint не локальный или небезопасный",
        ));
    }
    if let Some(path) = text.strip_prefix("unix://") {
        let valid = path.len() > 1
            && path.starts_with('/')
            && !path.contains('\\')
            && path[1..]
                .split('/')
                .all(|component| !component.is_empty() && component != "." && component != "..");
        if !valid {
            return Err(PortError::unsupported(
                "unix endpoint небезопасен: требуется absolute canonical path",
            ));
        }
        return Ok(format!("unix://{path}"));
    }
    if let Some(name) = text.strip_prefix("npipe:////./pipe/") {
        if !name.is_empty()
            && name.len() <= 64
            && name
                .chars()
                .all(|symbol| symbol.is_ascii_alphanumeric() || "-_.".contains(symbol))
        {
            return Ok(format!("npipe:////./pipe/{name}"));
        }
    }
    Err(PortError::unsupported(
        "разрешён только локальный unix/npipe endpoint",
    ))
}

/// Docker endpoint: local unix/npipe (unified strict validator).
pub fn validate_docker_endpoint(raw: &str) -> Result<String, PortError> {
    validate_local_endpoint(raw)
}

/// Podman socket: только локальный unix (unified strict validator).
pub fn validate_podman_socket(raw: &str) -> Result<String, PortError> {
    let text = raw.trim();
    let candidate = if text.starts_with('/') {
        format!("unix://{text}")
    } else {
        text.to_string()
    };
    let normalized = validate_local_endpoint(&candidate)?;
    if !normalized.starts_with("unix://") {
        return Err(PortError::unsupported(
            "Podman принимает только локальный unix socket",
        ));
    }
    Ok(normalized)
}

/// Значение Docker endpoint из явного env-значения (чистая функция для тестов).
pub fn docker_endpoint_from_value(value: Option<&str>) -> Result<String, PortError> {
    match value {
        Some(raw) => {
            let normalized = validate_docker_endpoint(raw)?;
            #[cfg(not(windows))]
            if !normalized.starts_with("unix://") {
                return Err(PortError::unsupported(
                    "HARNESSPORT_DOCKER_SOCKET должен быть локальным unix endpoint",
                ));
            }
            Ok(normalized)
        }
        None => {
            #[cfg(windows)]
            {
                Ok("npipe:////./pipe/docker_engine".to_string())
            }
            #[cfg(not(windows))]
            {
                Ok("unix:///var/run/docker.sock".to_string())
            }
        }
    }
}

/// Значение Podman endpoint из явного env-значения (чистая функция для тестов).
pub fn podman_endpoint_from_value(value: Option<&str>) -> Result<String, PortError> {
    match value {
        Some(raw) => validate_podman_socket(raw),
        None => Ok("unix:///run/podman/podman.sock".to_string()),
    }
}

/// Pinned локальный endpoint для runtime; remote endpoints запрещены.
pub fn local_endpoint(kind: RuntimeKind) -> Result<String, PortError> {
    match kind {
        RuntimeKind::Docker => {
            #[cfg(windows)]
            {
                let value = std::env::var("HARNESSPORT_DOCKER_SOCKET").ok();
                docker_endpoint_from_value(value.as_deref())
            }
            #[cfg(not(windows))]
            {
                let value = std::env::var("HARNESSPORT_DOCKER_SOCKET").ok();
                docker_endpoint_from_value(value.as_deref())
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
                let value = std::env::var("HARNESSPORT_PODMAN_SOCKET").ok();
                podman_endpoint_from_value(value.as_deref())
            }
        }
    }
}

/// Разрешены только строго локальные canonical unix/npipe endpoints.
pub fn is_local_endpoint(endpoint: &str) -> bool {
    validate_local_endpoint(endpoint).is_ok()
}

/// Файловый путь unix-socket для endpoint (npipe даёт None).
pub fn endpoint_socket_path(endpoint: &str) -> Option<PathBuf> {
    let normalized = validate_local_endpoint(endpoint).ok()?;
    normalized.strip_prefix("unix://").map(PathBuf::from)
}

/// Стандартные host-пути runtime sockets, недоступные для bind mount.
pub fn default_runtime_socket_paths() -> Vec<PathBuf> {
    let mut paths = vec![
        PathBuf::from("/var/run/docker.sock"),
        PathBuf::from("/run/docker.sock"),
        PathBuf::from("/run/podman/podman.sock"),
    ];
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let Ok(metadata) = std::fs::metadata("/proc/self") {
            let uid = metadata.uid();
            for candidate in [
                format!("/run/user/{uid}/docker.sock"),
                format!("/run/user/{uid}/podman/podman.sock"),
            ] {
                let path = PathBuf::from(candidate);
                if !paths.contains(&path) {
                    paths.push(path);
                }
            }
        }
    }
    paths
}

/// Стандартные сокеты + unix-пути из переданных effective endpoints.
pub fn runtime_socket_paths_for_endpoints(endpoints: &[String]) -> Vec<PathBuf> {
    let mut paths = default_runtime_socket_paths();
    for endpoint in endpoints {
        if let Some(socket) = endpoint_socket_path(endpoint) {
            if !paths.contains(&socket) {
                paths.push(socket);
            }
        }
    }
    paths
}

/// Стандартные сокеты + сокеты из effective local_endpoint обоих runtime.
pub fn effective_runtime_socket_paths() -> Vec<PathBuf> {
    let mut endpoints = Vec::new();
    if let Ok(endpoint) = local_endpoint(RuntimeKind::Docker) {
        endpoints.push(endpoint);
    }
    if let Ok(endpoint) = local_endpoint(RuntimeKind::Podman) {
        endpoints.push(endpoint);
    }
    runtime_socket_paths_for_endpoints(&endpoints)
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

impl MountPolicy {
    /// Валидирует operator-allowlist до использования mount-путей.
    pub fn validate(&self) -> Result<(), PortError> {
        for root in &self.allowed_roots {
            validate_allowed_root(root)?;
        }
        Ok(())
    }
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
    /// Явный entrypoint (exec-форма, только абсолютный путь; None = ENTRYPOINT образа).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entrypoint: Option<String>,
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
            entrypoint: None,
        }
    }

    /// Валидация всех ограничений (стандартные host sockets + env endpoints).
    pub fn validate(&self, policy: &MountPolicy) -> Result<(), PortError> {
        self.validate_with_runtime_sockets(policy, &effective_runtime_socket_paths())
    }

    /// Валидация с явным списком host runtime sockets, которые нельзя
    /// смонтировать в sandbox (включая канонические алиасы).
    pub fn validate_with_runtime_sockets(
        &self,
        policy: &MountPolicy,
        runtime_sockets: &[PathBuf],
    ) -> Result<(), PortError> {
        policy.validate()?;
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
        if let Some(entrypoint) = &self.entrypoint {
            if !is_safe_entrypoint(entrypoint) {
                return Err(PortError::invalid_input(
                    "entrypoint: требуется абсолютный путь без control/пробельных символов, ≤256",
                ));
            }
        }
        let mut targets = BTreeSet::new();
        for mount in &self.mounts {
            validate_mount(mount, policy, runtime_sockets)?;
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

fn normalized_path_text(path: &std::path::Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    if text.len() > 1 {
        text.trim_end_matches('/').to_string()
    } else {
        text
    }
}

fn is_broad_root(path: &std::path::Path) -> bool {
    let normalized = normalized_path_text(path);
    BROAD_ROOTS.iter().any(|root| normalized == *root)
}

fn validate_allowed_root(root: &std::path::Path) -> Result<(), PortError> {
    reject_unsafe_path(root, "operator mount root")?;
    if root
        .to_string_lossy()
        .chars()
        .any(|symbol| symbol.is_control())
    {
        return Err(PortError::invalid_input(
            "operator mount root содержит control-символы",
        ));
    }
    if is_broad_root(root) {
        return Err(PortError::permission_required(format!(
            "слишком широкий operator mount root: {}",
            root.display()
        )));
    }
    let canonical = canonical_root(root)?;
    if is_broad_root(&canonical) {
        return Err(PortError::permission_required(format!(
            "operator mount root ведёт в слишком широкий каталог: {}",
            canonical.display()
        )));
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

fn validate_mount(
    mount: &ProfileMount,
    policy: &MountPolicy,
    runtime_sockets: &[PathBuf],
) -> Result<(), PortError> {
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
    let mut allowed = false;
    for root in &policy.allowed_roots {
        if canonical.starts_with(canonical_root(root)?) {
            allowed = true;
            break;
        }
    }
    if !allowed {
        return Err(PortError::permission_required(format!(
            "canonical mount вне operator-allowlist: {}",
            canonical.display()
        )));
    }
    reject_runtime_socket_mount(source, &canonical, runtime_sockets)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        let metadata = std::fs::metadata(&canonical).map_err(|error| {
            PortError::unsupported(format!("mount source {}: {error}", canonical.display()))
        })?;
        let file_type = metadata.file_type();
        if file_type.is_socket()
            || file_type.is_fifo()
            || file_type.is_block_device()
            || file_type.is_char_device()
        {
            return Err(PortError::permission_required(format!(
                "mount source не обычный файл/каталог: {}",
                source.display()
            )));
        }
    }
    Ok(())
}

/// Запрещает bind-mount runtime socket или любого каталога/алиаса, который
/// канонически содержит такой socket (защита от доступа sandbox к daemon).
fn reject_runtime_socket_mount(
    source: &std::path::Path,
    canonical: &std::path::Path,
    runtime_sockets: &[PathBuf],
) -> Result<(), PortError> {
    for socket in runtime_sockets {
        let mut candidates = vec![socket.clone()];
        if let Ok(resolved) = std::fs::canonicalize(socket) {
            candidates.push(resolved);
        } else if let (Some(parent), Some(name)) = (socket.parent(), socket.file_name()) {
            if let Ok(resolved_parent) = std::fs::canonicalize(parent) {
                candidates.push(resolved_parent.join(name));
            }
        }
        for candidate in candidates {
            let overlaps = source == candidate
                || source.starts_with(&candidate)
                || candidate.starts_with(source)
                || canonical == candidate
                || canonical.starts_with(&candidate)
                || candidate.starts_with(canonical);
            if overlaps {
                return Err(PortError::permission_required(format!(
                    "mount пересекается с runtime socket: {}",
                    socket.display()
                )));
            }
        }
    }
    Ok(())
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
    if let Some(entrypoint) = &profile.entrypoint {
        argv.push("--entrypoint".to_string());
        argv.push(entrypoint.clone());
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

/// Формат безопасной инспекции: только полный ID, состояние и labels.
/// Сырой inspect/env/mounts наружу не выводится.
pub const CONTAINER_INSPECT_FORMAT: &str = "{{.Id}}|{{.State.Status}}|{{json .Config.Labels}}";

/// План инспекции контейнера (строго container-only, read-only).
pub fn container_inspect_plan(kind: RuntimeKind, container_id: &str) -> ActionPlan {
    ActionPlan::new(
        kind,
        PlanAction::Inspect,
        vec![
            kind.executable().to_string(),
            "inspect".to_string(),
            "--type".to_string(),
            "container".to_string(),
            "--format".to_string(),
            CONTAINER_INSPECT_FORMAT.to_string(),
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

/// Идентичность реального executor, закреплённая в конфиге test mode:
/// runtime, effective local endpoint и daemon id. Используется Core для
/// проверки, что executor соответствует durable ownership до dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeExecutionIdentity {
    /// Runtime.
    pub runtime: RuntimeKind,
    /// Effective local endpoint.
    pub endpoint: String,
    /// Ожидаемый daemon id.
    pub daemon_id: String,
}

/// Результат проверенной read-only инспекции owned-контейнера.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectedContainer {
    /// Полный container ID, совпавший с durable receipt.
    pub container_id: String,
    /// Состояние контейнера (`running`, `exited`, `created`, ...).
    pub state: String,
}

/// Исполнитель планов.
#[async_trait]
pub trait ContainerExecutor: Send + Sync {
    /// Выполняет ровно переданный план. Реализация обязана проверить, что
    /// план не был изменён и что операция разрешена.
    async fn execute(&self, plan: &ActionPlan) -> Result<ActionOutcome, PortError>;

    /// Проверяет ownership через bounded container-only inspect: полный ID
    /// должен точно совпасть с durable `container_id`, а labels — с
    /// `harnessport.owner=core` и `harnessport.sandbox=request_key`.
    /// Реализации реального runtime обязаны парсить вывод; fixture-реализации
    /// могут делегировать в execute, но не ослабляют production-путь.
    async fn inspect_owned(
        &self,
        plan: &ActionPlan,
        _owner: &str,
        _request_key: &str,
    ) -> Result<InspectedContainer, PortError> {
        if plan.action != PlanAction::Inspect {
            return Err(not_verified("inspect_owned требует Inspect-план"));
        }
        let outcome = self.execute(plan).await?;
        if outcome.action != PlanAction::Inspect || outcome.container_id != plan.container_id {
            return Err(not_verified("inspect вернул не тот action/container_id"));
        }
        Ok(InspectedContainer {
            container_id: outcome.container_id.unwrap_or_default(),
            state: "running".to_string(),
        })
    }

    /// Требуется ли установленный runtime: настоящий executor обязан
    /// проверять доступность до dispatch и падать fail-closed.
    fn requires_runtime(&self) -> bool {
        false
    }

    /// Закреплённая identity реального executor, если она есть. Core сверяет
    /// её с ownership/test mode перед claim и перед start после create.
    fn runtime_execution_identity(&self) -> Option<RuntimeExecutionIdentity> {
        None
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
                if !is_full_container_id(&id) {
                    return Err(PortError::new(
                        ErrorCode::EngineError,
                        "runtime не вернул full container id (64 hex)",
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

    async fn inspect_owned(
        &self,
        plan: &ActionPlan,
        owner: &str,
        request_key: &str,
    ) -> Result<InspectedContainer, PortError> {
        if plan.action != PlanAction::Inspect {
            return Err(not_verified("inspect_owned требует Inspect-план"));
        }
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
        if output.truncated {
            return Err(not_verified(
                "inspect вывод усечён: ownership не может быть подтверждён",
            ));
        }
        if output.status != 0 {
            return Err(not_verified(format!(
                "inspect завершился с кодом {}: контейнер не подтверждён",
                output.status
            )));
        }
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        parse_owned_inspect(&stdout, plan, owner, request_key)
    }
}

fn is_full_container_id(id: &str) -> bool {
    id.len() == 64 && id.chars().all(|symbol| symbol.is_ascii_hexdigit())
}

fn parse_owned_inspect(
    output: &str,
    plan: &ActionPlan,
    owner: &str,
    request_key: &str,
) -> Result<InspectedContainer, PortError> {
    let mut parts = output.splitn(3, '|');
    let id = parts.next().unwrap_or("").trim();
    let state = parts.next().unwrap_or("").trim();
    let labels = parts.next().unwrap_or("").trim();
    let expected_id = plan
        .container_id
        .as_deref()
        .ok_or_else(|| not_verified("inspect-план без ожидаемого container_id"))?;
    if !is_full_container_id(id) || id != expected_id {
        return Err(not_verified(
            "inspect full container ID не совпадает с durable receipt",
        ));
    }
    if state.is_empty()
        || state.len() > 32
        || !state
            .chars()
            .all(|symbol| symbol.is_ascii_alphanumeric() || symbol == '-' || symbol == '_')
    {
        return Err(not_verified("inspect вернул недопустимое состояние"));
    }
    let parsed: serde_json::Value = serde_json::from_str(labels)
        .map_err(|_| not_verified("inspect labels не являются JSON-объектом"))?;
    let object = parsed
        .as_object()
        .ok_or_else(|| not_verified("inspect labels не являются JSON-объектом"))?;
    let owner_value = object
        .get("harnessport.owner")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| not_verified("inspect не содержит label harnessport.owner"))?;
    let sandbox_value = object
        .get("harnessport.sandbox")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| not_verified("inspect не содержит label harnessport.sandbox"))?;
    if owner_value != owner || sandbox_value != request_key {
        return Err(not_verified(
            "inspect labels ownership не совпадают с durable ownership",
        ));
    }
    Ok(InspectedContainer {
        container_id: id.to_string(),
        state: state.to_string(),
    })
}

fn not_verified(message: impl Into<String>) -> PortError {
    PortError::new(ErrorCode::NotVerified, message)
}

fn is_pinned_image_arg(arg: &str) -> bool {
    let Some((repository, digest)) = arg.split_once("@sha256:") else {
        return false;
    };
    !repository.is_empty()
        && !repository.starts_with('-')
        && repository.len() <= 255
        && repository
            .chars()
            .all(|symbol| symbol.is_ascii_alphanumeric() || "-_.:/@".contains(symbol))
        && digest.len() == 64
        && digest.chars().all(|symbol| symbol.is_ascii_hexdigit())
}

fn is_safe_container_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .next()
            .is_some_and(|symbol| symbol.is_ascii_alphanumeric())
        && id
            .chars()
            .all(|symbol| symbol.is_ascii_alphanumeric() || matches!(symbol, '-' | '_' | '.'))
}

fn is_safe_entrypoint(value: &str) -> bool {
    value.starts_with('/')
        && value.len() <= 256
        && !value
            .chars()
            .any(|symbol| symbol.is_control() || symbol.is_whitespace())
}

fn validate_create_tail(argv: &[String]) -> Result<(), PortError> {
    let mut index = 0usize;
    loop {
        let Some(token) = argv.get(index) else {
            return Err(not_verified("create-план не содержит pinned image"));
        };
        let next = |offset: usize| -> Result<&str, PortError> {
            argv.get(index + offset)
                .map(String::as_str)
                .ok_or_else(|| not_verified("create-план: флаг без значения"))
        };
        match token.as_str() {
            "--name" | "--label" | "--user" | "--pids-limit" | "--cpus" | "--memory"
            | "--tmpfs" | "--mount" => {
                let value = next(1)?;
                if value.is_empty() || value.chars().any(char::is_control) {
                    return Err(not_verified("create-план: недопустимое значение флага"));
                }
                index += 2;
            }
            "--network" => {
                if next(1)? != "none" {
                    return Err(not_verified("create-план: network обязан быть none"));
                }
                index += 2;
            }
            "--cap-drop" => {
                if next(1)? != "ALL" {
                    return Err(not_verified("create-план: cap-drop обязан быть ALL"));
                }
                index += 2;
            }
            "--security-opt" => {
                if next(1)? != "no-new-privileges" {
                    return Err(not_verified(
                        "create-план: security-opt обязан быть no-new-privileges",
                    ));
                }
                index += 2;
            }
            "--pull" => {
                if next(1)? != "never" {
                    return Err(not_verified("create-план: pull обязан быть never"));
                }
                index += 2;
            }
            "--read-only" => {
                index += 1;
            }
            "--entrypoint" => {
                let value = next(1)?;
                if !is_safe_entrypoint(value) {
                    return Err(not_verified("create-план: недопустимый entrypoint"));
                }
                index += 2;
            }
            other if other.starts_with('-') => {
                // Любой global selector (-H/--host/--context/--url/--connection/...)
                // или неизвестный флаг до образа отклоняется. Workload-аргументы
                // начинаются только после pinned image.
                return Err(not_verified(format!(
                    "create-план: недопустимый/конфликтующий флаг до образа: {other}"
                )));
            }
            image => {
                if !is_pinned_image_arg(image) {
                    return Err(not_verified(
                        "create-план: образ после флагов должен быть pin @sha256:<64 hex>",
                    ));
                }
                index += 1;
                break;
            }
        }
    }
    for workload_arg in &argv[index..] {
        if workload_arg.is_empty() || workload_arg.contains('\0') {
            return Err(not_verified(
                "create-план: workload-аргумент пуст или содержит NUL",
            ));
        }
    }
    Ok(())
}

/// Строгая валидация плана перед сертифицированным исполнением: точный
/// executable, обязательный префикс global endpoint, соответствие
/// action/subcommand, container ID и отсутствие конфликтующих global
/// selector-флагов до образа. Workload-аргументы после образа не считаются
/// global flags runtime и не проверяются как селекторы.
pub fn validate_certified_plan(
    plan: &ActionPlan,
    runtime: RuntimeKind,
    endpoint: &str,
) -> Result<(), PortError> {
    let endpoint = validate_local_endpoint(endpoint)?;
    if plan.kind != runtime {
        return Err(not_verified(
            "runtime плана не совпадает с сертифицированным test runtime",
        ));
    }
    let executable = runtime.executable();
    if plan.argv.first().map(String::as_str) != Some(executable) {
        return Err(not_verified(
            "план должен начинаться точным executable runtime (docker|podman)",
        ));
    }
    let flag = match runtime {
        RuntimeKind::Docker => "-H",
        RuntimeKind::Podman => "--url",
    };
    if plan.argv.get(1).map(String::as_str) != Some(flag)
        || plan.argv.get(2).map(String::as_str) != Some(endpoint.as_str())
    {
        return Err(not_verified(
            "план обязан начинаться точным global endpoint prefix (-H/--url + pinned endpoint)",
        ));
    }
    let expected_subcommand = match plan.action {
        PlanAction::Create => "create",
        PlanAction::Start => "start",
        PlanAction::Stop => "stop",
        PlanAction::Remove => "rm",
        PlanAction::Inspect => "inspect",
        PlanAction::Probe => {
            return Err(not_verified(
                "сертифицированный executor не исполняет probe",
            ));
        }
    };
    if plan.argv.get(3).map(String::as_str) != Some(expected_subcommand) {
        return Err(not_verified("subcommand плана не соответствует action"));
    }
    match plan.action {
        PlanAction::Create => {
            if plan.container_id.is_some() {
                return Err(not_verified("create-план не должен содержать container_id"));
            }
            validate_create_tail(&plan.argv[4..])?;
        }
        PlanAction::Start | PlanAction::Stop | PlanAction::Remove => {
            let Some(container_id) = plan.container_id.as_deref() else {
                return Err(not_verified("lifecycle-план без container_id"));
            };
            if !is_safe_container_id(container_id) {
                return Err(not_verified("container_id плана небезопасен"));
            }
            if plan.argv.len() != 5 || plan.argv[4] != container_id {
                return Err(not_verified(
                    "lifecycle-план обязан быть [exe, endpoint-flag, endpoint, subcommand, container_id] без лишних аргументов",
                ));
            }
        }
        PlanAction::Inspect => {
            let Some(container_id) = plan.container_id.as_deref() else {
                return Err(not_verified("inspect-план без container_id"));
            };
            if !is_safe_container_id(container_id) {
                return Err(not_verified("container_id inspect-плана небезопасен"));
            }
            let expected = [
                plan.argv.get(3).map(String::as_str),
                plan.argv.get(4).map(String::as_str),
                plan.argv.get(5).map(String::as_str),
                plan.argv.get(6).map(String::as_str),
                plan.argv.get(7).map(String::as_str),
                plan.argv.get(8).map(String::as_str),
            ];
            if expected
                != [
                    Some("inspect"),
                    Some("--type"),
                    Some("container"),
                    Some("--format"),
                    Some(CONTAINER_INSPECT_FORMAT),
                    Some(container_id),
                ]
                || plan.argv.len() != 9
            {
                return Err(not_verified(
                    "inspect-план обязан быть [exe, flag, endpoint, inspect, --type, container, --format, format, id]",
                ));
            }
        }
        PlanAction::Probe => {
            return Err(not_verified(
                "сертифицированный executor не исполняет probe",
            ));
        }
    }
    Ok(())
}

/// Ограниченный исполнитель для disposable runtime-тестов: перед каждой
/// мутацией проверяет immutable plan (prefix/action/container) и identity
/// daemon по pinned local endpoint, затем исполняет ровно переданный argv.
/// Любое расхождение — `NOT_VERIFIED` до вызова мутирующей команды.
/// Остаточный TOCTOU: между `info` и мутирующим вызовом daemon на том же
/// endpoint может быть заменён/перезапущен; daemon-side fencing отсутствует.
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
                not_verified(format!(
                    "проверка daemon id не выполнена: {}",
                    error.message
                ))
            })?;
        if output.truncated {
            return Err(not_verified(
                "runtime info вывод усечён: daemon id не может быть подтверждён",
            ));
        }
        if output.status != 0 {
            return Err(not_verified(
                "runtime info недоступен: daemon не подтверждён для test mode",
            ));
        }
        let actual = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if actual != self.daemon_id {
            return Err(not_verified(
                "daemon id не совпадает с закреплённым в плане/ownership",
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

    fn runtime_execution_identity(&self) -> Option<RuntimeExecutionIdentity> {
        Some(RuntimeExecutionIdentity {
            runtime: self.runtime,
            endpoint: self.endpoint.clone(),
            daemon_id: self.daemon_id.clone(),
        })
    }

    async fn execute(&self, plan: &ActionPlan) -> Result<ActionOutcome, PortError> {
        validate_certified_plan(plan, self.runtime, &self.endpoint)?;
        self.verify_daemon().await?;
        let outcome = OperatorExecutor::new(self.runner.clone())
            .execute(plan)
            .await?;
        if plan.action == PlanAction::Create {
            let Some(id) = outcome.container_id.as_deref() else {
                return Err(not_verified(
                    "runtime не вернул full container ID при create",
                ));
            };
            if !is_full_container_id(id) {
                return Err(PortError::new(
                    ErrorCode::EngineError,
                    "runtime вернул не full container ID при create",
                ));
            }
        }
        Ok(outcome)
    }

    async fn inspect_owned(
        &self,
        plan: &ActionPlan,
        owner: &str,
        request_key: &str,
    ) -> Result<InspectedContainer, PortError> {
        validate_certified_plan(plan, self.runtime, &self.endpoint)?;
        self.verify_daemon().await?;
        OperatorExecutor::new(self.runner.clone())
            .inspect_owned(plan, owner, request_key)
            .await
    }
}

#[cfg(test)]
mod certified_tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    const TEST_CTR: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const TEST_CTR_2: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

    #[derive(Clone)]
    struct CertRunner {
        calls: Arc<Mutex<Vec<Vec<String>>>>,
        executables: Arc<Mutex<Vec<String>>>,
        info: Arc<Mutex<(i32, String, bool)>>,
        info_error: Arc<Mutex<bool>>,
    }

    impl CertRunner {
        fn new(status: i32, id: &str) -> Self {
            Self {
                calls: Arc::new(Mutex::new(Vec::new())),
                executables: Arc::new(Mutex::new(Vec::new())),
                info: Arc::new(Mutex::new((status, id.to_string(), false))),
                info_error: Arc::new(Mutex::new(false)),
            }
        }

        fn set_truncated(&self, truncated: bool) {
            self.info.lock().expect("info").2 = truncated;
        }

        fn set_error(&self, fail: bool) {
            *self.info_error.lock().expect("info_error") = fail;
        }
    }

    #[async_trait::async_trait]
    impl CommandRunner for CertRunner {
        async fn run(
            &self,
            executable: &std::path::Path,
            argv: &[OsString],
            _timeout: Duration,
            _max_bytes: usize,
        ) -> Result<CommandOutput, PortError> {
            let values: Vec<String> = argv
                .iter()
                .map(|value| value.to_string_lossy().into_owned())
                .collect();
            self.executables
                .lock()
                .expect("executables")
                .push(executable.to_string_lossy().into_owned());
            self.calls.lock().expect("calls").push(values.clone());
            if values.iter().any(|value| value == "info") {
                if *self.info_error.lock().expect("info_error") {
                    return Err(PortError::new(
                        ErrorCode::EngineError,
                        "recorder: info command failed before spawn",
                    ));
                }
                let (status, id, truncated) = self.info.lock().expect("info").clone();
                return Ok(CommandOutput {
                    status,
                    stdout: id.into_bytes(),
                    truncated,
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
                stdout: format!("{TEST_CTR}\n").into_bytes(),
                truncated: false,
            })
        }
    }

    fn pinned_image() -> String {
        format!("docker.io/library/alpine@sha256:{}", "a".repeat(64))
    }

    fn create_plan(kind: RuntimeKind, endpoint: &str, workload: &[&str]) -> ActionPlan {
        let flag = match kind {
            RuntimeKind::Docker => "-H",
            RuntimeKind::Podman => "--url",
        };
        let mut profile = ExecutionProfile::basic(pinned_image());
        profile.command = workload.iter().map(|value| value.to_string()).collect();
        let mut argv = sandbox_create_argv(kind, &profile, "n", "req");
        argv.insert(1, endpoint.to_string());
        argv.insert(1, flag.to_string());
        ActionPlan {
            kind,
            action: PlanAction::Create,
            argv,
            requires_approval: true,
            container_id: None,
            summary: "create".to_string(),
        }
    }

    fn lifecycle_plan(
        kind: RuntimeKind,
        endpoint: &str,
        action: PlanAction,
        container_id: &str,
    ) -> ActionPlan {
        let flag = match kind {
            RuntimeKind::Docker => "-H",
            RuntimeKind::Podman => "--url",
        };
        let sub = match action {
            PlanAction::Start => "start",
            PlanAction::Stop => "stop",
            PlanAction::Remove => "rm",
            _ => "create",
        };
        ActionPlan {
            kind,
            action,
            argv: vec![
                kind.executable().to_string(),
                flag.to_string(),
                endpoint.to_string(),
                sub.to_string(),
                container_id.to_string(),
            ],
            requires_approval: true,
            container_id: Some(container_id.to_string()),
            summary: "lifecycle".to_string(),
        }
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
            .execute(&create_plan(
                RuntimeKind::Docker,
                "unix:///var/run/docker.sock",
                &[],
            ))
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
            .execute(&create_plan(
                RuntimeKind::Docker,
                "unix:///var/run/docker.sock",
                &[],
            ))
            .await
            .expect("ok");
        assert_eq!(outcome.container_id.as_deref(), Some(TEST_CTR));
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
            .execute(&create_plan(
                RuntimeKind::Docker,
                "unix:///run/other.sock",
                &[],
            ))
            .await
            .expect_err("endpoint");
        assert_eq!(error.code, ErrorCode::NotVerified);
        let error = executor
            .execute(&create_plan(
                RuntimeKind::Podman,
                "unix:///run/podman/podman.sock",
                &[],
            ))
            .await
            .expect_err("kind");
        assert_eq!(error.code, ErrorCode::NotVerified);
        assert!(runner.calls.lock().expect("calls").is_empty());
    }

    #[tokio::test]
    async fn lifecycle_plan_validation_and_zero_mutation_on_tamper() {
        let endpoint = "unix:///var/run/docker.sock";
        let runner = CertRunner::new(0, "daemon-1");
        let executor = CertifiedRuntimeExecutor::new(
            runner.clone(),
            RuntimeKind::Docker,
            endpoint,
            "daemon-1",
        )
        .expect("executor");

        // Корректные start/stop/remove проходят план и identity.
        for action in [PlanAction::Start, PlanAction::Stop, PlanAction::Remove] {
            let plan = lifecycle_plan(RuntimeKind::Docker, endpoint, action, TEST_CTR);
            executor.execute(&plan).await.expect("valid lifecycle");
        }
        let valid_calls = runner.calls.lock().expect("calls").len();
        assert_eq!(valid_calls, 6, "3 × (info + mutation)");

        let base = create_plan(RuntimeKind::Docker, endpoint, &[]);
        let mut wrong_executable = base.clone();
        wrong_executable.argv[0] = "/bin/sh".to_string();
        let mut wrong_flag = base.clone();
        wrong_flag.argv[1] = "--url".to_string();
        let mut wrong_subcommand = base.clone();
        wrong_subcommand.action = PlanAction::Start;
        let mut selector_before_image = base.clone();
        let image_index = selector_before_image
            .argv
            .iter()
            .position(|token| token.contains("@sha256:"))
            .expect("image");
        selector_before_image.argv.splice(
            image_index..image_index,
            ["--host".to_string(), "tcp://evil:2375".to_string()],
        );
        let mut duplicate_endpoint = base.clone();
        let image_index = duplicate_endpoint
            .argv
            .iter()
            .position(|token| token.contains("@sha256:"))
            .expect("image");
        duplicate_endpoint.argv.splice(
            image_index..image_index,
            ["-H".to_string(), "unix:///run/other.sock".to_string()],
        );
        let mut unpinned = base.clone();
        let image_pos = unpinned
            .argv
            .iter()
            .position(|token| token.contains("@sha256:"))
            .expect("image");
        unpinned.argv[image_pos] = "alpine:latest".to_string();
        let mut create_with_id = base.clone();
        create_with_id.container_id = Some(TEST_CTR.to_string());
        let mut wrong_id =
            lifecycle_plan(RuntimeKind::Docker, endpoint, PlanAction::Start, TEST_CTR);
        wrong_id.argv[4] = TEST_CTR_2.to_string();
        let mut extra_arg =
            lifecycle_plan(RuntimeKind::Docker, endpoint, PlanAction::Stop, TEST_CTR);
        extra_arg.argv.push("--privileged".to_string());
        let mut probe = lifecycle_plan(RuntimeKind::Docker, endpoint, PlanAction::Start, TEST_CTR);
        probe.action = PlanAction::Probe;

        for bad in [
            wrong_executable,
            wrong_flag,
            wrong_subcommand,
            selector_before_image,
            duplicate_endpoint,
            unpinned,
            create_with_id,
            wrong_id,
            extra_arg,
            probe,
        ] {
            let error = executor.execute(&bad).await.expect_err("tampered plan");
            assert_eq!(error.code, ErrorCode::NotVerified, "{bad:?}");
        }
        assert_eq!(
            runner.calls.lock().expect("calls").len(),
            valid_calls,
            "ни один некорректный план не вызвал runtime"
        );
    }

    #[tokio::test]
    async fn workload_arguments_after_image_are_not_runtime_global_flags() {
        let endpoint = "unix:///var/run/docker.sock";
        let runner = CertRunner::new(0, "daemon-1");
        let executor = CertifiedRuntimeExecutor::new(
            runner.clone(),
            RuntimeKind::Docker,
            endpoint,
            "daemon-1",
        )
        .expect("executor");
        // Это аргументы контейнерной workload после pinned image, а не
        // глобальные селекторы runtime: план обязан быть принят.
        let plan = create_plan(
            RuntimeKind::Docker,
            endpoint,
            &["-H", "tcp://workload-arg", "--context", "evil"],
        );
        let outcome = executor
            .execute(&plan)
            .await
            .expect("workload plan accepted");
        assert_eq!(outcome.container_id.as_deref(), Some(TEST_CTR));
        let calls = runner.calls.lock().expect("calls");
        assert_eq!(calls.len(), 2, "info + create");
        assert!(calls[1].iter().any(|value| value == "tcp://workload-arg"));
    }

    #[test]
    fn endpoint_values_are_strict_and_unified_without_env_mutation() {
        assert_eq!(
            docker_endpoint_from_value(Some("unix:///run/user/1000/docker.sock"))
                .expect("docker env"),
            "unix:///run/user/1000/docker.sock"
        );
        assert_eq!(
            podman_endpoint_from_value(Some("/run/user/1000/podman/podman.sock"))
                .expect("podman env"),
            "unix:///run/user/1000/podman/podman.sock"
        );
        for invalid in [
            "",
            "unix://",
            "unix:///",
            "unix:///run//double.sock",
            "unix:///run/./x.sock",
            "unix:///run/../x.sock",
            "unix://relative.sock",
            "tcp://127.0.0.1:2375",
            "unix:///run/bad path.sock",
            "unix:///run/bad\u{0}sock",
            "ssh://host/socket",
        ] {
            assert!(validate_local_endpoint(invalid).is_err(), "{invalid}");
            assert!(
                docker_endpoint_from_value(Some(invalid)).is_err(),
                "{invalid}"
            );
            assert!(
                podman_endpoint_from_value(Some(invalid)).is_err(),
                "{invalid}"
            );
        }
        assert!(podman_endpoint_from_value(Some("npipe:////./pipe/docker_engine")).is_err());
        assert!(validate_local_endpoint("npipe:////./pipe/docker_engine").is_ok());
        assert_eq!(
            podman_endpoint_from_value(None).expect("default podman"),
            "unix:///run/podman/podman.sock"
        );
        #[cfg(not(windows))]
        assert_eq!(
            docker_endpoint_from_value(None).expect("default docker"),
            "unix:///var/run/docker.sock"
        );
    }

    #[cfg(unix)]
    #[test]
    fn mount_rejects_runtime_sockets_canonical_dirs_and_aliases() {
        use std::os::unix::fs::FileTypeExt;
        let base = std::env::temp_dir().join(format!(
            "harnessport-r8a-sock-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|value| value.as_nanos())
                .unwrap_or(0)
        ));
        let real = base.join("real");
        let other = base.join("other");
        std::fs::create_dir_all(&real).expect("real");
        std::fs::create_dir_all(&other).expect("other");
        let socket = real.join("docker.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind unix socket");
        assert!(
            std::fs::metadata(&socket)
                .expect("socket metadata")
                .file_type()
                .is_socket()
        );
        let _listener = listener;
        let symlink_socket = base.join("sock-alias");
        std::os::unix::fs::symlink(&socket, &symlink_socket).expect("symlink socket");
        let policy = MountPolicy {
            allowed_roots: vec![base.clone()],
        };
        let profile_with = |source: PathBuf| {
            let mut profile = ExecutionProfile::basic(pinned_image());
            profile.mounts.push(ProfileMount {
                source,
                target: PathBuf::from("/workspace"),
                read_only: true,
            });
            profile
        };
        // Явный socket как источник.
        assert_eq!(
            profile_with(socket.clone())
                .validate_with_runtime_sockets(&policy, std::slice::from_ref(&socket))
                .expect_err("socket")
                .code,
            ErrorCode::PermissionRequired
        );
        // Каталог, содержащий socket.
        assert_eq!(
            profile_with(real.clone())
                .validate_with_runtime_sockets(&policy, std::slice::from_ref(&socket))
                .expect_err("parent dir")
                .code,
            ErrorCode::PermissionRequired
        );
        // Канонический алиас настроенного socket (symlink -> socket) не обходит
        // запрет каталога, содержащего цель.
        assert_eq!(
            profile_with(real.clone())
                .validate_with_runtime_sockets(&policy, std::slice::from_ref(&symlink_socket))
                .expect_err("canonical alias parent")
                .code,
            ErrorCode::PermissionRequired
        );
        // Через промежуточный symlink на каталог с socket: канонический путь
        // всё равно пересекается с socket.
        let dir_alias = base.join("real-link");
        std::os::unix::fs::symlink(&real, &dir_alias).expect("symlink dir");
        assert_eq!(
            profile_with(dir_alias.join("docker.sock"))
                .validate_with_runtime_sockets(&policy, std::slice::from_ref(&socket))
                .expect_err("through symlink")
                .code,
            ErrorCode::PermissionRequired
        );
        // Обычный каталог рядом с socket разрешён.
        profile_with(other)
            .validate_with_runtime_sockets(&policy, &[socket])
            .expect("unrelated dir");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn verify_daemon_rejects_truncated_error_and_nonzero_exit_without_mutation() {
        let endpoint = "unix:///var/run/docker.sock";

        let truncated_runner = CertRunner::new(0, "daemon-1\n");
        truncated_runner.set_truncated(true);
        let truncated = CertifiedRuntimeExecutor::new(
            truncated_runner.clone(),
            RuntimeKind::Docker,
            endpoint,
            "daemon-1",
        )
        .expect("executor");
        let error = truncated
            .execute(&create_plan(RuntimeKind::Docker, endpoint, &[]))
            .await
            .expect_err("truncated output");
        assert_eq!(error.code, ErrorCode::NotVerified);
        assert!(error.message.contains("усечён"), "{error:?}");
        assert_eq!(
            *truncated_runner.calls.lock().expect("calls"),
            vec![vec![
                "-H".to_string(),
                endpoint.to_string(),
                "info".to_string(),
                "--format".to_string(),
                "{{.ID}}".to_string(),
            ]],
            "только info, без мутации"
        );

        let error_runner = CertRunner::new(0, "daemon-1");
        error_runner.set_error(true);
        let failing = CertifiedRuntimeExecutor::new(
            error_runner.clone(),
            RuntimeKind::Docker,
            endpoint,
            "daemon-1",
        )
        .expect("executor");
        let error = failing
            .execute(&create_plan(RuntimeKind::Docker, endpoint, &[]))
            .await
            .expect_err("runner error");
        assert_eq!(error.code, ErrorCode::NotVerified);
        assert_eq!(
            error_runner.calls.lock().expect("calls").len(),
            1,
            "только попытка info, без мутации"
        );

        let status_runner = CertRunner::new(1, "daemon-1");
        let nonzero = CertifiedRuntimeExecutor::new(
            status_runner.clone(),
            RuntimeKind::Docker,
            endpoint,
            "daemon-1",
        )
        .expect("executor");
        let error = nonzero
            .execute(&create_plan(RuntimeKind::Docker, endpoint, &[]))
            .await
            .expect_err("nonzero exit");
        assert_eq!(error.code, ErrorCode::NotVerified);
        assert_eq!(
            status_runner.calls.lock().expect("calls").len(),
            1,
            "только info, без мутации"
        );
    }

    #[tokio::test]
    async fn podman_fixture_path_uses_url_prefix_and_podman_executable_without_cli() {
        let endpoint = "unix:///run/user/1000/podman/podman.sock";
        let runner = CertRunner::new(0, "podman-daemon-1\n");
        let executor = CertifiedRuntimeExecutor::new(
            runner.clone(),
            RuntimeKind::Podman,
            endpoint,
            "podman-daemon-1",
        )
        .expect("podman fixture executor");
        assert_eq!(
            executor.runtime_execution_identity(),
            Some(RuntimeExecutionIdentity {
                runtime: RuntimeKind::Podman,
                endpoint: endpoint.to_string(),
                daemon_id: "podman-daemon-1".to_string(),
            })
        );

        let created = executor
            .execute(&create_plan(RuntimeKind::Podman, endpoint, &[]))
            .await
            .expect("podman create fixture");
        assert_eq!(created.container_id.as_deref(), Some(TEST_CTR));
        let stopped = executor
            .execute(&lifecycle_plan(
                RuntimeKind::Podman,
                endpoint,
                PlanAction::Stop,
                TEST_CTR,
            ))
            .await
            .expect("podman stop fixture");
        assert_eq!(stopped.container_id.as_deref(), Some(TEST_CTR));

        let calls = runner.calls.lock().expect("calls").clone();
        assert_eq!(calls.len(), 4, "info, create, info, stop: {calls:?}");
        for call in &calls {
            assert_eq!(
                call[0], "--url",
                "Podman обязан использовать --url: {call:?}"
            );
            assert_eq!(call[1], endpoint);
        }
        assert_eq!(calls[0][2], "info");
        assert_eq!(calls[1][2], "create");
        assert_eq!(calls[2][2], "info");
        assert_eq!(calls[3][2], "stop");
        assert_eq!(
            *runner.executables.lock().expect("executables"),
            vec!["podman"; 4],
            "фикстура вызывает только recorder, не реальный CLI"
        );

        let negative_runner = CertRunner::new(0, "podman-daemon-1");
        let negative = CertifiedRuntimeExecutor::new(
            negative_runner.clone(),
            RuntimeKind::Podman,
            endpoint,
            "podman-daemon-1",
        )
        .expect("podman executor");
        let mut wrong_flag = create_plan(RuntimeKind::Podman, endpoint, &[]);
        wrong_flag.argv[1] = "-H".to_string();
        let error = negative
            .execute(&wrong_flag)
            .await
            .expect_err("podman plan with docker -H");
        assert_eq!(error.code, ErrorCode::NotVerified);
        assert!(
            negative_runner.calls.lock().expect("calls").is_empty(),
            "ни одного вызова runtime, включая info"
        );
    }

    #[derive(Clone)]
    struct InspectRunner {
        calls: Arc<Mutex<Vec<Vec<String>>>>,
        info: Arc<Mutex<String>>,
        inspect_output: Arc<Mutex<String>>,
        create_output: Arc<Mutex<String>>,
    }

    impl InspectRunner {
        fn new(info: &str, inspect_output: &str, create_output: &str) -> Self {
            Self {
                calls: Arc::new(Mutex::new(Vec::new())),
                info: Arc::new(Mutex::new(info.to_string())),
                inspect_output: Arc::new(Mutex::new(inspect_output.to_string())),
                create_output: Arc::new(Mutex::new(create_output.to_string())),
            }
        }
    }

    #[async_trait::async_trait]
    impl CommandRunner for InspectRunner {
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
            let stdout = if values.iter().any(|value| value == "info") {
                self.info.lock().expect("info").clone()
            } else if values.iter().any(|value| value == "inspect") {
                self.inspect_output.lock().expect("inspect").clone()
            } else {
                self.create_output.lock().expect("create").clone()
            };
            Ok(CommandOutput {
                status: 0,
                stdout: stdout.into_bytes(),
                truncated: false,
            })
        }
    }

    #[test]
    fn execution_profile_entrypoint_is_validated_and_emitted_before_image() {
        let mut profile = ExecutionProfile::basic(pinned_image());
        profile.entrypoint = Some("/usr/bin/env".to_string());
        profile
            .validate_with_runtime_sockets(&MountPolicy::default(), &[])
            .expect("valid absolute entrypoint");
        let argv = sandbox_create_argv(RuntimeKind::Docker, &profile, "n", "req-entrypoint");
        let position = argv
            .iter()
            .position(|value| value == "--entrypoint")
            .expect("--entrypoint");
        assert_eq!(
            argv.get(position + 1).map(String::as_str),
            Some("/usr/bin/env")
        );
        let image = argv
            .iter()
            .position(|value| value.contains("@sha256:"))
            .expect("image");
        assert!(position < image, "entrypoint must precede image");
        for invalid in ["relative/bin", "/bin/true extra", "/bin/\u{0}true", ""] {
            let mut bad = ExecutionProfile::basic(pinned_image());
            bad.entrypoint = Some(invalid.to_string());
            assert_eq!(
                bad.validate_with_runtime_sockets(&MountPolicy::default(), &[])
                    .expect_err("bad entrypoint")
                    .code,
                ErrorCode::InvalidInput,
                "{invalid:?}"
            );
        }
        let mut too_long = ExecutionProfile::basic(pinned_image());
        too_long.entrypoint = Some(format!("/{}", "a".repeat(256)));
        assert_eq!(
            too_long
                .validate_with_runtime_sockets(&MountPolicy::default(), &[])
                .expect_err("too long entrypoint")
                .code,
            ErrorCode::InvalidInput
        );
    }

    #[tokio::test]
    async fn inspect_owned_requires_full_matching_id_and_owned_labels() {
        let endpoint = "unix:///var/run/docker.sock";
        let labels = r#"{"harnessport.owner":"core","harnessport.sandbox":"req-inspect"}"#;
        let good = format!("{TEST_CTR}|running|{labels}\n");
        let runner = InspectRunner::new("daemon-1\n", &good, &format!("{TEST_CTR}\n"));
        let operator = OperatorExecutor::new(runner.clone());
        let plan = container_inspect_plan(RuntimeKind::Docker, TEST_CTR);
        let inspected = operator
            .inspect_owned(&plan, "core", "req-inspect")
            .await
            .expect("matching owned inspect");
        assert_eq!(inspected.container_id, TEST_CTR);
        assert_eq!(inspected.state, "running");
        {
            let calls = runner.calls.lock().expect("calls");
            assert_eq!(calls.len(), 1, "one container-only inspect: {calls:?}");
            assert_eq!(
                calls[0],
                vec![
                    "inspect".to_string(),
                    "--type".to_string(),
                    "container".to_string(),
                    "--format".to_string(),
                    CONTAINER_INSPECT_FORMAT.to_string(),
                    TEST_CTR.to_string(),
                ],
                "raw inspect/env/mount data must not be requested"
            );
        }

        // Same owner/sandbox labels but a different full ID must be rejected.
        *runner.inspect_output.lock().expect("inspect") =
            format!("{TEST_CTR_2}|running|{labels}\n");
        let wrong_id = operator
            .inspect_owned(&plan, "core", "req-inspect")
            .await
            .expect_err("matching labels are not ownership proof");
        assert_eq!(wrong_id.code, ErrorCode::NotVerified);
        assert!(
            wrong_id.message.contains("full container ID"),
            "{wrong_id:?}"
        );

        for (output, reason) in [
            (
                format!(
                    "{TEST_CTR}|running|{{\"harnessport.owner\":\"other\",\"harnessport.sandbox\":\"req-inspect\"}}\n"
                ),
                "wrong owner",
            ),
            (
                format!(
                    "{TEST_CTR}|running|{{\"harnessport.owner\":\"core\",\"harnessport.sandbox\":\"req-other\"}}\n"
                ),
                "wrong request key",
            ),
            (format!("ctr1|running|{labels}\n"), "short id"),
            (format!("{TEST_CTR}|running|not-json\n"), "malformed labels"),
            (
                format!("{TEST_CTR}|running|{{\"harnessport.owner\":\"core\"}}\n"),
                "missing sandbox label",
            ),
        ] {
            *runner.inspect_output.lock().expect("inspect") = output;
            let error = operator
                .inspect_owned(&plan, "core", "req-inspect")
                .await
                .expect_err(reason);
            assert_eq!(error.code, ErrorCode::NotVerified, "{reason}: {error:?}");
        }

        // Certified path performs pinned-daemon check, then the same bounded
        // container-only inspect; mismatch cannot dispatch stop/remove.
        *runner.inspect_output.lock().expect("inspect") =
            format!("{TEST_CTR_2}|running|{labels}\n");
        let certified = CertifiedRuntimeExecutor::new(
            runner.clone(),
            RuntimeKind::Docker,
            endpoint,
            "daemon-1",
        )
        .expect("certified executor");
        let mut bound = container_inspect_plan(RuntimeKind::Docker, TEST_CTR);
        bound.argv.insert(1, endpoint.to_string());
        bound.argv.insert(1, "-H".to_string());
        let before = runner.calls.lock().expect("calls").len();
        let mismatch = certified
            .inspect_owned(&bound, "core", "req-inspect")
            .await
            .expect_err("certified mismatch");
        assert_eq!(mismatch.code, ErrorCode::NotVerified);
        let calls = runner.calls.lock().expect("calls");
        let new_calls = &calls[before..];
        assert_eq!(new_calls.len(), 2, "info + inspect only: {new_calls:?}");
        assert!(new_calls[0].iter().any(|value| value == "info"));
        assert!(new_calls[1].iter().any(|value| value == "inspect"));
        assert!(
            !new_calls
                .iter()
                .flatten()
                .any(|value| matches!(value.as_str(), "stop" | "rm" | "exec")),
            "no mutation/dispatch on inspect mismatch: {new_calls:?}"
        );
    }

    #[tokio::test]
    async fn certified_executor_requires_full_id_create_receipt() {
        let endpoint = "unix:///var/run/docker.sock";
        let runner = InspectRunner::new("daemon-1\n", "unused", "ctr1\n");
        let executor = CertifiedRuntimeExecutor::new(
            runner.clone(),
            RuntimeKind::Docker,
            endpoint,
            "daemon-1",
        )
        .expect("certified executor");
        let error = executor
            .execute(&create_plan(RuntimeKind::Docker, endpoint, &[]))
            .await
            .expect_err("short create id must be rejected");
        assert_eq!(error.code, ErrorCode::EngineError);
        let calls = runner.calls.lock().expect("calls");
        assert_eq!(calls.len(), 2, "info + create were attempted: {calls:?}");
    }
}
