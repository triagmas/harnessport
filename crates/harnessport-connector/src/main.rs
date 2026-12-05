//! Environment-local connector: JSON-RPC 2.0 поверх stdio.
//!
//! Запуск: `harnessport-connector --stdio`. Никаких фоновых служб, сети и
//! доступа к файлам: только ответы на запросы и явный `environment.disconnect`.

use serde_json::{Value, json};
use std::io::Write;

const MAX_LINE: usize = 64 * 1024;
const METHODS: [&str; 4] = [
    "initialize",
    "environment.info",
    "environment.probe",
    "environment.disconnect",
];

fn response(id: &Value, result: Result<Value, (i64, String)>) -> Value {
    match result {
        Ok(value) => json!({"jsonrpc": "2.0", "id": id, "result": value}),
        Err((code, message)) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {"code": code, "message": message}
        }),
    }
}

#[cfg(test)]
fn handle(request: &Value) -> (Value, bool) {
    let (reply, stop, _) = handle_with_state(request, true);
    (reply, stop)
}

/// Scoped IPC: initialize обязателен до любых environment.* методов.
fn handle_with_state(request: &Value, initialized: bool) -> (Value, bool, bool) {
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    if request.get("jsonrpc").and_then(|value| value.as_str()) != Some("2.0") {
        return (
            response(&id, Err((-32600, "jsonrpc должен быть 2.0".to_string()))),
            false,
            initialized,
        );
    }
    let method = request
        .get("method")
        .and_then(|value| value.as_str())
        .unwrap_or_default();
    let params = request.get("params").cloned().unwrap_or(Value::Null);
    let reply = match method {
        "initialize" => {
            match params
                .get("protocolVersion")
                .and_then(|value| value.as_str())
            {
                None | Some("1") => response(
                    &id,
                    Ok(json!({
                        "protocolVersion": "1",
                        "methods": METHODS,
                    })),
                ),
                Some(other) => response(
                    &id,
                    Err((-32602, format!("protocolVersion {other} не поддерживается"))),
                ),
            }
        }
        _ if !initialized => {
            return (
                response(&id, Err((-32002, "initialize не выполнен".to_string()))),
                false,
                initialized,
            );
        }
        "environment.info" => response(
            &id,
            Ok(json!({
                "connector": "harnessport-connector",
                "version": env!("CARGO_PKG_VERSION"),
                "engineIds": ["dsh", "pi", "opencode", "codex"],
            })),
        ),
        "environment.probe" => {
            let engine = params
                .get("engineId")
                .and_then(|value| value.as_str())
                .unwrap_or_default();
            if !["dsh", "pi", "opencode", "codex"].contains(&engine) {
                response(&id, Err((-32602, "unknown engineId".to_string())))
            } else {
                response(&id, Ok(json!({"engineId": engine, "state": "unknown"})))
            }
        }
        "environment.disconnect" => response(&id, Ok(json!({"ok": true}))),
        _ => response(&id, Err((-32601, format!("unknown method {method}")))),
    };
    // Состояние меняется только при успешном initialize.
    let ok = reply.get("error").is_none();
    let next_initialized = initialized || (method == "initialize" && ok);
    (reply, method == "environment.disconnect", next_initialized)
}

fn respond(line: &str, initialized: bool) -> std::io::Result<(Value, bool, bool)> {
    let Ok(request) = serde_json::from_str::<Value>(line) else {
        return Ok((
            json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": {"code": -32700, "message": "parse error"}
            }),
            false,
            initialized,
        ));
    };
    Ok(handle_with_state(&request, initialized))
}

fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args != ["--stdio"] {
        eprintln!("harnessport-connector --stdio");
        std::process::exit(2);
    }
    use std::io::Read;
    let mut stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    let mut initialized = false;
    let mut pending: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 8192];
    let mut oversized = false;
    loop {
        let read = stdin.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        pending.extend_from_slice(&chunk[..read]);
        while let Some(position) = pending.iter().position(|byte| *byte == b'\n') {
            let frame: Vec<u8> = pending.drain(..=position).collect();
            if oversized {
                oversized = false;
                continue;
            }
            if frame.len() > MAX_LINE + 1 {
                // Полный кадр с newline тоже ограничен до обработки.
                let reply = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": {"code": -32700, "message": "frame too large"}
                });
                writeln!(stdout, "{reply}")?;
                stdout.flush()?;
                continue;
            }
            let line = String::from_utf8_lossy(&frame[..frame.len() - 1]);
            let (reply, stop, next_initialized) = respond(&line, initialized)?;
            initialized = next_initialized;
            writeln!(stdout, "{reply}")?;
            stdout.flush()?;
            if stop {
                return Ok(());
            }
        }
        if pending.len() > MAX_LINE {
            // Ограничение до аллокации: кадр без newline не растёт бесконечно.
            pending.clear();
            oversized = true;
            let reply = json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": {"code": -32700, "message": "frame too large"}
            });
            writeln!(stdout, "{reply}")?;
            stdout.flush()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initialize_lists_methods() {
        let (reply, stop) = handle(
            &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"1"}}),
        );
        assert!(!stop);
        assert_eq!(reply["result"]["protocolVersion"], "1");
        assert_eq!(
            reply["result"]["methods"]
                .as_array()
                .expect("methods")
                .len(),
            4
        );
    }

    #[test]
    fn unknown_method_is_error() {
        let (reply, stop) = handle(&json!({"jsonrpc":"2.0","id":2,"method":"exec","params":{}}));
        assert!(!stop);
        assert_eq!(reply["error"]["code"], -32601);
    }

    #[test]
    fn disconnect_stops_loop() {
        let (_reply, stop) =
            handle(&json!({"jsonrpc":"2.0","id":3,"method":"environment.disconnect"}));
        assert!(stop);
    }

    #[test]
    fn unknown_engine_is_rejected() {
        let (reply, _) = handle(
            &json!({"jsonrpc":"2.0","id":4,"method":"environment.probe","params":{"engineId":"bash"}}),
        );
        assert_eq!(reply["error"]["code"], -32602);
    }
}

#[cfg(test)]
mod scoped_ipc_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn environment_methods_require_initialize() {
        let (reply, stop, initialized) = handle_with_state(
            &json!({"jsonrpc":"2.0","id":1,"method":"environment.probe","params":{"engineId":"dsh"}}),
            false,
        );
        assert!(!stop);
        assert!(!initialized);
        assert_eq!(reply["error"]["code"], -32002);
    }

    #[test]
    fn wrong_jsonrpc_version_is_rejected() {
        let (reply, _, _) = handle_with_state(
            &json!({"jsonrpc":"1.0","id":2,"method":"initialize","params":{"protocolVersion":"1"}}),
            false,
        );
        assert_eq!(reply["error"]["code"], -32600);
    }

    #[test]
    fn failed_initialize_does_not_authorize_environment_methods() {
        let (reply, _, initialized) = handle_with_state(
            &json!({"jsonrpc":"2.0","id":9,"method":"initialize","params":{"protocolVersion":"9"}}),
            false,
        );
        assert_eq!(reply["error"]["code"], -32602);
        assert!(!initialized, "ошибка initialize не открывает scope");
        let (denied, _, _) = handle_with_state(
            &json!({"jsonrpc":"2.0","id":10,"method":"environment.info","params":{}}),
            initialized,
        );
        assert_eq!(denied["error"]["code"], -32002);
    }

    #[test]
    fn initialize_then_probe_is_allowed() {
        let (_, _, initialized) = handle_with_state(
            &json!({"jsonrpc":"2.0","id":3,"method":"initialize","params":{"protocolVersion":"1"}}),
            false,
        );
        assert!(initialized);
        let (reply, stop, _) = handle_with_state(
            &json!({"jsonrpc":"2.0","id":4,"method":"environment.probe","params":{"engineId":"dsh"}}),
            initialized,
        );
        assert!(!stop);
        assert_eq!(reply["result"]["engineId"], "dsh");
    }
}
