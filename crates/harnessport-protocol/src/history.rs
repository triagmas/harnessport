//! Versioned normalized history document (R7 history compatibility contract).
//!
//! Адаптеры возвращают канонический документ с `blocks`, а не свободную
//! проекцию `text`. Core проверяет весь документ (включая все сообщения, не
//! только первые 64) до проекции, чтобы битый/чужой ответ не превращался в
//! пустую историю или выдуманный успех.

use crate::errors::{ErrorCode, PortError};
use crate::identity::SessionRef;
use serde_json::Value;

/// Единственная версия канонического history-документа адаптера.
pub const HISTORY_SCHEMA: &str = "harnessport.history.v1";
/// Максимум сообщений в проекции R7 history.
pub const PROJECTION_MAX_MESSAGES: usize = 64;
/// Максимум байт текста в одном сообщении проекции.
pub const PROJECTION_MAX_MESSAGE_BYTES: usize = 4096;
/// Максимум суммарных байт текста в проекции.
pub const PROJECTION_MAX_TOTAL_BYTES: usize = 64 * 1024;

/// Проверенное сообщение канонического документа.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedHistoryMessage {
    pub id: String,
    pub role: String,
    pub blocks: Vec<ValidatedHistoryBlock>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedHistoryBlock {
    pub kind: String,
    pub text: Option<String>,
}

/// Проверенный history-документ.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedHistory {
    pub schema: String,
    pub session_ref: SessionRef,
    pub source: String,
    pub messages: Vec<ValidatedHistoryMessage>,
}

/// Строка текстовой проекции R7.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryProjectionMessage {
    pub message_id: String,
    pub role: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryProjection {
    pub schema: String,
    pub session_ref: SessionRef,
    pub source: String,
    pub messages: Vec<HistoryProjectionMessage>,
    pub truncated: bool,
}

fn invalid(message: &str) -> PortError {
    PortError::new(ErrorCode::NotVerified, message)
}

fn nonempty_string<'a>(value: &'a Value, field: &str) -> Result<&'a str, PortError> {
    value
        .get(field)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| {
            invalid(&format!(
                "history: поле {field} должно быть непустой строкой"
            ))
        })
}

