//! Capabilities, каталог инструментов и scoped-описания grant (R1.2).
//!
//! Здесь только контракты: Core сообщает, что поддерживает адаптер, и какие
//! инструменты тот объявляет. Выдача прав пользователем и исполнение
//! инструментов — не в этом слое.

use crate::errors::PortError;
use crate::identity::{EngineInstallationRef, EnvironmentId, SessionRef};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Возможность конкретного адаптера/установки.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Capability {
    /// Имя, например `session.watch`.
    pub name: String,
    /// Поддерживается ли.
    pub supported: bool,
    /// Почему не поддерживается (без секретов).
    pub reason: Option<String>,
    /// Ограничения (лимиты, scope), если есть.
    pub limits: Option<Value>,
}

impl Capability {
    /// Поддержанная возможность.
    pub fn supported(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            supported: true,
            reason: None,
            limits: None,
        }
    }

    /// Неподдержанная возможность с причиной.
    pub fn unsupported(name: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            supported: false,
            reason: Some(reason.into()),
            limits: None,
        }
    }
}

/// Набор возможностей адаптера.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct CapabilitySet {
    capabilities: Vec<Capability>,
}

impl CapabilitySet {
    /// Пустой набор.
    pub fn new() -> Self {
        Self::default()
    }

    /// Проверяет, что возможность объявлена и поддержана.
    pub fn require(&self, name: &str) -> Result<(), PortError> {
        match self.capabilities.iter().find(|item| item.name == name) {
            None => Err(PortError::unsupported(format!(
                "возможность {name} не объявлена адаптером"
            ))),
            Some(item) if !item.supported => {
                Err(PortError::unsupported(item.reason.clone().unwrap_or_else(
                    || format!("возможность {name} не поддержана"),
                )))
            }
            Some(_) => Ok(()),
        }
    }

    /// Все объявленные возможности.
    pub fn iter(&self) -> impl Iterator<Item = &Capability> {
        self.capabilities.iter()
    }
}

impl From<Vec<Capability>> for CapabilitySet {
    fn from(capabilities: Vec<Capability>) -> Self {
        Self { capabilities }
    }
}

impl<const N: usize> From<[Capability; N]> for CapabilitySet {
    fn from(capabilities: [Capability; N]) -> Self {
        Self {
            capabilities: capabilities.into_iter().collect(),
        }
    }
}

/// Область действия запроса или grant.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ScopeRef {
    /// Окружение.
    pub environment_id: EnvironmentId,
    /// Движок установки: входит в идентичность, а не только имя установки.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_id: Option<String>,
    /// Необязательная конкретная установка движка.
    pub installation_id: Option<String>,
    /// Необязательная конкретная нативная сессия.
    pub session_ref: Option<SessionRef>,
    /// Необязательная конкретная задача.
    pub task_id: Option<String>,
}

impl ScopeRef {
    /// Проверяет согласованность scope с вложенным `SessionRef`.
    ///
    /// Внешние `environment_id`/`installation_id` не могут противоречить
    /// установке внутри сессии: иначе один grant покрывает чужую сессию.
    pub fn validate(&self) -> Result<(), PortError> {
        if let Some(session) = &self.session_ref {
            let installation = &session.installation;
            if installation.environment_id != self.environment_id {
                return Err(PortError::permission_required(
                    "scope.environment_id не совпадает с environment сессии",
                ));
            }
            if let Some(installation_id) = &self.installation_id {
                if installation_id != &installation.installation_id {
                    return Err(PortError::permission_required(
                        "scope.installation_id не совпадает с установкой сессии",
                    ));
                }
            }
            if let Some(engine_id) = &self.engine_id {
                if engine_id != &installation.engine_id {
                    return Err(PortError::permission_required(
                        "scope.engine_id не совпадает с движком сессии",
                    ));
                }
            } else if self.installation_id.is_some() {
                return Err(PortError::permission_required(
                    "installation-scoped scope обязан указывать engine_id",
                ));
            }
        }
        Ok(())
    }

    /// Является ли `other` подмножеством этого scope (по адресации).
    pub fn covers(&self, other: &ScopeRef) -> bool {
        // Несогласованный scope не покрывает ничего: fail-closed.
        if self.validate().is_err() || other.validate().is_err() {
            return false;
        }
        if self.environment_id != other.environment_id {
            return false;
        }
        // engine входит в идентичность установки: grant движка Pi не должен
        // покрывать инструмент dsh при совпадении installation_id.
        // Установка без движка — неоднозначная область: grant на install-1
        // покрыл бы и dsh, и pi. Fail-closed.
        if self.installation_id.is_some() && self.engine_id.is_none() {
            return false;
        }
        if other.installation_id.is_some() && other.engine_id.is_none() {
            return false;
        }
        if let Some(engine) = &self.engine_id {
            if Some(engine) != other.engine_id.as_ref() {
                return false;
            }
        }
        if let Some(installation) = &self.installation_id {
            if Some(installation) != other.installation_id.as_ref() {
                return false;
            }
        }
        if let Some(session) = &self.session_ref {
            match &other.session_ref {
                Some(other_session) if other_session.identity_key() == session.identity_key() => {}
                _ => return false,
            }
        }
        if let Some(task) = &self.task_id {
            if Some(task) != other.task_id.as_ref() {
                return false;
            }
        }
        true
    }
}

