//! Типизированные версионированные события Core API (R1.5/B1).
//!
//! Событие всегда несёт `protocol_version`, область действия (среда,
//! установка, сессия, задача) и типизированную нагрузку. Текст истории
//! пользователя сюда не попадает: только метаданные и идентификаторы.

use crate::identity::{EnvironmentId, SessionRef};
use serde::{Deserialize, Serialize};

/// Версия схемы событий. Меняется только вместе с breaking-изменением payload.
pub const EVENT_PROTOCOL_VERSION: u32 = 1;

/// Типизированная нагрузка события.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventPayload {
    /// Задача создана/изменилась.
    Task {
        /// Идентификатор задачи.
        task_id: String,
        /// Состояние задачи.
        state: String,
    },
    /// Сессия обнаружена/подключена/отключена.
    Session {
        /// Адрес нативной сессии.
        session_ref: SessionRef,
        /// Состояние сессии.
        state: String,
    },
    /// Метаданные сообщения (без текста и содержимого истории).
    Message {
        /// Адрес нативной сессии.
        session_ref: SessionRef,
        /// Идентификатор сообщения в движке.
        message_id: String,
        /// Роль: `user`/`assistant`.
        role: String,
    },
    /// Наблюдаемый вызов инструмента.
    ToolCall {
        /// Инструмент.
        tool_id: String,
        /// Идентификатор вызова.
        call_id: String,
    },
    /// Результат наблюдаемого вызова инструмента.
    ToolResult {
        /// Инструмент.
        tool_id: String,
        /// Идентификатор вызова.
        call_id: String,
        /// Успешно ли.
        ok: bool,
    },
    /// Ответ на запрос подтверждения.
    Approval {
        /// Идентификатор запроса.
        approval_id: String,
        /// Решение.
        decision: String,
    },
    /// Вопрос от движка.
    Question {
        /// Идентификатор вопроса.
        question_id: String,
    },
    /// Ошибка, не раскрывающая секретов.
    Error {
        /// Машинный код.
        code: String,
        /// Пояснение.
        message: String,
    },
}

/// Версионированное событие с точной областью действия.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct EventEnvelope {
    /// Версия схемы событий.
    pub protocol_version: u32,
    /// Уникальный идентификатор события (dedupe).
    pub event_id: String,
    /// Поток, к которому относится событие.
    pub stream_id: String,
    /// Монотонный номер в потоке (он же cursor).
    pub sequence: u64,
    /// Время в RFC 3339 UTC.
    pub timestamp: String,
    /// Окружение, к которому относится событие.
    pub environment_id: EnvironmentId,
    /// Установка движка, если применимо.
    pub installation_id: Option<String>,
    /// Нативная сессия, если применимо.
    pub session_ref: Option<SessionRef>,
    /// Задача, если применимо.
    pub task_id: Option<String>,
    /// Типизированная нагрузка.
    pub payload: EventPayload,
}

impl EventEnvelope {
    /// Создаёт событие без номера и идентификатора: их выдаст журнал.
    pub fn new(environment_id: EnvironmentId, payload: EventPayload) -> Self {
        Self {
            protocol_version: EVENT_PROTOCOL_VERSION,
            event_id: String::new(),
            stream_id: String::new(),
            sequence: 0,
            timestamp: String::new(),
            environment_id,
            installation_id: None,
            session_ref: None,
            task_id: None,
            payload,
        }
    }

    /// Привязывает событие к установке движка.
    pub fn with_installation(mut self, installation_id: impl Into<String>) -> Self {
        self.installation_id = Some(installation_id.into());
        self
    }

    /// Привязывает событие к нативной сессии.
    pub fn with_session(mut self, session_ref: SessionRef) -> Self {
        self.installation_id = Some(session_ref.installation.installation_id.clone());
        self.environment_id = session_ref.installation.environment_id.clone();
        self.session_ref = Some(session_ref);
        self
    }

    /// Привязывает событие к задаче.
    pub fn with_task(mut self, task_id: impl Into<String>) -> Self {
        self.task_id = Some(task_id.into());
        self
    }
}
