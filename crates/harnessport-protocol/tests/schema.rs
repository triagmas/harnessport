//! Снапшот схем: несовместимое изменение контракта ломает тест (R1.7).

use std::path::PathBuf;

fn repository_root() -> PathBuf {
    // Тест лежит в crates/harnessport-protocol/tests, корень — на два уровня выше.
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
}

#[test]
fn schema_snapshot_matches_committed_files() {
    let directory = repository_root().join("sdk").join("schema").join("v1");
    let schemas = harnessport_protocol::schema::schemas();
    assert!(!schemas.is_empty(), "схемы не пустые");
    for (name, schema) in &schemas {
        let path = directory.join(format!("{name}.json"));
        let committed = std::fs::read_to_string(&path).unwrap_or_else(|error| {
            panic!(
                "нет файла схемы {}: {error}. Сгенерируйте: cargo run -p harnessport-protocol --bin export_schema -- sdk/schema/v1",
                path.display()
            )
        });
        let mut expected = serde_json::to_string_pretty(schema).expect("сериализация");
        expected.push('\n');
        assert_eq!(
            committed, expected,
            "схема {name} разошлась с контрактом: обновите снапшот осознанно"
        );
    }
}

#[test]
fn plugin_manifest_schema_requires_engine_for_engine_adapter() {
    // Схема и validate() не должны расходиться: EngineAdapter без engine
    // отвергается и контрактом, и runtime.
    let directory = repository_root().join("sdk").join("schema").join("v1");
    let text = std::fs::read_to_string(directory.join("plugin-manifest.json")).expect("схема");
    let schema: serde_json::Value = serde_json::from_str(&text).expect("json");
    let all_of = schema["allOf"].as_array().expect("allOf");
    let condition = all_of
        .iter()
        .find(|rule| rule["if"]["properties"]["kind"]["const"] == "engine-adapter")
        .expect("условие для engine-adapter");
    assert_eq!(condition["then"]["required"], serde_json::json!(["engine"]));
    assert_eq!(
        condition["then"]["properties"]["engine"]["minLength"],
        serde_json::json!(1)
    );
}
