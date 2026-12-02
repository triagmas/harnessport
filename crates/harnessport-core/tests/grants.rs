//! Default-deny и scoped grants (R1.3).
//!
//! Ни одно действие не разрешено без явного grant, совпадающего по
//! разрешению, scope и сроку. Чужое окружение/установка/сессия не подходит.

use harnessport_core::grants::{Grant, GrantScope, GrantStore};
use harnessport_protocol::identity::{EngineInstallationRef, EnvironmentId, SessionRef};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn now() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_000_000)
}

fn environment(id: &str) -> EnvironmentId {
    EnvironmentId::new(id).expect("id окружения")
}

fn session(environment_id: &str, native: &str) -> SessionRef {
    SessionRef {
        installation: EngineInstallationRef {
            environment_id: environment(environment_id),
            engine_id: "pi".to_string(),
            installation_id: "install-1".to_string(),
        },
        native_session_id: native.to_string(),
        project_id: None,
    }
}

fn scope(environment_id: &str) -> GrantScope {
    GrantScope {
        environment_id: environment(environment_id),
        installation_id: None,
        engine_id: None,
        session_ref: None,
        task_id: None,
    }
}

fn grant(permission: &str, scope: GrantScope, expires_in: Duration) -> Grant {
    Grant {
        id: format!("grant-{}", permission),
        permission: permission.to_string(),
        scope,
        expires_at: now() + expires_in,
    }
}

#[test]
fn no_grant_denies() {
    let store = GrantStore::new();
    assert!(!store.allows("session.send", &scope("env-a"), now()));
}

#[test]
fn another_environment_grant_denies() {
    let store = GrantStore::from([grant(
        "session.send",
        scope("env-b"),
        Duration::from_secs(60),
    )]);
    assert!(!store.allows("session.send", &scope("env-a"), now()));
}

#[test]
fn expired_grant_denies() {
    let store = GrantStore::from([grant(
        "session.send",
        scope("env-a"),
        Duration::from_secs(0),
    )]);
    assert!(!store.allows("session.send", &scope("env-a"), now()));
}

#[test]
fn exact_scope_allows() {
    let store = GrantStore::from([grant(
        "session.send",
        scope("env-a"),
        Duration::from_secs(60),
    )]);
    assert!(store.allows("session.send", &scope("env-a"), now()));
}

#[test]
fn other_permission_denies() {
    let store = GrantStore::from([grant(
        "session.read",
        scope("env-a"),
        Duration::from_secs(60),
    )]);
    assert!(!store.allows("session.send", &scope("env-a"), now()));
}

#[test]
fn tool_observe_is_not_tool_provide() {
    let store = GrantStore::from([grant(
        "tool.observe",
        scope("env-a"),
        Duration::from_secs(60),
    )]);
    assert!(store.allows("tool.observe", &scope("env-a"), now()));
    assert!(
        !store.allows("tool.provide", &scope("env-a"), now()),
        "наблюдение не даёт права предоставлять инструмент"
    );
}

#[test]
fn narrower_session_scope_is_required() {
    let mut narrowed = scope("env-a");
    narrowed.session_ref = Some(session("env-a", "s1"));
    let store = GrantStore::from([grant(
        "session.send",
        narrowed.clone(),
        Duration::from_secs(60),
    )]);

    // Запрос в ту же сессию — разрешён.
    assert!(store.allows("session.send", &narrowed, now()));

    // Запрос в другую сессию того же окружения — нет.
    let mut other = scope("env-a");
    other.session_ref = Some(session("env-a", "s2"));
    assert!(!store.allows("session.send", &other, now()));

    // Запрос шире grant (без указания сессии) — тоже нет.
    assert!(!store.allows("session.send", &scope("env-a"), now()));
}

#[test]
fn wrong_installation_denies() {
    let mut exact = scope("env-a");
    exact.installation_id = Some("install-1".to_string());
    exact.engine_id = Some("dsh".to_string());
    let store = GrantStore::from([grant(
        "session.send",
        exact.clone(),
        Duration::from_secs(60),
    )]);
    assert!(store.allows("session.send", &exact, now()));

    let mut other_install = scope("env-a");
    other_install.installation_id = Some("install-2".to_string());
    other_install.engine_id = Some("dsh".to_string());
    assert!(!store.allows("session.send", &other_install, now()));
}

#[test]
fn grant_of_another_engine_does_not_cover() {
    use harnessport_protocol::identity::{EngineInstallationRef, EnvironmentId, SessionRef};
    let session = |engine: &str| SessionRef {
        installation: EngineInstallationRef {
            environment_id: EnvironmentId::new("env-a").expect("id"),
            engine_id: engine.to_string(),
            installation_id: "install-1".to_string(),
        },
        native_session_id: "native-1".to_string(),
        project_id: None,
    };
    let pi_grant = GrantScope {
        environment_id: EnvironmentId::new("env-a").expect("id"),
        installation_id: Some("install-1".to_string()),
        engine_id: Some("pi".to_string()),
        session_ref: None,
        task_id: None,
    };
    let dsh_request = GrantScope {
        environment_id: EnvironmentId::new("env-a").expect("id"),
        installation_id: Some("install-1".to_string()),
        engine_id: Some("dsh".to_string()),
        session_ref: Some(session("dsh")),
        task_id: None,
    };
    assert!(
        !pi_grant.covers(&dsh_request),
        "grant движка pi не должен покрывать dsh"
    );
    let dsh_grant = GrantScope {
        engine_id: Some("dsh".to_string()),
        ..pi_grant.clone()
    };
    assert!(dsh_grant.covers(&dsh_request), "тот же движок покрывает");
}

#[test]
fn installation_scope_without_engine_is_fail_closed() {
    // Старый JSON без engine_id: installation-scoped grant неоднозначен и не
    // должен покрывать ни dsh, ни pi.
    use harnessport_protocol::identity::EnvironmentId;
    let legacy = GrantScope {
        environment_id: EnvironmentId::new("env-a").expect("id"),
        installation_id: Some("install-1".to_string()),
        engine_id: None,
        session_ref: None,
        task_id: None,
    };
    let mut dsh = legacy.clone();
    dsh.engine_id = Some("dsh".to_string());
    let mut pi = legacy.clone();
    pi.engine_id = Some("pi".to_string());
    assert!(!legacy.covers(&dsh), "grant без engine не покрывает dsh");
    assert!(!legacy.covers(&pi), "grant без engine не покрывает pi");
}
