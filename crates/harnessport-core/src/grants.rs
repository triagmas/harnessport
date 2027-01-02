//! Default-deny политика прав (R1.3).
//!
//! Grant выдаётся только явно и адресуется окружением, при необходимости —
//! установкой, сессией и задачей. Ничего не разрешено «по умолчанию», и grant
//! на одно разрешение не даёт другого (`tool.observe` ≠ `tool.provide`).

use harnessport_protocol::errors::{ErrorCode, PortError};
use harnessport_protocol::identity::{EnvironmentId, SessionRef};
use serde::{Deserialize, Serialize};
use std::time::SystemTime;

/// Область действия grant.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GrantScope {
    /// Окружение, в котором действует grant.
    pub environment_id: EnvironmentId,
    /// Конкретная установка движка, если grant сужен.
    pub installation_id: Option<String>,
    /// Конкретный движок: engine входит в идентичность установки.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_id: Option<String>,
    /// Конкретная нативная сессия, если grant сужен.
    pub session_ref: Option<SessionRef>,
    /// Конкретная задача, если grant сужен.
    pub task_id: Option<String>,
}

impl GrantScope {
    /// Проверяет согласованность вложенного SessionRef с полями scope.
    pub fn validate(&self) -> Result<(), PortError> {
        // installation и engine — пара: installation без engine неоднозначен
        // между движками с одинаковым installation_id.
        if self.installation_id.is_some() != self.engine_id.is_some() {
            return Err(PortError::new(
                ErrorCode::PermissionRequired,
                "grant scope обязан указывать installation_id и engine_id вместе",
            ));
        }
        if let Some(session) = &self.session_ref {
            let installation = &session.installation;
            if installation.environment_id != self.environment_id {
                return Err(PortError::new(
                    ErrorCode::PermissionRequired,
                    "grant.environment_id не совпадает с environment сессии",
                ));
            }
            if let Some(installation_id) = &self.installation_id {
                if installation_id != &installation.installation_id {
                    return Err(PortError::new(
                        ErrorCode::PermissionRequired,
                        "grant.installation_id не совпадает с установкой сессии",
                    ));
                }
            }
            if let Some(engine_id) = &self.engine_id {
                if engine_id != &installation.engine_id {
                    return Err(PortError::new(
                        ErrorCode::PermissionRequired,
                        "grant.engine_id не совпадает с движком сессии",
                    ));
                }
            } else if self.installation_id.is_some() {
                return Err(PortError::new(
                    ErrorCode::PermissionRequired,
                    "installation-scoped grant обязан указывать engine_id",
                ));
            }
        }
        Ok(())
    }

    /// Покрывает ли grant указанный запрос.
    ///
    /// Чем уже grant, тем меньше запросов он покрывает: запрос без сессии не
    /// попадает под grant, выданный на конкретную сессию.
    pub fn covers(&self, requested: &GrantScope) -> bool {
        if self.validate().is_err() || requested.validate().is_err() {
            return false;
        }
        if self.environment_id != requested.environment_id {
            return false;
        }
        // installation-scoped grant без engine неоднозначен (dsh и pi с одним
        // installation_id) — не покрывает ничего.
        if self.installation_id.is_some() && self.engine_id.is_none() {
            return false;
        }
        if requested.installation_id.is_some() && requested.engine_id.is_none() {
            return false;
        }
        if let Some(engine) = &self.engine_id {
            if Some(engine) != requested.engine_id.as_ref() {
                return false;
            }
        }
        if let Some(installation) = &self.installation_id {
            if Some(installation) != requested.installation_id.as_ref() {
                return false;
            }
        }
        if let Some(session) = &self.session_ref {
            // Сравнение по стабильному ключу: project_id — метаданные и может
            // появиться позже, не превращая сессию в другую.
            match &requested.session_ref {
                Some(requested_session)
                    if requested_session.identity_key() == session.identity_key() => {}
                _ => return false,
            }
        }
        if let Some(task) = &self.task_id {
            if Some(task) != requested.task_id.as_ref() {
                return false;
            }
        }
        true
    }
}

/// Выданное разрешение.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Grant {
    /// Идентификатор grant.
    pub id: String,
    /// Разрешение, например `session.send` или `tool.provide`.
    pub permission: String,
    /// Область действия.
    pub scope: GrantScope,
    /// Момент истечения.
    pub expires_at: SystemTime,
}

/// Хранилище grant-ов в памяти.
#[derive(Debug, Clone, Default)]
pub struct GrantStore {
    grants: Vec<Grant>,
}

impl GrantStore {
    /// Пустое хранилище: всё запрещено.
    pub fn new() -> Self {
        Self::default()
    }

    /// Все выданные разрешения.
    pub fn iter(&self) -> impl Iterator<Item = &Grant> {
        self.grants.iter()
    }

    /// Самое раннее истечение действующего покрывающего grant-а.
    pub fn expiry_for(
        &self,
        permission: &str,
        requested: &GrantScope,
        now: SystemTime,
    ) -> Option<SystemTime> {
        self.grants
            .iter()
            .filter(|grant| {
                grant.permission == permission
                    && grant.expires_at > now
                    && grant.scope.covers(requested)
            })
            .map(|grant| grant.expires_at)
            .min()
    }

    /// Разрешено ли действие: точное разрешение, покрывающий scope, не истёк.
    pub fn allows(&self, permission: &str, requested: &GrantScope, now: SystemTime) -> bool {
        self.grants.iter().any(|grant| {
            grant.permission == permission
                && grant.expires_at > now
                && grant.scope.covers(requested)
        })
    }

    /// Test-only: expires every granted permission without changing config
    /// generation, so tests can deterministically exercise expiry during an
    /// awaited remote call instead of sleeping on wall-clock TTLs.
    #[cfg(test)]
    pub(crate) fn expire_all_for_test(&mut self) {
        for grant in &mut self.grants {
            grant.expires_at = SystemTime::UNIX_EPOCH;
        }
    }
}

impl From<Vec<Grant>> for GrantStore {
    fn from(grants: Vec<Grant>) -> Self {
        Self { grants }
    }
}

impl<const N: usize> From<[Grant; N]> for GrantStore {
    fn from(grants: [Grant; N]) -> Self {
        Self {
            grants: grants.into_iter().collect(),
        }
    }
}
