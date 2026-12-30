//! Стабильная адресация окружений, установок движков и нативных сессий.
//!
//! Идентификатор сессии всегда собирается из трёх уровней:
//! `environment_id` + `installation_id` + `native_session_id`. Одинаковый
//! нативный id в двух окружениях — две разные сессии, поэтому ключ
//! идентичности строится length-prefixed, а не «склейкой через разделитель».

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use thiserror::Error;

/// Ошибки невалидных идентификаторов.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum IdentityError {
    /// Идентификатор пустой или состоит из пробелов.
    #[error("{field}: идентификатор не может быть пустым")]
    Empty {
        /// Имя поля, в котором обнаружена пустая строка.
        field: &'static str,
    },
}

/// Объявляет строковый идентификатор, который нельзя создать пустым.
macro_rules! non_empty_id {
    ($name:ident, $field:literal) => {
        impl $name {
            /// Создаёт идентификатор, отклоняя пустые строки и пробелы.
            pub fn new(value: impl Into<String>) -> Result<Self, IdentityError> {
                let value = value.into();
                if value.trim().is_empty() {
                    return Err(IdentityError::Empty { field: $field });
                }
                Ok(Self(value))
            }

            /// Строковое представление.
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(&self.0)
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(&self.0)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let value = String::deserialize(deserializer)?;
                Self::new(value).map_err(serde::de::Error::custom)
            }
        }

        impl schemars::JsonSchema for $name {
            fn schema_name() -> std::borrow::Cow<'static, str> {
                std::borrow::Cow::Borrowed(stringify!($name))
            }

            fn json_schema(_generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
                schemars::json_schema!({ "type": "string", "minLength": 1 })
            }
        }

        impl TryFrom<&str> for $name {
            type Error = IdentityError;

            fn try_from(value: &str) -> Result<Self, Self::Error> {
                Self::new(value)
            }
        }
    };
}

/// Идентификатор окружения (хост, WSL-дистрибутив или контейнер).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EnvironmentId(String);
non_empty_id!(EnvironmentId, "environment_id");

/// Хостовая ОС окружения.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
pub enum HostOs {
    /// Windows.
    #[serde(rename = "windows")]
    Windows,
    /// Linux (включая WSL-дистрибутивы).
    #[serde(rename = "linux")]
    Linux,
    /// macOS.
    #[serde(rename = "macos")]
    MacOs,
}

/// Тип окружения.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
pub enum EnvironmentKind {
    /// Обычный хост.
    #[serde(rename = "host")]
    Host,
    /// Дистрибутив WSL: Linux-окружение внутри Windows.
    #[serde(rename = "wsl_distro")]
    WslDistro,
    /// Локальный контейнер.
    #[serde(rename = "container")]
    Container,
    /// Удалённый хост R8b (additive; legacy discovery его не отдаёт).
    #[serde(rename = "remote_host")]
    RemoteHost,
}

/// Состояние окружения.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
pub enum EnvironmentState {
    /// Доступно.
    #[serde(rename = "online")]
    Online,
    /// Недоступно.
    #[serde(rename = "offline")]
    Offline,
    /// Ещё не проверялось.
    #[serde(rename = "unknown")]
    Unknown,
}

/// Описание окружения, найденного Environment Layer.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
pub struct EnvironmentDescriptor {
    /// Стабильный идентификатор окружения.
    pub id: EnvironmentId,
    /// Хостовая ОС.
    pub host_os: HostOs,
    /// Тип окружения.
    pub kind: EnvironmentKind,
    /// Адрес/способ подключения (например, `wsl://Ubuntu`).
    pub locator: String,
    /// Текущее состояние.
    pub state: EnvironmentState,
}

impl EnvironmentDescriptor {
    /// Проверяет непустой locator.
    pub fn validate(&self) -> Result<(), IdentityError> {
        if self.locator.trim().is_empty() {
            return Err(IdentityError::Empty { field: "locator" });
        }
        Ok(())
    }
}

/// Ссылка на конкретную установку движка в окружении.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
pub struct EngineInstallationRef {
    /// Окружение, в котором находится установка.
    pub environment_id: EnvironmentId,
    /// Идентификатор движка (`dsh`, `pi`, `opencode`, `codex`).
    pub engine_id: String,
    /// Идентификатор установки внутри окружения.
    pub installation_id: String,
}

impl EngineInstallationRef {
    /// Проверяет, что engine и installation заданы.
    pub fn validate(&self) -> Result<(), IdentityError> {
        if self.engine_id.trim().is_empty() {
            return Err(IdentityError::Empty { field: "engine_id" });
        }
        if self.installation_id.trim().is_empty() {
            return Err(IdentityError::Empty {
                field: "installation_id",
            });
        }
        Ok(())
    }
}

/// Ссылка на нативную сессию движка. Это не копия истории, а адрес источника.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
pub struct SessionRef {
    /// Установка движка, которой принадлежит сессия.
    pub installation: EngineInstallationRef,
    /// Нативный идентификатор сессии в движке.
    pub native_session_id: String,
    /// Проект движка, если он известен.
    pub project_id: Option<String>,
}

impl SessionRef {
    /// Проверяет все части адреса.
    pub fn validate(&self) -> Result<(), IdentityError> {
        self.installation.validate()?;
        if self.native_session_id.trim().is_empty() {
            return Err(IdentityError::Empty {
                field: "native_session_id",
            });
        }
        if matches!(self.project_id.as_deref(), Some(project) if project.trim().is_empty()) {
            return Err(IdentityError::Empty {
                field: "project_id",
            });
        }
        Ok(())
    }

    /// Однозначный length-prefixed ключ идентичности сессии.
    ///
    /// Формат: `len:value|len:value|...`, где `len` — длина в байтах. Такой
    /// ключ нельзя «сдвинуть» разделителями внутри значений, поэтому сессии
    /// из разных окружений не склеиваются.
    pub fn identity_key(&self) -> String {
        // Ключ — только стабильные поля. `project_id` может появиться позже
        // (обнаружен при чтении проекта) и не должен создавать новую сессию.
        let parts = [
            self.installation.environment_id.as_str(),
            self.installation.engine_id.as_str(),
            self.installation.installation_id.as_str(),
            self.native_session_id.as_str(),
        ];
        let mut key = String::new();
        for part in parts {
            key.push_str(&part.len().to_string());
            key.push(':');
            key.push_str(part);
            key.push('|');
        }
        key
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn length_prefix_keeps_key_unambiguous() {
        let make = |environment: &str, native: &str| SessionRef {
            installation: EngineInstallationRef {
                environment_id: EnvironmentId::new(environment).expect("id"),
                engine_id: "pi".to_string(),
                installation_id: "install".to_string(),
            },
            native_session_id: native.to_string(),
            project_id: None,
        };
        assert_ne!(
            make("a:bc", "d").identity_key(),
            make("a", "bc:d").identity_key()
        );
    }
}
