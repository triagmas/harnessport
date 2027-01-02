//! Versioned Plugin SDK IPC: манифест, конверты JSON-RPC и лимиты кадров (R1.4).
//!
//! Контракт намеренно узкий: новый JSON-RPC построчный протокол, `sdkApi="1"`.
//! Пока это экспериментальный SDK: стабильным он станет после проверок R3/R4.

use crate::errors::{ErrorCode, PortError};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Максимальный размер одного кадра IPC — 1 МиБ.
pub const MAX_FRAME_BYTES: usize = 1_048_576;

/// Версия SDK-контракта, которую объявляет этот Core.
pub const SDK_API_VERSION: &str = "1";

/// Разрешённые имена permissions. Всё остальное манифест объявлять не может.
pub const KNOWN_PERMISSIONS: [&str; 8] = [
    "session.read",
    "session.send",
    "session.watch",
    "history.read",
    "tool.observe",
    "tool.provide",
    "task.control",
    "events.subscribe",
];

/// Тип плагина.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum PluginKind {
    /// Адаптер движка.
    EngineAdapter,
    /// Провайдер контейнерного рантайма.
    RuntimeProvider,
}

/// Область запроса: без неё плагин не понимает, к чему относится вызов.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RequestScope {
    /// Окружение, в котором выполняется вызов.
    pub environment_id: crate::identity::EnvironmentId,
    /// Установка движка, если применимо.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installation_id: Option<String>,
    /// Нативная сессия, если применимо.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_ref: Option<crate::identity::SessionRef>,
    /// Задача, если применимо.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// Идентификатор запроса для идемпотентности.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

impl RequestScope {
    /// Область для конкретной нативной сессии.
    pub fn for_session(session: &crate::identity::SessionRef) -> Self {
        Self {
            environment_id: session.installation.environment_id.clone(),
            installation_id: Some(session.installation.installation_id.clone()),
            session_ref: Some(session.clone()),
            task_id: None,
            request_id: None,
        }
    }

    /// Дополняет область идентификатором запроса.
    pub fn with_request_id(mut self, request_id: impl Into<String>) -> Self {
        self.request_id = Some(request_id.into());
        self
    }
}

/// Манифест плагина.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct PluginManifest {
    /// Идентификатор плагина (`harnessport-pi`).
    pub id: String,
    /// Тип плагина.
    pub kind: PluginKind,
    /// Версия плагина.
    pub version: String,
    /// Версия SDK-контракта.
    pub sdk_api: String,
    /// Движок, который обслуживает адаптер.
    #[serde(default)]
    pub engine: Option<String>,
    /// Команда запуска (отдельные argv, без shell).
    #[serde(default)]
    pub entry: Vec<String>,
    /// Запрошенные разрешения.
    #[serde(default)]
    pub permissions: Vec<String>,
}

impl PluginManifest {
    /// Проверяет версию SDK, обязательные поля и известность permissions.
    pub fn validate(&self) -> Result<(), PortError> {
        if self.sdk_api != SDK_API_VERSION {
            return Err(PortError::new(
                ErrorCode::IncompatibleVersion,
                format!(
                    "плагин {} объявляет sdkApi={}, Core поддерживает {}",
                    self.id, self.sdk_api, SDK_API_VERSION
                ),
            ));
        }
        if self.id.trim().is_empty() || self.version.trim().is_empty() {
            return Err(PortError::new(
                ErrorCode::EngineError,
                "манифест: пустой id или version",
            ));
        }
        if self.entry.is_empty() {
            return Err(PortError::new(
                ErrorCode::EngineError,
                "манифест: пустой entry (нужна команда запуска)",
            ));
        }
        // Engine Adapter обязан назвать движок: иначе fence по manifest.engine
        // не работает и адаптер примет SessionRef чужого движка.
        if matches!(self.kind, PluginKind::EngineAdapter)
            && self
                .engine
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
        {
            return Err(PortError::new(
                ErrorCode::EngineError,
                "манифест: EngineAdapter обязан указать непустой engine",
            ));
        }
        // Неизвестное разрешение нельзя «проигнорировать»: это либо опечатка,
        // либо попытка получить больше, чем Core умеет проверять.
        for permission in &self.permissions {
            if !KNOWN_PERMISSIONS.contains(&permission.as_str()) {
                return Err(PortError::new(
                    ErrorCode::Unsupported,
                    format!("манифест: неизвестное разрешение {permission}"),
                ));
            }
        }
        Ok(())
    }
}

/// Запрос к плагину.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Request {
    /// Всегда `2.0`.
    pub jsonrpc: String,
    /// Идентификатор запроса (корреляция ответа).
    pub id: u64,
    /// Метод, например `initialize` или `listSessions`.
    pub method: String,
    /// Область вызова.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<RequestScope>,
    /// Параметры метода.
    #[serde(default)]
    pub params: Value,
}

impl Request {
    /// Создаёт запрос JSON-RPC.
    pub fn new(id: u64, method: impl Into<String>, params: Value) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            id,
            method: method.into(),
            scope: None,
            params,
        }
    }

    /// Привязывает запрос к области (среда/установка/сессия/задача).
    pub fn with_scope(mut self, scope: RequestScope) -> Self {
        self.scope = Some(scope);
        self
    }

    /// Сериализует запрос в одну строку без перевода строки внутри.
    pub fn to_line(&self) -> Result<String, PortError> {
        let mut line = serde_json::to_string(self)
            .map_err(|error| PortError::new(ErrorCode::EngineError, error.to_string()))?;
        if line.len() > MAX_FRAME_BYTES {
            return Err(PortError::new(
                ErrorCode::EngineError,
                format!("кадр {} больше лимита {MAX_FRAME_BYTES}", line.len()),
            ));
        }
        line.push('\n');
        Ok(line)
    }
}

