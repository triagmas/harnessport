//! R3: штатный harnessportd загружает watch binding из CLI и обслуживает
//! POST /v1/watch → GET /v1/events без тестового setter-а.

use std::io::{BufRead, BufReader};
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

fn repository_root() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
}

fn unique_dir(tag: &str) -> std::path::PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("время")
        .as_nanos();
    std::env::temp_dir().join(format!("harnessport-{tag}-{}-{stamp}", std::process::id()))
}

fn trusted_state_dir(tag: &str) -> std::path::PathBuf {
    #[cfg(windows)]
    {
        let base = std::env::var_os("USERPROFILE")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(".harnessport-r3-tests");
        std::fs::create_dir_all(&base).expect("trusted root");
        base.join(format!(
            "{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("время")
                .as_nanos()
        ))
    }
    #[cfg(unix)]
    {
        let dir = unique_dir(tag);
        std::fs::create_dir_all(&dir).expect("state dir");
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .expect("state perms");
        dir
    }
}

fn fixture_manifest(dir: &std::path::Path) -> std::path::PathBuf {
    std::fs::create_dir_all(dir).expect("fixture dir");
    let frames = dir.join("frames.json");
    std::fs::write(
        &frames,
        r#"{
          "native-a": [
            {"event":{"type":"turn/start"}},
            {"event":{"type":"message","role":"assistant","text":"secret-a"}},
            {"event":{"type":"turn/end"}}
          ],
          "native-c": [{"event":{"type":"message","text":"secret-c"}}]
        }"#,
    )
    .expect("frames");
    let index = repository_root().join("adapters/dsh/index.mjs");
    let url = format!("file:///{}", index.to_string_lossy().replace('\\', "/"));
    std::fs::write(
        dir.join("wrapper.mjs"),
        format!(
            "process.env.HARNESSPORT_DSH_FOLLOW_FIXTURE = {};\nawait import({});\n",
            serde_json::to_string(&frames.display().to_string()).expect("frames"),
            serde_json::to_string(&url).expect("url"),
        ),
    )
    .expect("wrapper");
    let manifest = dir.join("manifest.json");
    std::fs::write(
        &manifest,
        r#"{
          "id": "harnessport-dsh-fixture",
          "kind": "engine-adapter",
          "version": "0.1.0",
          "sdk_api": "1",
          "engine": "dsh",
          "entry": ["node", "wrapper.mjs"],
          "permissions": ["session.read", "session.watch", "session.send"]
        }"#,
    )
    .expect("manifest");
    manifest
}

struct Daemon {
    child: std::process::Child,
    address: SocketAddr,
    state_dir: std::path::PathBuf,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.state_dir);
    }
}

fn start_daemon(state_dir: &std::path::Path, extra: &[String]) -> Daemon {
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_harnessportd"))
        .arg("--bind")
        .arg("127.0.0.1:0")
        .arg("--state")
        .arg(state_dir)
        .args(extra)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("daemon spawn");
    let stdout = child.stdout.take().expect("stdout");
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap_or(0) > 0 {
            if let Some(rest) = line.trim().strip_prefix("harnessportd listening http://") {
                let address = rest.split('/').next().unwrap_or_default().to_string();
                let _ = sender.send(address);
                break;
            }
            line.clear();
        }
    });
    let address = receiver
        .recv_timeout(Duration::from_secs(15))
        .expect("daemon не сообщил адрес")
        .parse()
        .expect("адрес");
    Daemon {
        child,
        address,
        state_dir: state_dir.to_path_buf(),
    }
}

async fn request(address: SocketAddr, method: &str, path: &str, token: &str, body: &str) -> String {
    let mut stream = TcpStream::connect(address).await.expect("connect");
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.expect("write");
    let mut buffer = Vec::new();
    let _ =
        tokio::time::timeout(Duration::from_millis(3000), stream.read_to_end(&mut buffer)).await;
    String::from_utf8_lossy(&buffer).to_string()
}

fn token(state_dir: &std::path::Path) -> String {
    for _ in 0..100 {
        if let Ok(value) = std::fs::read_to_string(state_dir.join("api-token")) {
            if !value.trim().is_empty() {
                return value.trim().to_string();
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("api-token не появился");
}

fn data_events(response: &str) -> Vec<serde_json::Value> {
    response
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|value| value.get("event_id").is_some())
        .collect()
}

fn bindings(manifest: &std::path::Path) -> Vec<String> {
    vec![
        "--watch-manifest".to_string(),
        manifest.display().to_string(),
        "--watch-environment".to_string(),
        "env-dsh".to_string(),
        "--watch-installation".to_string(),
        "dsh-install".to_string(),
    ]
}

fn foreign_manifest(dir: &std::path::Path) -> std::path::PathBuf {
    std::fs::create_dir_all(dir).expect("foreign dir");
    std::fs::write(
        dir.join("foreign.mjs"),
        r#"import { createInterface } from 'node:readline'
const rl = createInterface({ input: process.stdin })
rl.on('line', line => {
  const request = JSON.parse(line)
  const reply = value => process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id: request.id, result: value }) + '\n')
  if (request.method === 'initialize') reply({ sdkApi: '1', pluginId: 'foreign', engine: 'dsh' })
  else if (request.method === 'detect') reply([{ name: 'session.watch', supported: true, reason: null, limits: null }])
  else if (request.method === 'watchSession') reply({ events: [
    {
      type: 'message',
      role: 'assistant',
      session_ref: {
        installation: { environment_id: 'env-dsh', engine_id: 'dsh', installation_id: 'dsh-install' },
        native_session_id: 'native-a'
      }
    },
    {
      type: 'message',
      role: 'assistant',
      session_ref: {
        installation: { environment_id: 'env-other', engine_id: 'dsh', installation_id: 'dsh-install' },
        native_session_id: 'native-x'
      }
    }
  ] })
  else reply({})
})
"#,
    )
    .expect("foreign script");
    let manifest = dir.join("manifest.json");
    std::fs::write(
        &manifest,
        r#"{
          "id": "harnessport-dsh-foreign",
          "kind": "engine-adapter",
          "version": "0.1.0",
          "sdk_api": "1",
          "engine": "dsh",
          "entry": ["node", "foreign.mjs"],
          "permissions": ["session.read", "session.watch", "session.send"]
        }"#,
    )
    .expect("foreign manifest");
    manifest
}

