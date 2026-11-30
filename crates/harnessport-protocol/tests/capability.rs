//! Контракты capabilities, каталога инструментов и типизированных ошибок (R1.2).
//!
//! Главный инвариант: `tool.observe` и `tool.provide` — разные разрешения,
//! а `tool.provide` без явного grant отклоняется `PERMISSION_REQUIRED`.

use harnessport_protocol::capability::{
    Capability, CapabilitySet, ToolCatalog, ToolDescriptor, ToolGrantDescriptor,
};
use harnessport_protocol::errors::{ErrorCode, PortError};
use harnessport_protocol::identity::{EngineInstallationRef, EnvironmentId, SessionRef};
use harnessport_protocol::task::TaskRef;
use serde_json::json;

fn installation(environment: &str) -> EngineInstallationRef {
    EngineInstallationRef {
        environment_id: EnvironmentId::new(environment).expect("id окружения"),
        engine_id: "pi".to_string(),
        installation_id: "install-1".to_string(),
    }
}

fn scope(environment: &str) -> harnessport_protocol::capability::ScopeRef {
    harnessport_protocol::capability::ScopeRef {
        environment_id: EnvironmentId::new(environment).expect("id окружения"),
        // Для tool grant нужна полная идентичность: engine + installation.
        engine_id: Some("pi".to_string()),
        installation_id: Some("install-1".to_string()),
        session_ref: None,
        task_id: None,
    }
}

#[test]
fn unsupported_capability_returns_unsupported() {
    let capabilities = CapabilitySet::from([
        Capability::supported("session.watch"),
        Capability::unsupported("session.send", "adapter работает только на чтение"),
    ]);
    capabilities.require("session.watch").expect("поддержано");

    let error = capabilities
        .require("session.send")
        .expect_err("запись не поддержана");
    assert_eq!(error.code, ErrorCode::Unsupported);
    assert!(
        error.message.contains("только на чтение"),
        "{}",
        error.message
    );
}

#[test]
fn unknown_capability_is_unsupported() {
    let capabilities = CapabilitySet::from([Capability::supported("session.watch")]);
    let error = capabilities
        .require("approval.respond")
        .expect_err("не объявлено");
    assert_eq!(error.code, ErrorCode::Unsupported);
}

#[test]
fn tool_provide_without_grant_is_denied() {
    let catalog = ToolCatalog::from([ToolDescriptor::new(
        "tool-1",
        installation("env-a"),
        "tool.provide",
        json!({ "type": "object" }),
    )]);

    let error = catalog
        .authorize("tool-1", &scope("env-a"), &[], 1_000)
        .expect_err("без grant нельзя");
    assert_eq!(error.code, ErrorCode::PermissionRequired);
}

#[test]
fn tool_observe_is_not_tool_provide() {
    let catalog = ToolCatalog::from([ToolDescriptor::new(
        "tool-1",
        installation("env-a"),
        "tool.provide",
        json!({}),
    )]);
    // Grant на наблюдение не даёт права предоставлять инструмент.
    let observe_grant = ToolGrantDescriptor {
        scope: scope("env-a"),
        tool_id: "tool-1".to_string(),
        permission: "tool.observe".to_string(),
        expires_at: 2_000,
    };
    let error = catalog
        .authorize("tool-1", &scope("env-a"), &[observe_grant], 1_000)
        .expect_err("наблюдение не равно предоставлению");
    assert_eq!(error.code, ErrorCode::PermissionRequired);
}

#[test]
fn matching_grant_allows_tool() {
    let catalog = ToolCatalog::from([ToolDescriptor::new(
        "tool-1",
        installation("env-a"),
        "tool.provide",
        json!({}),
    )]);
    let grant = ToolGrantDescriptor {
        scope: scope("env-a"),
        tool_id: "tool-1".to_string(),
        permission: "tool.provide".to_string(),
        expires_at: 2_000,
    };
    catalog
        .authorize("tool-1", &scope("env-a"), &[grant], 1_000)
        .expect("точный grant разрешает");
}

#[test]
fn grant_of_another_environment_is_denied() {
    let catalog = ToolCatalog::from([ToolDescriptor::new(
        "tool-1",
        installation("env-a"),
        "tool.provide",
        json!({}),
    )]);
    let grant = ToolGrantDescriptor {
        scope: scope("env-b"),
        tool_id: "tool-1".to_string(),
        permission: "tool.provide".to_string(),
        expires_at: 2_000,
    };
    let error = catalog
        .authorize("tool-1", &scope("env-a"), &[grant], 1_000)
        .expect_err("чужое окружение не подходит");
    assert_eq!(error.code, ErrorCode::PermissionRequired);
}

