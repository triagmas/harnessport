//! Машинно-проверяемые JSON-схемы публичного контракта (R1.7).
//!
//! Схемы экспортируются в `sdk/schema/v1/` и проверяются снапшот-тестом:
//! несовместимое изменение контракта ломает тест, а не тихую интеграцию.

use serde_json::Value;
use std::collections::BTreeMap;

/// Имя набора схем.
pub const SCHEMA_VERSION: &str = "v1";

/// Все публичные схемы контракта.
pub fn schemas() -> BTreeMap<&'static str, Value> {
    let mut result = BTreeMap::new();
    result.insert(
        "environment-descriptor",
        to_value(schemars::schema_for!(
            crate::identity::EnvironmentDescriptor
        )),
    );
    result.insert(
        "session-ref",
        to_value(schemars::schema_for!(crate::identity::SessionRef)),
    );
    result.insert(
        "capability",
        to_value(schemars::schema_for!(crate::capability::Capability)),
    );
    result.insert(
        "tool-descriptor",
        to_value(schemars::schema_for!(crate::capability::ToolDescriptor)),
    );
    result.insert(
        "tool-grant",
        to_value(schemars::schema_for!(
            crate::capability::ToolGrantDescriptor
        )),
    );
    result.insert(
        "scope-ref",
        to_value(schemars::schema_for!(crate::capability::ScopeRef)),
    );
    result.insert(
        "task-ref",
        to_value(schemars::schema_for!(crate::task::TaskRef)),
    );
    result.insert(
        "port-error",
        to_value(schemars::schema_for!(crate::errors::PortError)),
    );
    result.insert(
        "jsonrpc-request",
        to_value(schemars::schema_for!(crate::ipc::Request)),
    );
    result.insert(
        "jsonrpc-response",
        to_value(schemars::schema_for!(crate::ipc::Response)),
    );
    result.insert(
        "event-envelope",
        to_value(schemars::schema_for!(crate::events::EventEnvelope)),
    );
    result.insert(
        "event-payload",
        to_value(schemars::schema_for!(crate::events::EventPayload)),
    );
    result.insert(
        "remote-host-status",
        to_value(schemars::schema_for!(crate::remote::RemoteHostStatus)),
    );
    result.insert(
        "remote-capabilities",
        to_value(schemars::schema_for!(crate::remote::RemoteCapabilities)),
    );
    result.insert(
        "remote-event",
        to_value(schemars::schema_for!(crate::remote::RemoteEvent)),
    );
    let mut manifest = to_value(schemars::schema_for!(crate::ipc::PluginManifest));
    // Runtime требует engine у EngineAdapter: схема выражает то же условие,
    // чтобы контракт и validate() не расходились.
    // Выразимые в схеме семантические правила validate(): непустые id/entry,
    // фиксированный sdkApi и закрытый список permissions.
    manifest["properties"]["id"]["pattern"] = serde_json::json!("\\S");
    manifest["properties"]["version"]["pattern"] = serde_json::json!("\\S");
    // entry обязателен: Serde default [] и validate() отвергает пустой entry,
    // поэтому схема не должна принимать отсутствующее поле.
    if let Some(required) = manifest["required"].as_array_mut() {
        if !required.iter().any(|value| value == "entry") {
            required.push(serde_json::json!("entry"));
        }
    }
    manifest["properties"]["entry"]["minItems"] = serde_json::json!(1);
    if let Some(entry) = manifest["properties"]["entry"].as_object_mut() {
        entry.remove("default");
    }
    manifest["properties"]["sdk_api"]["const"] = serde_json::json!(crate::ipc::SDK_API_VERSION);
    manifest["properties"]["permissions"]["items"]["enum"] = serde_json::json!(
        crate::ipc::KNOWN_PERMISSIONS
            .iter()
            .map(|value| serde_json::Value::String((*value).to_string()))
            .collect::<Vec<_>>()
    );
    manifest["allOf"] = serde_json::json!([{
        "if": {
            "properties": { "kind": { "const": "engine-adapter" } },
            "required": ["kind"]
        },
        "then": {
            "properties": {
                "engine": { "type": "string", "minLength": 1, "pattern": "\\S" }
            },
            "required": ["engine"]
        }
    }]);
    result.insert("plugin-manifest", manifest);
    result.insert(
        "history",
        serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "title": "HistoryDocument",
            "description": "Versioned normalized adapter history. Core validates the full document and only then projects bounded text.",
            "type": "object",
            "required": ["schema", "session_ref", "source", "messages"],
            "properties": {
                "schema": { "const": crate::history::HISTORY_SCHEMA },
                "session_ref": { "$ref": "session-ref.json" },
                "source": { "type": "string", "minLength": 1 },
                "messages": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "required": ["id", "role", "blocks"],
                        "properties": {
                            "id": { "type": "string", "minLength": 1 },
                            "role": { "enum": ["user", "assistant"] },
                            "parent_id": { "type": ["string", "null"] },
                            "ordinal": { "type": ["integer", "null"], "minimum": 0 },
                            "blocks": {
                                "type": "array",
                                "minItems": 1,
                                "items": {
                                    "type": "object",
                                    "required": ["type"],
                                    "properties": {
                                        "type": { "type": "string", "minLength": 1 },
                                        "text": { "type": "string", "minLength": 1 }
                                    },
                                    "allOf": [{
                                        "if": { "properties": { "type": { "const": "text" } }, "required": ["type"] },
                                        "then": { "required": ["text"] }
                                    }]
                                }
                            }
                        }
                    }
                }
            }
        }),
    );
    result
}

fn to_value(schema: schemars::Schema) -> Value {
    serde_json::to_value(schema).expect("схема сериализуется")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schemas_are_objects_with_titles() {
        let all = schemas();
        assert!(all.len() >= 13, "схем должно быть не меньше тринадцати");
        for (name, schema) in all {
            assert!(schema.is_object(), "схема {name} — объект");
            assert!(
                schema.get("title").is_some() || schema.get("$ref").is_some(),
                "схема {name} без title"
            );
        }
    }
}
