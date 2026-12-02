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
fn plugin_manifest_schema_and_runtime_agree_on_engine() {
    // Один и тот же набор манифестов прогоняется через JSON Schema и через
    // PluginManifest::validate(): результаты обязаны совпадать.
    use harnessport_protocol::ipc::PluginManifest;

    let directory = repository_root().join("sdk").join("schema").join("v1");
    let schema_text =
        std::fs::read_to_string(directory.join("plugin-manifest.json")).expect("схема");
    let schema: serde_json::Value = serde_json::from_str(&schema_text).expect("json");
    let validator = jsonschema::validator_for(&schema).expect("схема валидна");

    let base = serde_json::json!({
        "id": "harnessport-test",
        "kind": "engine-adapter",
        "version": "0.1.0",
        "sdk_api": harnessport_protocol::ipc::SDK_API_VERSION,
        "entry": ["adapter"],
        "permissions": ["session.read"]
    });
    let cases: [(&str, serde_json::Value, bool); 5] = [
        ("без engine", serde_json::Value::Null, false),
        ("engine = null", serde_json::Value::Null, false),
        ("engine = пустая строка", serde_json::json!(""), false),
        ("engine = пробелы", serde_json::json!("   "), false),
        ("engine = dsh", serde_json::json!("dsh"), true),
    ];
    for (label, engine, expected_ok) in cases {
        let mut manifest = base.clone();
        if label != "без engine" {
            manifest["engine"] = engine;
        }
        let schema_ok = validator.is_valid(&manifest);
        let runtime_ok = serde_json::from_value::<PluginManifest>(manifest.clone())
            .map(|parsed| parsed.validate().is_ok())
            .unwrap_or(false);
        assert_eq!(
            schema_ok, runtime_ok,
            "{label}: схема={schema_ok}, runtime={runtime_ok}"
        );
        assert_eq!(
            schema_ok, expected_ok,
            "{label}: ожидалось {expected_ok}, получено схема={schema_ok}"
        );
    }

    // Остальные выразимые правила: пустой id/version, пустой entry, чужой
    // sdkApi, неизвестный permission — обе стороны обязаны отвергнуть.
    let mut invalid_cases: Vec<(&str, serde_json::Value)> = vec![
        ("пустой id", serde_json::json!("")),
        ("id = пробелы", serde_json::json!("   ")),
        ("пустая version", serde_json::json!("")),
        ("пустой entry", serde_json::json!([])),
        ("entry пропущен", serde_json::json!(null)),
        ("sdk_api = 999", serde_json::json!("999")),
        (
            "неизвестный permission",
            serde_json::json!(["unknown.permission"]),
        ),
    ];
    for (label, value) in invalid_cases.drain(..) {
        let mut manifest = base.clone();
        manifest["engine"] = serde_json::json!("dsh");
        match label {
            "пустой id" | "id = пробелы" => manifest["id"] = value,
            "пустая version" => manifest["version"] = value,
            "пустой entry" => manifest["entry"] = value,
            "entry пропущен" => {
                manifest.as_object_mut().expect("объект").remove("entry");
            }
            "sdk_api = 999" => manifest["sdk_api"] = value,
            _ => manifest["permissions"] = value,
        }
        let schema_ok = validator.is_valid(&manifest);
        let runtime_ok = serde_json::from_value::<PluginManifest>(manifest)
            .map(|parsed| parsed.validate().is_ok())
            .unwrap_or(false);
        assert!(!schema_ok, "{label}: схема обязана отвергнуть");
        assert_eq!(schema_ok, runtime_ok, "{label}: схема и runtime расходятся");
    }

    // RuntimeProvider без engine допустим и в схеме, и в runtime.
    let provider = serde_json::json!({
        "id": "harnessport-runtime",
        "kind": "runtime-provider",
        "version": "0.1.0",
        "sdk_api": harnessport_protocol::ipc::SDK_API_VERSION,
        "entry": ["provider"],
        "permissions": []
    });
    assert!(
        validator.is_valid(&provider),
        "схема: RuntimeProvider без engine"
    );
    let parsed: PluginManifest =
        serde_json::from_value(provider).expect("RuntimeProvider десериализуется");
    parsed
        .validate()
        .expect("runtime: RuntimeProvider без engine");
}