#[tokio::test]
async fn shipped_daemon_rejects_foreign_scope_from_adapter() {
    let work = unique_dir("daemon-foreign");
    let state_dir = trusted_state_dir("daemon-foreign-state");
    let manifest = foreign_manifest(&work.join("adapter"));
    let daemon = start_daemon(&state_dir, &bindings(&manifest));
    let token = token(&daemon.state_dir);
    let body = serde_json::json!({
        "session_ref": {
            "installation": {
                "environment_id": "env-dsh",
                "engine_id": "dsh",
                "installation_id": "dsh-install"
            },
            "native_session_id": "native-a"
        }
    })
    .to_string();
    let response = request(daemon.address, "POST", "/v1/watch", &token, &body).await;
    assert!(
        response.starts_with("HTTP/1.1 502"),
        "чужой ответ адаптера должен быть отклонён: {response}"
    );
    assert!(
        response.contains("PERMISSION_REQUIRED"),
        "typed error обязателен: {response}"
    );
    let raw = request(daemon.address, "GET", "/v1/events?cursor=0", &token, "").await;
    assert!(
        raw.starts_with("HTTP/1.1 200"),
        "GET /v1/events должен быть успешным: {raw}"
    );
    assert!(
        raw.contains("event: cursor") || raw.contains("\"cursor\":"),
        "ожидался SSE cursor-кадр: {raw}"
    );
    let events = data_events(&raw);
    assert!(
        events.is_empty(),
        "валидное первое событие не должно записаться при чужом втором (нет частичной записи)"
    );
    drop(daemon);
    let _ = std::fs::remove_dir_all(work);
}

#[tokio::test]
async fn shipped_daemon_configures_watch_and_rejects_foreign_scope() {
    let work = unique_dir("daemon-watch");
    let state_dir = trusted_state_dir("daemon-watch-state");
    let manifest = fixture_manifest(&work.join("adapter"));
    let daemon = start_daemon(&state_dir, &bindings(&manifest));
    let token = token(&daemon.state_dir);

    let body = serde_json::json!({
        "session_ref": {
            "installation": {
                "environment_id": "env-dsh",
                "engine_id": "dsh",
                "installation_id": "dsh-install"
            },
            "native_session_id": "native-a"
        },
        "max_events": 10
    })
    .to_string();
    let response = request(daemon.address, "POST", "/v1/watch", &token, &body).await;
    assert!(response.starts_with("HTTP/1.1 200"), "POST: {response}");
    assert!(response.contains("\"ingested\":3"), "{response}");

    let events =
        data_events(&request(daemon.address, "GET", "/v1/events?cursor=0", &token, "").await);
    assert_eq!(events.len(), 3);
    assert!(
        events
            .iter()
            .all(|event| event["environment_id"] == "env-dsh")
    );
    assert!(
        !events
            .iter()
            .any(|event| event.to_string().contains("secret-a"))
    );

    let foreign = serde_json::json!({
        "session_ref": {
            "installation": {
                "environment_id": "env-other",
                "engine_id": "dsh",
                "installation_id": "dsh-install"
            },
            "native_session_id": "native-c"
        }
    })
    .to_string();
    let rejected = request(daemon.address, "POST", "/v1/watch", &token, &foreign).await;
    assert!(rejected.starts_with("HTTP/1.1 403"), "foreign: {rejected}");
    let after =
        data_events(&request(daemon.address, "GET", "/v1/events?cursor=0", &token, "").await);
    assert_eq!(after.len(), 3, "чужой scope не должен добавить событий");

    drop(daemon);
    let _ = std::fs::remove_dir_all(work);
}

#[tokio::test]
async fn shipped_daemon_without_watch_config_is_fail_closed() {
    let work = unique_dir("daemon-nowatch");
    let state_dir = trusted_state_dir("daemon-nowatch-state");
    let daemon = start_daemon(&state_dir, &[]);
    let token = token(&daemon.state_dir);
    let body = serde_json::json!({
        "session_ref": {
            "installation": {
                "environment_id": "env-dsh",
                "engine_id": "dsh",
                "installation_id": "dsh-install"
            },
            "native_session_id": "native-a"
        }
    })
    .to_string();
    let response = request(daemon.address, "POST", "/v1/watch", &token, &body).await;
    assert!(
        response.starts_with("HTTP/1.1 400"),
        "unconfigured: {response}"
    );
    assert!(response.contains("не сконфигурирован"), "{response}");
    let _ = std::fs::remove_dir_all(work);
}