#[test]
fn expired_grant_is_denied() {
    let catalog = ToolCatalog::from([ToolDescriptor::new(
        "tool-1",
        installation("env-a"),
        "tool.provide",
        json!({}),
    )]);
    let grant = ToolGrantDescriptor {
        scope: scope("env-a"),
        tool_id: "tool-1".to_string(),
        permission: "tool.provide".to_string(),
        expires_at: 500,
    };
    let error = catalog
        .authorize("tool-1", &scope("env-a"), &[grant], 1_000)
        .expect_err("истёкший grant не действует");
    assert_eq!(error.code, ErrorCode::PermissionRequired);
}

#[test]
fn error_serializes_with_typed_code() {
    let error = PortError::new(ErrorCode::PermissionRequired, "нужен grant");
    let json = serde_json::to_string(&error).expect("сериализация");
    assert!(json.contains("\"code\":\"PERMISSION_REQUIRED\""), "{json}");
    let restored: PortError = serde_json::from_str(&json).expect("десериализация");
    assert_eq!(restored, error);
}

#[test]
fn all_error_codes_are_json_stable() {
    let expected = [
        (ErrorCode::NotInstalled, "NOT_INSTALLED"),
        (ErrorCode::NotAuthenticated, "NOT_AUTHENTICATED"),
        (ErrorCode::Unsupported, "UNSUPPORTED"),
        (ErrorCode::IncompatibleVersion, "INCOMPATIBLE_VERSION"),
        (ErrorCode::SessionNotFound, "SESSION_NOT_FOUND"),
        (ErrorCode::Busy, "BUSY"),
        (ErrorCode::Disconnected, "DISCONNECTED"),
        (ErrorCode::PermissionRequired, "PERMISSION_REQUIRED"),
        (ErrorCode::EngineError, "ENGINE_ERROR"),
    ];
    for (code, text) in expected {
        assert_eq!(
            serde_json::to_string(&code).expect("сериализация"),
            format!("\"{text}\"")
        );
    }
}

#[test]
fn task_ref_is_not_session_ref() {
    let session = SessionRef {
        installation: installation("env-a"),
        native_session_id: "s1".to_string(),
        project_id: None,
    };
    let first = TaskRef::new("task-1", "request-1", session.clone());
    let second = TaskRef::new("task-2", "request-2", session.clone());

    // Одна сессия — много задач; задачи различаются, сессия та же.
    assert_ne!(first, second);
    assert_eq!(first.session_ref, second.session_ref);
    assert_ne!(first.task_id, second.task_id);
    // Ключ сессии не меняется от задачи.
    assert_eq!(
        first.session_ref.identity_key(),
        second.session_ref.identity_key()
    );
}

#[test]
fn tool_owner_installation_must_match() {
    let catalog = ToolCatalog::from([ToolDescriptor::new(
        "tool-1",
        installation("env-a"),
        "tool.observe",
        json!({}),
    )]);
    let mut foreign = installation("env-a");
    foreign.installation_id = "другая-установка".to_string();
    let error = catalog
        .validate_owner("tool-1", &foreign)
        .expect_err("чужая установка");
    assert_eq!(error.code, ErrorCode::PermissionRequired);
    catalog
        .validate_owner("tool-1", &installation("env-a"))
        .expect("своя установка");
}

#[test]
fn authorize_rejects_tool_of_another_installation() {
    use harnessport_protocol::capability::{
        ScopeRef, ToolCatalog, ToolDescriptor, ToolGrantDescriptor,
    };

    let owner = EngineInstallationRef {
        environment_id: EnvironmentId::new("env-a").expect("id"),
        engine_id: "dsh".to_string(),
        installation_id: "install-1".to_string(),
    };
    let other = EngineInstallationRef {
        installation_id: "install-2".to_string(),
        ..owner.clone()
    };
    let tool = ToolDescriptor::new("tool-1", owner, "tool.provide", json!({}));
    let catalog: ToolCatalog = vec![tool].into();
    let grant = ToolGrantDescriptor {
        scope: ScopeRef {
            environment_id: EnvironmentId::new("env-a").expect("id"),
            engine_id: Some("dsh".to_string()),
            installation_id: Some("install-2".to_string()),
            session_ref: None,
            task_id: None,
        },
        tool_id: "tool-1".to_string(),
        permission: "tool.provide".to_string(),
        expires_at: u64::MAX,
    };
    let scope = grant.scope.clone();
    let error = catalog
        .authorize("tool-1", &scope, &[grant], 1)
        .expect_err("инструмент чужой установки");
    assert_eq!(error.code, ErrorCode::PermissionRequired);
    let _ = other;
}

#[test]
fn inconsistent_scope_does_not_cover_anything() {
    use harnessport_protocol::capability::ScopeRef;
    let scope = ScopeRef {
        environment_id: EnvironmentId::new("env-a").expect("id"),
        engine_id: Some("dsh".to_string()),
        installation_id: Some("install-1".to_string()),
        session_ref: Some(SessionRef {
            installation: EngineInstallationRef {
                environment_id: EnvironmentId::new("env-b").expect("id"),
                engine_id: "dsh".to_string(),
                installation_id: "install-1".to_string(),
            },
            native_session_id: "native-1".to_string(),
            project_id: None,
        }),
        task_id: None,
    };
    assert!(scope.validate().is_err(), "чужое окружение в сессии");
    assert!(!scope.covers(&scope), "несогласованный scope fail-closed");
}

