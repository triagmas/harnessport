//! Регрессия: child заполняет stderr до stdout, чтение не должно дедлочиться.

#![cfg(unix)]

use harnessport_environments::command::{CommandRunner, SystemCommandRunner};
use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

#[tokio::test]
async fn stderr_over_pipe_before_stdout_does_not_deadlock() {
    let script = "i=0; while [ $i -lt 200000 ]; do printf 'xxxxxxxxxxxxxxxxxxxxxxxxxxxx' >&2; i=$((i+1)); done; printf 'done\\n'";
    let argv: Vec<OsString> = vec!["-c".into(), script.into()];
    let output = SystemCommandRunner
        .run(
            Path::new("/bin/sh"),
            &argv,
            Duration::from_secs(10),
            16 * 1024 * 1024,
        )
        .await
        .expect("runner не должен таймаутиться");
    assert_eq!(output.status, 0);
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "done");
}

#[tokio::test]
async fn output_over_limit_is_typed_error_not_silent_status() {
    let script = "printf '%010000d' 0";
    let argv: Vec<OsString> = vec!["-c".into(), script.into()];
    let error = SystemCommandRunner
        .run(Path::new("/bin/sh"), &argv, Duration::from_secs(10), 64)
        .await
        .expect_err("лимит вывода должен быть ошибкой");
    assert_eq!(
        error.code,
        harnessport_protocol::errors::ErrorCode::EngineError,
        "{error:?}"
    );
}

#[tokio::test]
async fn exact_cap_is_allowed_and_one_over_is_error() {
    let argv: Vec<OsString> = vec![
        "-c".into(),
        "dd if=/dev/zero bs=1024 count=1 2>/dev/null".into(),
    ];
    let output = SystemCommandRunner
        .run(Path::new("/bin/sh"), &argv, Duration::from_secs(10), 1024)
        .await
        .expect("ровно лимит допустим");
    assert_eq!(output.stdout.len(), 1024);
    assert!(!output.truncated, "ровно лимит не считается усечением");

    let argv: Vec<OsString> = vec![
        "-c".into(),
        "dd if=/dev/zero bs=1024 count=2 2>/dev/null".into(),
    ];
    let error = SystemCommandRunner
        .run(Path::new("/bin/sh"), &argv, Duration::from_secs(10), 1024)
        .await
        .expect_err("больше лимита — ошибка");
    assert_eq!(
        error.code,
        harnessport_protocol::errors::ErrorCode::EngineError
    );
}
