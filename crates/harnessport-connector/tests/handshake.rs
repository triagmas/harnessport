//! Production handshake с собственным helper-процессом.

use harnessport_environments::wsl::ConnectorSession;

#[tokio::test]
async fn initialize_handshake_with_real_helper() {
    let binary = env!("CARGO_BIN_EXE_harnessport-connector");
    let child = tokio::process::Command::new(binary)
        .arg("--stdio")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn helper");
    let mut session = ConnectorSession::new(
        child,
        harnessport_protocol::identity::EnvironmentId::new("env-test").expect("id"),
    );
    let info = session.initialize().await.expect("handshake");
    assert_eq!(info["result"]["protocolVersion"], "1");
    assert_eq!(
        info["result"]["methods"].as_array().expect("methods").len(),
        4
    );
    session.disconnect().await.expect("disconnect");
}

#[tokio::test]
async fn helper_scope_rejects_unknown_engine_over_stdio() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let binary = env!("CARGO_BIN_EXE_harnessport-connector");
    let mut child = tokio::process::Command::new(binary)
        .arg("--stdio")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn");
    let mut stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    let mut lines = tokio::io::BufReader::new(stdout).lines();
    stdin
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":0,\"method\":\"initialize\",\"params\":{}}\n")
        .await
        .expect("write init");
    let init = lines
        .next_line()
        .await
        .expect("read init")
        .expect("init line");
    assert!(init.contains("protocolVersion"), "{init}");
    stdin
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"environment.probe\",\"params\":{\"engineId\":\"bash\"}}\n")
        .await
        .expect("write");
    let line = lines.next_line().await.expect("read").expect("line");
    assert!(line.contains("-32602"), "{line}");
    let _ = child.kill().await;
}

#[tokio::test]
async fn oversized_complete_frame_is_rejected_before_processing() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let binary = env!("CARGO_BIN_EXE_harnessport-connector");
    let mut child = tokio::process::Command::new(binary)
        .arg("--stdio")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn");
    let mut stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    let mut lines = tokio::io::BufReader::new(stdout).lines();
    let huge = format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":\"{}\"}}\n",
        "x".repeat(70 * 1024)
    );
    stdin.write_all(huge.as_bytes()).await.expect("write huge");
    let reply = lines.next_line().await.expect("read").expect("line");
    assert!(reply.contains("frame too large"), "{reply}");
    stdin
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"initialize\",\"params\":{}}\n")
        .await
        .expect("write init");
    let init = lines.next_line().await.expect("read init").expect("init");
    assert!(init.contains("protocolVersion"), "{init}");
    let _ = child.kill().await;
}
