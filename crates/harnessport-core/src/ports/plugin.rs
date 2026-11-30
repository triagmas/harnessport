//! Порт адаптера движка (R1.4).
//!
//! Core не знает, как устроен движок: он вызывает один и тот же набор методов.
//! Реализации — отдельные процессы через IPC (`ProcessAdapter`) или
//! встроенные mock-адаптеры для тестов.

use harnessport_protocol::capability::Capability;
use harnessport_protocol::errors::PortError;
use harnessport_protocol::identity::{EnvironmentId, SessionRef};
use serde_json::Value;

/// Минимальный порт Engine Adapter для R1.
///
/// `async fn` в трейте не объекто-безопасен, но Core работает с конкретными
/// реализациями, а не с `dyn PluginPort`, поэтому этого достаточно.
#[allow(async_fn_in_trait)]
pub trait PluginPort: Send {
    /// Найти установки и вернуть их возможности.
    async fn detect(&mut self, environment_id: EnvironmentId)
    -> Result<Vec<Capability>, PortError>;

    /// Список сессий (только метаданные, без истории).
    async fn list_sessions(&mut self, environment_id: EnvironmentId) -> Result<Value, PortError>;

    /// Чтение истории по ссылке на нативную сессию.
    async fn get_history(&mut self, session: SessionRef) -> Result<Value, PortError>;

    /// Отправка сообщения в строго заданную сессию.
    async fn send_message(
        &mut self,
        session: SessionRef,
        text: String,
        request_id: String,
    ) -> Result<Value, PortError>;

    /// Завершение процесса адаптера.
    async fn shutdown(&mut self);
}
