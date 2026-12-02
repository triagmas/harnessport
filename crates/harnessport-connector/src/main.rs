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

fn handle(request: &Value) -> (Value, bool) {
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let method = request
        .get("method")
        .and_then(|value| value.as_str())
        .unwrap_or_default();
    let params = request.get("params").cloned().unwrap_or(Value::Null);
    let reply = match method {
        "initialize" => response(
            &id,
            Ok(json!({
                "protocolVersion": "1",
                "methods": METHODS,
            })),
        ),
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
    (reply, method == "environment.disconnect")
}

fn respond(line: &str) -> std::io::Result<(Value, bool)> {
    let Ok(request) = serde_json::from_str::<Value>(line) else {
        return Ok((
            json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": {"code": -32700, "message": "parse error"}
            }),
            false,
        ));
    };
    Ok(handle(&request))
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
            let line = String::from_utf8_lossy(&frame[..frame.len() - 1]);
            let (reply, stop) = respond(&line)?;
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
        let (reply, stop) =
            handle(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}));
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
