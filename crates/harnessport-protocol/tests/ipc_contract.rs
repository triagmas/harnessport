//! Контракт манифеста: EngineAdapter обязан назвать движок.

use harnessport_protocol::ipc::{PluginKind, PluginManifest, SDK_API_VERSION};

fn manifest(engine: Option<&str>) -> PluginManifest {
    PluginManifest {
        id: "harnessport-test".to_string(),
        kind: PluginKind::EngineAdapter,
        version: "0.1.0".to_string(),
        sdk_api: SDK_API_VERSION.to_string(),
        engine: engine.map(str::to_string),
        entry: vec!["adapter".to_string()],
        permissions: vec!["session.read".to_string()],
    }
}

#[test]
fn engine_adapter_requires_engine() {
    for engine in [None, Some(""), Some("   ")] {
        let error = manifest(engine).validate().expect_err("engine обязателен");
        assert!(
            error.message.contains("engine"),
            "ожидалась ошибка про engine: {error:?}"
        );
    }
    manifest(Some("dsh")).validate().expect("движок указан");
}
