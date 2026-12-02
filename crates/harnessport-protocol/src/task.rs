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