/// Строгая проверка канонического документа и полной идентичности запросу.
pub fn validate_history_document(
    value: &Value,
    expected: &SessionRef,
) -> Result<ValidatedHistory, PortError> {
    let object = value
        .as_object()
        .ok_or_else(|| invalid("history: ответ адаптера должен быть JSON-объектом"))?;
    let schema = object
        .get("schema")
        .and_then(Value::as_str)
        .filter(|schema| *schema == HISTORY_SCHEMA)
        .ok_or_else(|| invalid("history: отсутствует/несовместима schema документа"))?;
    let raw_ref = object
        .get("session_ref")
        .cloned()
        .ok_or_else(|| invalid("history: отсутствует полный session_ref"))?;
    let session_ref: SessionRef =
        serde_json::from_value(raw_ref).map_err(|_| invalid("history: session_ref невалиден"))?;
    session_ref
        .validate()
        .map_err(|_| invalid("history: session_ref невалиден"))?;
    if &session_ref != expected {
        return Err(invalid(
            "history: session_ref не совпадает с запрошенной полной идентичностью",
        ));
    }
    let source = nonempty_string(value, "source")?.to_string();
    let items = object
        .get("messages")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("history: messages должен быть массивом"))?;
    let mut messages = Vec::with_capacity(items.len());
    let mut seen_ids = std::collections::BTreeSet::new();
    for item in items {
        let message = item
            .as_object()
            .ok_or_else(|| invalid("history: сообщение должно быть объектом"))?;
        let id = nonempty_string(item, "id")?.to_string();
        if !seen_ids.insert(id.clone()) {
            return Err(invalid("history: повторяющийся message id"));
        }
        let role = message
            .get("role")
            .and_then(Value::as_str)
            .filter(|role| *role == "user" || *role == "assistant")
            .ok_or_else(|| invalid("history: role должен быть user|assistant"))?;
        let blocks = message
            .get("blocks")
            .and_then(Value::as_array)
            .filter(|blocks| !blocks.is_empty())
            .ok_or_else(|| invalid("history: blocks должен быть непустым массивом"))?;
        let mut validated_blocks = Vec::with_capacity(blocks.len());
        for block in blocks {
            let block_object = block
                .as_object()
                .ok_or_else(|| invalid("history: block должен быть объектом"))?;
            let kind = block_object
                .get("type")
                .and_then(Value::as_str)
                .filter(|kind| !kind.is_empty())
                .ok_or_else(|| invalid("history: block.type обязателен"))?;
            if kind == "text" {
                let text = block_object
                    .get("text")
                    .and_then(Value::as_str)
                    .filter(|text| !text.is_empty())
                    .ok_or_else(|| invalid("history: text block должен содержать непустой text"))?;
                validated_blocks.push(ValidatedHistoryBlock {
                    kind: kind.to_string(),
                    text: Some(text.to_string()),
                });
            } else {
                validated_blocks.push(ValidatedHistoryBlock {
                    kind: kind.to_string(),
                    text: None,
                });
            }
        }
        if let Some(parent_id) = message.get("parent_id") {
            if !parent_id.is_null() && parent_id.as_str().is_none() {
                return Err(invalid("history: parent_id должен быть строкой|null"));
            }
        }
        if let Some(ordinal) = message.get("ordinal") {
            if !ordinal.is_null() && ordinal.as_u64().is_none() {
                return Err(invalid(
                    "history: ordinal должен быть неотрицательным целым",
                ));
            }
        }
        messages.push(ValidatedHistoryMessage {
            id,
            role: role.to_string(),
            blocks: validated_blocks,
        });
    }
    Ok(ValidatedHistory {
        schema: schema.to_string(),
        session_ref,
        source,
        messages,
    })
}

