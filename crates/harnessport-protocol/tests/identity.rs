//! Контрактные тесты стабильной адресации (R1.1).
//!
//! Одинаковый нативный id сессии в двух окружениях — разные сессии.
//! Идентификаторы не бывают пустыми, а ключ идентичности однозначен
//! (length-prefixed, без «склейки через разделитель»).

use harnessport_protocol::identity::{
    EngineInstallationRef, EnvironmentDescriptor, EnvironmentId, EnvironmentKind, EnvironmentState,
    HostOs, SessionRef,
};

fn environment(id: &str) -> EnvironmentDescriptor {
    EnvironmentDescriptor {
        id: EnvironmentId::new(id).expect("валидный id окружения"),
        host_os: HostOs::Linux,
        kind: EnvironmentKind::WslDistro,
        locator: format!("wsl://{id}"),
        state: EnvironmentState::Online,
    }
}

fn session(environment_id: &str, native_session_id: &str) -> SessionRef {
    SessionRef {
        installation: EngineInstallationRef {
            environment_id: EnvironmentId::new(environment_id).expect("валидный id окружения"),
            engine_id: "pi".to_string(),
            installation_id: "user-install".to_string(),
        },
        native_session_id: native_session_id.to_string(),
        project_id: None,
    }
}

#[test]
fn session_identity_differs_between_environments() {
    let first = session("env-windows", "s1");
    let second = session("env-wsl-ubuntu", "s1");
    assert_ne!(
        first.identity_key(),
        second.identity_key(),
        "одинаковый native id в разных окружениях не должен склеиваться"
    );
}

#[test]
fn rejects_empty_identity() {
    assert!(
        EnvironmentId::new("").is_err(),
        "пустой id окружения запрещён"
    );
    assert!(
        EnvironmentId::new("   ").is_err(),
        "id из пробелов запрещён"
    );
    // Пустые части тоже недопустимы: installation_id и native session id.
    let mut broken = session("env-a", "s1");
    broken.native_session_id = String::new();
    assert!(
        broken.validate().is_err(),
        "пустой native session id запрещён"
    );
    let mut no_install = session("env-a", "s1");
    no_install.installation.installation_id = String::new();
    assert!(
        no_install.validate().is_err(),
        "пустой installation id запрещён"
    );
}

#[test]
fn identity_roundtrip_unicode() {
    let original = session("env-окружение", "сессия-№1");
    let json = serde_json::to_string(&original).expect("сериализация");
    let restored: SessionRef = serde_json::from_str(&json).expect("десериализация");
    assert_eq!(original, restored);
    assert_eq!(original.identity_key(), restored.identity_key());
}

#[test]
fn identity_key_is_unambiguous() {
    // «a:bc» + «d» и «a» + «bc:d» не должны давать один ключ.
    let left = session("a:bc", "d");
    let right = session("a", "bc:d");
    assert_ne!(left.identity_key(), right.identity_key());
}

#[test]
fn environment_descriptor_roundtrip() {
    let descriptor = environment("env-wsl-ubuntu");
    let json = serde_json::to_string(&descriptor).expect("сериализация");
    let restored: EnvironmentDescriptor = serde_json::from_str(&json).expect("десериализация");
    assert_eq!(descriptor, restored);
}

#[test]
fn project_id_does_not_change_identity_key() {
    // Одна и та же нативная сессия: проект ещё не известен → потом обнаружен.
    // Ключ обязан совпадать, иначе появится дубль сессии.
    let mut session = harnessport_protocol::identity::SessionRef {
        installation: harnessport_protocol::identity::EngineInstallationRef {
            environment_id: harnessport_protocol::identity::EnvironmentId::new("env-a")
                .expect("id"),
            engine_id: "dsh".to_string(),
            installation_id: "install-1".to_string(),
        },
        native_session_id: "native-1".to_string(),
        project_id: None,
    };
    let without_project = session.identity_key();
    session.project_id = Some("project-42".to_string());
    let with_project = session.identity_key();
    assert_eq!(
        without_project, with_project,
        "project_id — метаданные, ключ строится из environment+installation+nativeSession"
    );
    // А смена установки или нативной сессии ключ меняет.
    let mut other = session.clone();
    other.native_session_id = "native-2".to_string();
    assert_ne!(with_project, other.identity_key());
}