#[test]
fn cross_engine_tool_with_same_installation_id_is_denied() {
    // tool владельца (env-a, dsh, install-1); запрос от (env-a, pi, install-1).
    let catalog = ToolCatalog::from([ToolDescriptor::new(
        "tool-1",
        EngineInstallationRef {
            environment_id: EnvironmentId::new("env-a").expect("id"),
            engine_id: "dsh".to_string(),
            installation_id: "install-1".to_string(),
        },
        "tool.provide",
        json!({}),
    )]);
    let requested = harnessport_protocol::capability::ScopeRef {
        environment_id: EnvironmentId::new("env-a").expect("id"),
        engine_id: Some("pi".to_string()),
        installation_id: Some("install-1".to_string()),
        session_ref: None,
        task_id: None,
    };
    let grant = ToolGrantDescriptor {
        scope: requested.clone(),
        tool_id: "tool-1".to_string(),
        permission: "tool.provide".to_string(),
        expires_at: u64::MAX,
    };
    let error = catalog
        .authorize("tool-1", &requested, &[grant], 1)
        .expect_err("инструмент чужого движка");
    assert_eq!(error.code, ErrorCode::PermissionRequired);
}

#[test]
fn duplicate_tool_id_selects_the_owner_not_the_first() {
    let dsh = EngineInstallationRef {
        environment_id: EnvironmentId::new("env-a").expect("id"),
        engine_id: "dsh".to_string(),
        installation_id: "install-1".to_string(),
    };
    let pi = EngineInstallationRef {
        engine_id: "pi".to_string(),
        ..dsh.clone()
    };
    // Первым в каталоге идёт dsh, но запрос — от pi: выбирается владелец.
    let catalog = ToolCatalog::from([
        ToolDescriptor::new("tool-1", dsh, "tool.provide", json!({})),
        ToolDescriptor::new("tool-1", pi.clone(), "tool.provide", json!({})),
    ]);
    let requested = harnessport_protocol::capability::ScopeRef {
        environment_id: pi.environment_id.clone(),
        engine_id: Some("pi".to_string()),
        installation_id: Some("install-1".to_string()),
        session_ref: None,
        task_id: None,
    };
    let grant = ToolGrantDescriptor {
        scope: requested.clone(),
        tool_id: "tool-1".to_string(),
        permission: "tool.provide".to_string(),
        expires_at: u64::MAX,
    };
    catalog
        .authorize("tool-1", &requested, &[grant], 1)
        .expect("владелец pi выбран, а не первый dsh");
}

#[test]
fn grant_of_another_engine_does_not_authorize_tool() {
    let catalog = ToolCatalog::from([ToolDescriptor::new(
        "tool-1",
        EngineInstallationRef {
            environment_id: EnvironmentId::new("env-a").expect("id"),
            engine_id: "dsh".to_string(),
            installation_id: "install-1".to_string(),
        },
        "tool.provide",
        json!({}),
    )]);
    let requested = harnessport_protocol::capability::ScopeRef {
        environment_id: EnvironmentId::new("env-a").expect("id"),
        engine_id: Some("dsh".to_string()),
        installation_id: Some("install-1".to_string()),
        session_ref: None,
        task_id: None,
    };
    // Grant выдан Pi на ту же установку и тот же tool_id.
    let pi_grant = ToolGrantDescriptor {
        scope: harnessport_protocol::capability::ScopeRef {
            engine_id: Some("pi".to_string()),
            ..requested.clone()
        },
        tool_id: "tool-1".to_string(),
        permission: "tool.provide".to_string(),
        expires_at: u64::MAX,
    };
    let error = catalog
        .authorize("tool-1", &requested, &[pi_grant], 1)
        .expect_err("grant pi не авторизует dsh tool");
    assert_eq!(error.code, ErrorCode::PermissionRequired);
}

#[test]
fn nested_session_of_another_engine_is_inconsistent() {
    use harnessport_protocol::identity::{EngineInstallationRef, SessionRef};
    let scope = harnessport_protocol::capability::ScopeRef {
        environment_id: EnvironmentId::new("env-a").expect("id"),
        engine_id: Some("dsh".to_string()),
        installation_id: Some("install-1".to_string()),
        session_ref: Some(SessionRef {
            installation: EngineInstallationRef {
                environment_id: EnvironmentId::new("env-a").expect("id"),
                engine_id: "pi".to_string(),
                installation_id: "install-1".to_string(),
            },
            native_session_id: "native-1".to_string(),
            project_id: None,
        }),
        task_id: None,
    };
    assert!(scope.validate().is_err(), "engine сессии не совпадает");
    assert!(!scope.covers(&scope), "несогласованный scope fail-closed");
}