/// Инструмент, объявленный адаптером (только описание, не исполнение).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ToolDescriptor {
    /// Идентификатор инструмента.
    pub tool_id: String,
    /// Установка движка, которой принадлежит инструмент.
    pub owner_installation: EngineInstallationRef,
    /// Требуемое разрешение: `tool.observe` или `tool.provide`.
    pub capability: String,
    /// JSON-схема входа.
    pub input_schema: Value,
}

impl ToolDescriptor {
    /// Создаёт описание инструмента.
    pub fn new(
        tool_id: impl Into<String>,
        owner_installation: EngineInstallationRef,
        capability: impl Into<String>,
        input_schema: Value,
    ) -> Self {
        Self {
            tool_id: tool_id.into(),
            owner_installation,
            capability: capability.into(),
            input_schema,
        }
    }
}

/// Описание выданного разрешения на инструмент (schema, не исполнение).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ToolGrantDescriptor {
    /// Область действия grant.
    pub scope: ScopeRef,
    /// Инструмент.
    pub tool_id: String,
    /// Разрешение, например `tool.provide`.
    pub permission: String,
    /// Момент истечения в Unix-секундах.
    pub expires_at: u64,
}

/// Каталог инструментов, объявленных установками движков.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ToolCatalog {
    tools: Vec<ToolDescriptor>,
}

impl ToolCatalog {
    /// Пустой каталог.
    pub fn new() -> Self {
        Self::default()
    }

    /// Все инструменты каталога.
    pub fn iter(&self) -> impl Iterator<Item = &ToolDescriptor> {
        self.tools.iter()
    }

    /// Проверяет право на использование инструмента.
    ///
    /// Разрешение должно совпадать по `tool_id`, требовать именно
    /// `tool.provide` (наблюдение не даёт права предоставлять), попадать в
    /// query scope и не быть истёкшим.
    pub fn authorize(
        &self,
        tool_id: &str,
        requested: &ScopeRef,
        grants: &[ToolGrantDescriptor],
        now_unix: u64,
    ) -> Result<(), PortError> {
        // Полная идентичность установки: environment + engine + installation.
        // Без engine_id нельзя отличить dsh/install-1 от pi/install-1.
        let engine = requested
            .engine_id
            .clone()
            .or_else(|| {
                requested
                    .session_ref
                    .as_ref()
                    .map(|session| session.installation.engine_id.clone())
            })
            .ok_or_else(|| {
                PortError::permission_required(
                    "для tool grant нужен engine_id запрошенной установки",
                )
            })?;
        let installation_id = requested.installation_id.as_deref().ok_or_else(|| {
            PortError::permission_required(
                "для tool grant нужен installation_id запрошенной установки",
            )
        })?;

        // Ищем ровно владельца: при совпадающих tool_id у разных установок
        // первый попавшийся инструмент не должен подменять чужой.
        let tool = self
            .tools
            .iter()
            .find(|item| {
                item.tool_id == tool_id
                    && item.owner_installation.environment_id == requested.environment_id
                    && item.owner_installation.engine_id == engine
                    && item.owner_installation.installation_id == installation_id
            })
            .ok_or_else(|| {
                PortError::permission_required("инструмент принадлежит другой установке движка")
            })?;

        let required = tool.capability.as_str();
        let allowed = grants.iter().any(|grant| {
            grant.tool_id == tool.tool_id
                && grant.permission == required
                && grant.expires_at > now_unix
                && grant.scope.covers(requested)
        });

        if allowed {
            Ok(())
        } else {
            Err(PortError::permission_required(format!(
                "для {tool_id} нужен grant {required} в этом scope"
            )))
        }
    }
}

impl ToolCatalog {
    /// Проверяет, что инструмент принадлежит указанной установке движка.
    ///
    /// Так Core не даст выдать grant на tool чужой установки: адресация
    /// инструмента и установки должна совпадать.
    pub fn validate_owner(
        &self,
        tool_id: &str,
        installation: &EngineInstallationRef,
    ) -> Result<(), PortError> {
        let tool = self
            .tools
            .iter()
            .find(|item| item.tool_id == tool_id)
            .ok_or_else(|| {
                PortError::new(
                    crate::errors::ErrorCode::EngineError,
                    "инструмент не объявлен",
                )
            })?;
        if &tool.owner_installation != installation {
            return Err(PortError::permission_required(
                "инструмент принадлежит другой установке движка",
            ));
        }
        Ok(())
    }
}

impl From<Vec<ToolDescriptor>> for ToolCatalog {
    fn from(tools: Vec<ToolDescriptor>) -> Self {
        Self { tools }
    }
}

impl<const N: usize> From<[ToolDescriptor; N]> for ToolCatalog {
    fn from(tools: [ToolDescriptor; N]) -> Self {
        Self {
            tools: tools.into_iter().collect(),
        }
    }
}