/// Ответ плагина.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Response {
    /// Всегда `2.0`.
    pub jsonrpc: String,
    /// Идентификатор исходного запроса.
    pub id: u64,
    /// Результат, если ошибки нет.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    /// Ошибка, если результата нет.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<WireError>,
}

/// Ошибка на проводе (код + сообщение, без приватных данных).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct WireError {
    /// Машинный код из [`ErrorCode`].
    pub code: ErrorCode,
    /// Пояснение.
    pub message: String,
}

/// Разбирает строку ответа, отклоняя превышение лимита, не-JSON и чужую версию.
pub fn parse_response(line: &str) -> Result<Response, PortError> {
    if line.len() > MAX_FRAME_BYTES {
        return Err(PortError::new(
            ErrorCode::EngineError,
            format!("кадр {} больше лимита {MAX_FRAME_BYTES}", line.len()),
        ));
    }
    let trimmed = line.trim_end_matches(['\n', '\r']);
    if trimmed.is_empty() {
        return Err(PortError::new(
            ErrorCode::Disconnected,
            "плагин закрыл поток без ответа",
        ));
    }
    let response: Response = serde_json::from_str(trimmed).map_err(|error| {
        PortError::new(ErrorCode::EngineError, format!("malformed JSON: {error}"))
    })?;
    if response.jsonrpc != "2.0" {
        return Err(PortError::new(
            ErrorCode::IncompatibleVersion,
            format!("ответ плагина в JSON-RPC {}, ожидали 2.0", response.jsonrpc),
        ));
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_frame_over_limit() {
        let oversized = "x".repeat(MAX_FRAME_BYTES + 1);
        let error = parse_response(&oversized).expect_err("превышение лимита");
        assert_eq!(error.code, ErrorCode::EngineError);
        assert!(error.message.contains("лимита"));
    }

    #[test]
    fn rejects_malformed_json() {
        let error = parse_response("{not json").expect_err("битый JSON");
        assert_eq!(error.code, ErrorCode::EngineError);
        assert!(error.message.starts_with("malformed JSON"));
    }

    #[test]
    fn rejects_bounded_nested_json_as_typed_error_without_panic() {
        // Синтетический ограниченный payload: глубина выше recursion limit
        // serde_json, но длина кадра близка к минимуму. Парсер обязан вернуть
        // typed error, а не панику/переполнение стека.
        let nested = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}0{}}}",
            "[".repeat(200),
            "]".repeat(200)
        );
        assert!(nested.len() < MAX_FRAME_BYTES);
        let error = parse_response(&nested).expect_err("глубокая вложенность");
        assert_eq!(error.code, ErrorCode::EngineError);
        assert!(
            error.message.contains("JSON") || error.message.contains("recursion"),
            "{}",
            error.message
        );
    }

    #[test]
    fn incompatible_sdk_version_is_typed() {
        let manifest = PluginManifest {
            id: "harnessport-mock".to_string(),
            kind: PluginKind::EngineAdapter,
            version: "0.1.0".to_string(),
            sdk_api: "999".to_string(),
            engine: Some("mock".to_string()),
            entry: vec!["node".to_string(), "adapter.mjs".to_string()],
            permissions: vec![],
        };
        let error = manifest.validate().expect_err("версия 999 несовместима");
        assert_eq!(error.code, ErrorCode::IncompatibleVersion);
    }

    #[test]
    fn empty_entry_is_rejected() {
        let mut manifest = PluginManifest {
            id: "harnessport-node-mock".to_string(),
            kind: PluginKind::EngineAdapter,
            version: "0.1.0".to_string(),
            sdk_api: SDK_API_VERSION.to_string(),
            engine: Some("node-mock".to_string()),
            entry: Vec::new(),
            permissions: vec![],
        };
        let error = manifest.validate().expect_err("пустой entry");
        assert_eq!(error.code, ErrorCode::EngineError);
        manifest.entry = vec!["node".to_string()];
        manifest.validate().expect("непустой entry");
    }

    #[test]
    fn unknown_permission_is_rejected() {
        let manifest = PluginManifest {
            id: "harnessport-mock".to_string(),
            kind: PluginKind::EngineAdapter,
            version: "0.1.0".to_string(),
            sdk_api: SDK_API_VERSION.to_string(),
            engine: Some("mock".to_string()),
            entry: vec!["node".to_string(), "adapter.mjs".to_string()],
            permissions: vec!["session.read".to_string(), "root.everything".to_string()],
        };
        let error = manifest.validate().expect_err("неизвестное разрешение");
        assert_eq!(error.code, ErrorCode::Unsupported);
        assert!(error.message.contains("root.everything"));
    }

    #[test]
    fn response_with_foreign_jsonrpc_version_is_rejected() {
        let error =
            parse_response(r#"{"jsonrpc":"1.0","id":1,"result":{}}"#).expect_err("чужая версия");
        assert_eq!(error.code, ErrorCode::IncompatibleVersion);
    }

    #[test]
    fn scoped_request_serializes_scope() {
        let session = crate::identity::SessionRef {
            installation: crate::identity::EngineInstallationRef {
                environment_id: crate::identity::EnvironmentId::new("env-a").expect("id"),
                engine_id: "mock".to_string(),
                installation_id: "install-1".to_string(),
            },
            native_session_id: "native-1".to_string(),
            project_id: None,
        };
        let line = Request::new(1, "sendMessage", Value::Null)
            .with_scope(RequestScope::for_session(&session).with_request_id("req-1"))
            .to_line()
            .expect("сериализация");
        assert!(line.contains(r#""scope""#), "{line}");
        assert!(line.contains(r#""environment_id":"env-a""#), "{line}");
        assert!(line.contains(r#""request_id":"req-1""#), "{line}");
    }
}
