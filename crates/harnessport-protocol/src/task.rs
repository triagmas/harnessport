//! Task как один пользовательский запрос на выполнение работы (R1.2).
//!
//! Task — не Session и не один ответ модели: внутри Task может быть много
//! шагов и tool calls. `request_id` нужен для корреляции и идемпотентности.

use crate::identity::SessionRef;
use serde::{Deserialize, Serialize};

/// Ссылка на задачу: один адресованный агенту запрос.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
pub struct TaskRef {
    /// Идентификатор задачи.
    pub task_id: String,
    /// Идентификатор запроса для корреляции и защиты от повторов.
    pub request_id: String,
    /// Нативная сессия, в которой выполняется задача.
    pub session_ref: SessionRef,
}

impl TaskRef {
    /// Создаёт ссылку на задачу.
    pub fn new(
        task_id: impl Into<String>,
        request_id: impl Into<String>,
        session_ref: SessionRef,
    ) -> Self {
        Self {
            task_id: task_id.into(),
            request_id: request_id.into(),
            session_ref,
        }
    }
}

/// Состояние Task в R7 API. Строка, а не enum: старые клиенты должны
/// переживать добавление состояний без смены wire-схемы.
pub const TASK_ACCEPTED: &str = "accepted";
/// Запрос отправлен/выполняется.
pub const TASK_WORKING: &str = "working";
/// Ожидает внешнего решения (approval/question).
pub const TASK_WAITING: &str = "waiting";
/// Успешно завершён.
pub const TASK_COMPLETED: &str = "completed";
/// Ошибка движка/адаптера.
pub const TASK_FAILED: &str = "failed";
/// Отменён до отправки.
pub const TASK_CANCELED: &str = "canceled";
/// Исход неизвестен после disconnect/таймаута; не выдаётся за успех.
pub const TASK_UNKNOWN: &str = "unknown";
/// Связь с адаптером потеряна.
pub const TASK_DISCONNECTED: &str = "disconnected";

/// Устойчивая запись R7 Task: адрес, состояние, результат и ошибка.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct TaskRecord {
    /// Адрес задачи (включая полный SessionRef и requestId).
    pub task: TaskRef,
    /// Одно из состояний `TASK_*`.
    pub state: String,
    /// Ограниченный структурированный результат, если он доказан.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    /// Машинный код ошибки, без секретов.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    /// Безопасное пояснение ошибки.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    /// Был ли запрошен cancel.
    #[serde(default)]
    pub cancel_requested: bool,
    /// Время создания (RFC 3339 UTC).
    pub created_at: String,
    /// Время последнего изменения (RFC 3339 UTC).
    pub updated_at: String,
}
