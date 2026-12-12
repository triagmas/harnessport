//! Minimal isolated MCP fixture: stdio JSON-RPC, echo tool only.
//! No filesystem, network, shell or native agent access.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};

const MAX_FRAME: usize = 64 * 1024;

fn respond(id: &Value, payload: Value) {
    let mut line = serde_json::to_string(&json!({"jsonrpc": "2.0", "id": id, "result": payload}))
        .expect("json");
    line.push('\n');
    print!("{line}");
    std::io::stdout().flush().ok();
}

fn error(id: &Value, code: i64, message: &str) {
    let mut line = serde_json::to_string(&json!({
        "jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}
    }))
    .expect("json");
    line.push('\n');
    print!("{line}");
    std::io::stdout().flush().ok();
}

fn main() {
    let stdin = std::io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    loop {
        let mut line = Vec::new();
        loop {
            let buffer = match reader.fill_buf() {
                Ok(buffer) => buffer,
                Err(_) => return,
            };
            if buffer.is_empty() {
                return;
            }
            if let Some(position) = buffer.iter().position(|byte| *byte == b'\n') {
                if line.len() + position + 1 > MAX_FRAME {
                    return;
                }
                line.extend_from_slice(&buffer[..=position]);
                reader.consume(position + 1);
                break;
            }
            if line.len() + buffer.len() > MAX_FRAME {
                return;
            }
            let length = buffer.len();
            line.extend_from_slice(buffer);
            reader.consume(length);
        }
        let Ok(line) = String::from_utf8(line) else {
            error(&Value::Null, -32700, "parse error");
            continue;
        };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(request) = serde_json::from_str::<Value>(&line) else {
            error(&Value::Null, -32700, "parse error");
            continue;
        };
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let method = request.get("method").and_then(Value::as_str).unwrap_or("");
        match method {
            "initialize" => respond(
                &id,
                json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": {"tools": {"listChanged": false}},
                    "serverInfo": {"name": "harnessport-mcp-echo", "version": "r7"}
                }),
            ),
            "tools/list" => respond(
                &id,
                json!({"tools": [{
                    "name": "echo",
                    "description": "Echo bounded text",
                    "inputSchema": {
                        "type": "object",
                        "properties": {"text": {"type": "string", "maxLength": 4096}},
                        "required": ["text"],
                        "additionalProperties": false
                    }
                }]}),
            ),
            "tools/call" => {
                let params = request.get("params").cloned().unwrap_or(Value::Null);
                if params.get("name").and_then(Value::as_str) != Some("echo") {
                    error(&id, -32602, "unknown tool");
                    continue;
                }
                let arguments = params.get("arguments").cloned().unwrap_or(Value::Null);
                let object = arguments.as_object();
                let text = arguments.get("text").and_then(Value::as_str);
                if object.map(|item| item.len()) != Some(1)
                    || text.is_none()
                    || text.unwrap_or_default().is_empty()
                    || text.unwrap_or_default().len() > 4096
                {
                    error(&id, -32602, "invalid arguments");
                    continue;
                }
                respond(
                    &id,
                    json!({
                        "content": [{"type": "text", "text": text.unwrap_or_default()}],
                        "isError": false
                    }),
                );
            }
            _ => error(&id, -32601, "method not found"),
        }
    }
}
