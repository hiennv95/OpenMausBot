use axum::{Json, Router, http::HeaderMap, routing::post};
use serde_json::{Value, json};
use std::process::Stdio;
use std::time::Duration;
use tokio::{io::AsyncWriteExt, net::TcpListener, process::Command, time::timeout};

#[tokio::test]
async fn hook_forwards_current_token_and_exits_with_open_stdin() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let fixture = Router::new().route(
        "/api/internal/hook",
        post(|headers: HeaderMap, raw_body: String| async move {
            assert!(raw_body.contains(r#""tool_response":{"z":1,"a":2}"#));
            let body: Value = serde_json::from_str(&raw_body).unwrap();
            Json(json!({
                "hookSpecificOutput": {
                    "authorization": headers["authorization"].to_str().unwrap(),
                    "body": body
                }
            }))
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, fixture).await.unwrap() });
    let directory = tempfile::tempdir().unwrap();
    let token_path = directory.path().join("token");
    let mut command = Command::new(env!("CARGO_BIN_EXE_omb-backend"));
    command
        .arg("claude-hook")
        .env_clear()
        .env("OMB_HOOK_URL", url)
        .env("OMB_HOOK_TOKEN_FILE", &token_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for token in ["fixture-first", "fixture-second"] {
        std::fs::write(&token_path, format!("{token}\n")).unwrap();
        let mut child = command.spawn().unwrap();
        let input = r#"{"hook_event_name":"PreCompact","tool_response":{"z":1,"a":2}}"#;
        let payload: Value = serde_json::from_str(input).unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .await
            .unwrap();
        let output = timeout(Duration::from_secs(6), child.wait_with_output())
            .await
            .unwrap()
            .unwrap();
        assert!(output.status.success());
        assert!(output.stderr.is_empty());
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout).unwrap(),
            json!({"hookSpecificOutput": {
                "authorization": format!("Bearer {token}"),
                "body": {"event": "PreCompact", "payload": payload}
            }})
        );
    }
    #[cfg(unix)]
    {
        let link = directory.path().join("linked-token");
        std::os::unix::fs::symlink(&token_path, &link).unwrap();
        let mut child = command.env("OMB_HOOK_TOKEN_FILE", &link).spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(br#"{"hook_event_name":"PreCompact","tool_response":{"z":1,"a":2}}"#)
            .await
            .unwrap();
        let output = timeout(Duration::from_secs(6), child.wait_with_output())
            .await
            .unwrap()
            .unwrap();
        assert!(output.status.success());
        assert!(output.stdout.is_empty());
        command.env("OMB_HOOK_TOKEN_FILE", &token_path);
    }
    let mut child = command.env("OMB_HOOK_TIMEOUT_MS", "200").spawn().unwrap();
    let stdin = child.stdin.take().unwrap();
    let output = timeout(Duration::from_secs(2), child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stdout.is_empty());
    assert!(output.stderr.is_empty());
    drop(stdin);
    server.abort();
}
