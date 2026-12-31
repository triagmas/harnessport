//! Mock Engine Adapter: отдельный процесс, говорящий versioned JSON-RPC IPC.
//!
//! Это независимый исполняемый адаптер для контрактных тестов R1: никаких
//! реальных движков, нативных сессий и сети — только вымышленные данные.

use serde_json::{Value, json};
use std::io::{BufRead, Write};

/// Версия SDK, которую объявляет адаптер.
const SDK_API: &str = "1";

fn main() {
    let mut send_count: u64 = 0;
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let should_exit = line.contains("\"method\":\"shutdown\"");
        // Спецметод burst: два кадра одним write, второй не должен потеряться.
        if line.contains("\"method\":\"burst\"") {
            if let Ok(request) = serde_json::from_str::<Value>(&line) {
                let id = request.get("id").and_then(Value::as_u64).unwrap_or(0);
                let first = ok(id, json!({ "burst": "first" }));
                let second = ok(id + 1, json!({ "burst": "second" }));
                let _ = write!(stdout, "{first}\n{second}\n");
                let _ = stdout.flush();
            }
            continue;
        }
        let response = match serde_json::from_str::<Value>(&line) {
            Ok(request) => {
                if request.get("method").and_then(Value::as_str) == Some("sendMessage") {
                    send_count += 1;
                }
                handle(&request, send_count)
            }
            Err(error) => json!({
                "jsonrpc": "2.0",
                "id": 0,
                "error": { "code": "ENGINE_ERROR", "message": format!("malformed request: {error}") },
            }),
        };
        if writeln!(stdout, "{response}").is_err() {
            break;
        }
        let _ = stdout.flush();
        if should_exit {
            break;
        }
    }
}

fn handle(request: &Value, send_count: u64) -> Value {
    let id = request.get("id").and_then(Value::as_u64).unwrap_or(0);
    let method = request
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let params = request.get("params").cloned().unwrap_or(Value::Null);

    match method {
        "initialize" => {
            let requested = params
                .get("sdkApi")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if requested != SDK_API {
                return error(
                    id,
                    "INCOMPATIBLE_VERSION",
                    &format!("adapter supports sdkApi={SDK_API}"),
                );
            }
            ok(
                id,
                json!({
                    "sdkApi": SDK_API,
                    "adapter": "harnessport-mock-adapter",
                    "version": "0.1.0",
                    "engine": "mock",
                }),
            )
        }
        "detect" => ok(
            id,
            json!([
                { "name": "session.read", "supported": true },
                { "name": "history.read", "supported": true },
                { "name": "session.watch", "supported": true },
                { "name": "session.send", "supported": false, "reason": "mock adapter is read-only" },
                { "name": "tool.observe", "supported": true },
                { "name": "tool.provide", "supported": false, "reason": "not implemented in R1" }
            ]),
        ),
        "listSessions" => ok(
            id,
            json!({
                "sessions": [
                    {
                        "environmentId": environment(&params),
                        "nativeSessionId": "mock-session-1",
                        "projectId": "mock-project-1",
                        "updatedAt": "2026-11-30T00:00:00Z"
                    }
                ]
            }),
        ),
        "getHistory" => ok(
            id,
            json!({
                "schema": "harnessport.history.v1",
                "session_ref": params.get("sessionRef").cloned().unwrap_or(Value::Null),
                "messages": [
                    {
                        "id": "mock-message-1",
                        "role": "user",
                        "blocks": [{ "type": "text", "text": "искусственное сообщение" }]
                    },
                    {
                        "id": "mock-message-2",
                        "role": "assistant",
                        "blocks": [{ "type": "text", "text": "искусственный ответ" }]
                    }
                ],
                "source": "mock"
            }),
        ),
        "sendMessage" => {
            // Контракт B3: вызов обязан нести область (среда/установка/сессия).
            if request.pointer("/scope/environment_id").is_none() {
                return error(
                    id,
                    "ENGINE_ERROR",
                    "sendMessage требует scope.environment_id",
                );
            }
            let request_id = params
                .get("requestId")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            ok(id, json!({ "accepted": true, "requestId": request_id }))
        }
        "sendCount" => ok(id, json!(send_count)),
        // A4: child отдаёт только ИМЕНА переменных (без значений), чтобы тест
        // мог проверить изоляцию, не утекая секретами в ответ.
        "env" => {
            let mut names: Vec<String> = std::env::vars().map(|(name, _)| name).collect();
            names.sort();
            ok(id, json!(names))
        }
        "shutdown" => ok(id, json!({ "stopped": true })),
        other => error(id, "UNSUPPORTED", &format!("unknown method {other}")),
    }
}

fn environment(params: &Value) -> String {
    params
        .get("environmentId")
        .and_then(Value::as_str)
        .unwrap_or("env-mock")
        .to_string()
}

fn ok(id: u64, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn error(id: u64, code: &str, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message },
    })
}
