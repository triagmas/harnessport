//! Типизированные ошибки протокола.
//!
//! Код ошибки — часть wire-контракта: адаптеры и Core обмениваются им, поэтому
//! строковые значения фиксированы и не меняются без новой версии API.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Унифицированные коды ошибок Core и Plugin IPC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    /// Движок не установлен в выбранном окружении.
    NotInstalled,
    /// Движок установлен, но требует входа.
    NotAuthenticated,
    /// Возможность не поддерживается адаптером.
    Unsupported,
    /// Версия несовместима с контрактом.
    IncompatibleVersion,
    /// Нативная сессия не найдена.
    SessionNotFound,
    /// Ресурс занят другим владельцем.
    Busy,
    /// Транспорт отключён.
    Disconnected,
    /// Нужен явный scoped grant.
    PermissionRequired,
    /// Ошибка внутри движка.
    EngineError,
    /// Запрошенный cursor старше доступной истории событий.
    CursorGap,
    /// Некорректный ввод клиента.
    InvalidInput,
    /// Ресурс не найден.
    NotFound,
    /// Конфликт состояния/идемпотентности.
    Conflict,
    /// Истёк deadline операции.
    Timeout,
    /// Возможность существует, но не подтверждена.
    NotVerified,
    /// Действие требует отдельного явного согласования владельца.
    ApprovalRequired,
    /// Удалённый peer не совпал с закреплённой identity.
    IdentityMismatch,
    /// Удалённый хост/транспорт недоступен.
    RemoteUnavailable,
    /// Durable журнал удалённого connector отсутствует или повреждён.
    JournalUnavailable,
    /// Удалённая операция не поддержана в R8b (например cancel).
    RemoteUnsupported,
}

/// Ошибка с машинным кодом и человекочитаемым сообщением.
#[derive(Debug, Clone, PartialEq, Eq, Error, Serialize, Deserialize, schemars::JsonSchema)]
#[error("{code:?}: {message}")]
pub struct PortError {
    /// Машинный код.
    pub code: ErrorCode,
    /// Пояснение без секретов и приватной истории.
    pub message: String,
}

impl PortError {
    /// Создаёт ошибку с кодом и сообщением.
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    /// Ошибка «возможность не поддержана».
    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Unsupported, message)
    }

    /// Ошибка «нужен grant».
    pub fn permission_required(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::PermissionRequired, message)
    }

    /// Некорректный ввод клиента.
    pub fn invalid_input(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidInput, message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_is_screaming_snake_case() {
        let json = serde_json::to_string(&ErrorCode::SessionNotFound).expect("сериализация");
        assert_eq!(json, "\"SESSION_NOT_FOUND\"");
    }
}
