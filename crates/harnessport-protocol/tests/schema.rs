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