/// Ограниченная текстовая проекция R7. Tool-блоки не выдаются за transcript.
pub fn project_history(history: &ValidatedHistory) -> HistoryProjection {
    let mut messages = Vec::new();
    let mut bytes = 0usize;
    let mut truncated = false;
    for message in &history.messages {
        if messages.len() >= PROJECTION_MAX_MESSAGES {
            truncated = true;
            break;
        }
        let text = message
            .blocks
            .iter()
            .filter(|block| block.kind == "text")
            .filter_map(|block| block.text.as_deref())
            .collect::<Vec<_>>()
            .join("\n");
        if text.is_empty() {
            continue;
        }
        if text.len() > PROJECTION_MAX_MESSAGE_BYTES {
            truncated = true;
            continue;
        }
        if bytes + text.len() > PROJECTION_MAX_TOTAL_BYTES {
            truncated = true;
            break;
        }
        bytes += text.len();
        messages.push(HistoryProjectionMessage {
            message_id: message.id.clone(),
            role: message.role.clone(),
            text,
        });
    }
    HistoryProjection {
        schema: history.schema.clone(),
        session_ref: history.session_ref.clone(),
        source: history.source.clone(),
        messages,
        truncated,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn session() -> SessionRef {
        SessionRef {
            installation: crate::identity::EngineInstallationRef {
                environment_id: crate::identity::EnvironmentId::new("env").expect("env"),
                engine_id: "engine".to_string(),
                installation_id: "install".to_string(),
            },
            native_session_id: "session".to_string(),
            project_id: Some("project".to_string()),
        }
    }

    fn document() -> Value {
        json!({
            "schema": HISTORY_SCHEMA,
            "session_ref": session(),
            "source": "fixture",
            "messages": [
                {
                    "id": "m1",
                    "role": "user",
                    "blocks": [{"type": "text", "text": "hello"}]
                },
                {
                    "id": "m2",
                    "role": "assistant",
                    "blocks": [
                        {"type": "text", "text": "answer"},
                        {"type": "tool", "name": "x"}
                    ]
                }
            ]
        })
    }

    #[test]
    fn validates_blocks_and_projects_text_only() {
        let validated = validate_history_document(&document(), &session()).expect("valid");
        let projection = project_history(&validated);
        assert_eq!(projection.messages.len(), 2);
        assert_eq!(projection.messages[0].text, "hello");
        assert_eq!(projection.messages[1].text, "answer");
        assert!(!projection.truncated);
    }

    #[test]
    fn rejects_foreign_identity_missing_schema_and_malformed_messages() {
        let mut foreign = document();
        foreign["session_ref"]["native_session_id"] = json!("other");
        assert_eq!(
            validate_history_document(&foreign, &session())
                .expect_err("foreign")
                .code,
            ErrorCode::NotVerified
        );

        let mut no_schema = document();
        no_schema.as_object_mut().expect("obj").remove("schema");
        assert!(validate_history_document(&no_schema, &session()).is_err());

        let mut empty_text = document();
        empty_text["messages"][0]["blocks"][0]["text"] = json!("");
        assert!(validate_history_document(&empty_text, &session()).is_err());

        let mut top_level_text = document();
        top_level_text["messages"][0]
            .as_object_mut()
            .expect("msg")
            .remove("blocks");
        top_level_text["messages"][0]["text"] = json!("legacy");
        assert!(validate_history_document(&top_level_text, &session()).is_err());

        let mut duplicate = document();
        duplicate["messages"][1]["id"] = json!("m1");
        assert!(validate_history_document(&duplicate, &session()).is_err());
    }

    fn document_with_messages(messages: Vec<Value>) -> Value {
        json!({
            "schema": HISTORY_SCHEMA,
            "session_ref": session(),
            "source": "fixture",
            "messages": messages,
        })
    }

    #[test]
    fn validates_all_messages_even_beyond_projection_limit() {
        let mut messages: Vec<Value> = (0..64)
            .map(|index| {
                json!({
                    "id": format!("m{index}"),
                    "role": "user",
                    "blocks": [{"type": "text", "text": "ok"}]
                })
            })
            .collect();
        messages.push(json!({
            "id": "m64",
            "role": "assistant",
            "blocks": [{"type": "text", "text": ""}]
        }));
        let doc = document_with_messages(messages);
        let error = validate_history_document(&doc, &session()).expect_err("65-е сообщение");
        assert_eq!(error.code, ErrorCode::NotVerified);
    }

    #[test]
    fn projection_caps_message_count_and_reports_truncation() {
        let messages: Vec<Value> = (0..100)
            .map(|index| {
                json!({
                    "id": format!("m{index}"),
                    "role": "user",
                    "blocks": [{"type": "text", "text": "x"}]
                })
            })
            .collect();
        let doc = document_with_messages(messages);
        let validated = validate_history_document(&doc, &session()).expect("valid");
        let projection = project_history(&validated);
        assert_eq!(projection.messages.len(), PROJECTION_MAX_MESSAGES);
        assert!(projection.truncated);
    }

    #[test]
    fn projection_skips_oversized_message_and_caps_total_bytes() {
        let oversized = document_with_messages(vec![json!({
            "id": "huge",
            "role": "assistant",
            "blocks": [{"type": "text", "text": "a".repeat(PROJECTION_MAX_MESSAGE_BYTES + 1)}]
        })]);
        let validated = validate_history_document(&oversized, &session()).expect("valid");
        let projection = project_history(&validated);
        assert!(projection.messages.is_empty());
        assert!(projection.truncated);

        let big: Vec<Value> = (0..64)
            .map(|index| {
                json!({
                    "id": format!("b{index}"),
                    "role": "assistant",
                    "blocks": [{"type": "text", "text": "b".repeat(2000)}]
                })
            })
            .collect();
        let doc = document_with_messages(big);
        let validated = validate_history_document(&doc, &session()).expect("valid");
        let projection = project_history(&validated);
        let total: usize = projection.messages.iter().map(|m| m.text.len()).sum();
        assert!(total <= PROJECTION_MAX_TOTAL_BYTES);
        assert!(projection.messages.len() < 64);
        assert!(projection.truncated);
    }
}
