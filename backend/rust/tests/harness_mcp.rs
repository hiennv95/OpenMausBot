#[path = "../src/test_upstream.rs"]
mod test_upstream;

use std::collections::BTreeMap;
use std::process::Command;
use std::sync::Arc;

use axum::body::Body;
use axum::http::Request;
use omb_backend::harness_mcp::{Harness, Json, Kind, StdioServer, router, serve};
use serde_json::{Value, json};
use tower::ServiceExt;

const BOT: &str = "harness-bot";
const THREAD: &str = "harness-thread";

/// The launch environment pinned Node gives the agents server on a plain Ask turn of the OSS desktop's MausBot.
fn ask_turn_env() -> BTreeMap<&'static str, &'static str> {
    BTreeMap::from([
        ("ELECTRON_RUN_AS_NODE", "1"),
        ("OMB_AGENTS_TOOL_BRIDGE", "0"),
        ("OMB_HARNESS_URL", "http://127.0.0.1:9"),
        ("OMB_BOT_ID", BOT),
        ("OMB_THREAD_ID", THREAD),
        ("OMB_COMMS_TOKEN", "unused"),
        ("OMB_SKILL_AUTHORING_ENABLED", "1"),
        ("OMB_SKILL_BURGER", "1"),
        ("OMB_MEMORY_ENABLED", "1"),
        ("OMB_SHARED_COMPUTERS_ENABLED", "0"),
        ("OMB_CLOUD_HOME", "0"),
        ("OMB_TEAM_PEOPLE", "0"),
        ("OMB_TEAM_BOARD", "0"),
        ("OMB_ROOM", "0"),
        ("OMB_VOICE_NOTES", "0"),
        ("OMB_SPEECH", "1"),
        ("OMB_X_RESEARCH", "0"),
        ("OMB_RESEARCH", "0"),
        ("OMB_CHIEF_OF_STAFF", "1"),
        ("OMB_MAUSBOT", "1"),
        ("OMB_TEAMMATE_SKILLS", "1"),
        ("OMB_IMAGE_GENERATION", "1"),
        ("OMB_VIDEO_GENERATION", "1"),
        ("OMB_MEETINGS", "0"),
        ("OMB_APP_HOSTING", "0"),
        ("OMB_COMPUTER_SELECTION", "1"),
        ("OMB_LOCAL_VM", "0"),
        ("OMB_TOOLS_OFF", ""),
        ("OMB_AGENTS_DEFER_TOOLS", "1"),
    ])
}

fn profiles() -> BTreeMap<&'static str, BTreeMap<&'static str, &'static str>> {
    let ask = ask_turn_env();
    let with = |changes: &[(&'static str, &'static str)]| {
        let mut env = ask.clone();
        env.extend(changes.iter().copied());
        env
    };
    BTreeMap::from([
        ("ask-turn", ask.clone()),
        (
            "teammate",
            with(&[
                ("OMB_CHIEF_OF_STAFF", "0"),
                ("OMB_MAUSBOT", "0"),
                ("OMB_SKILL_AUTHORING_ENABLED", "0"),
            ]),
        ),
        (
            "chief-without-teammate-skills",
            with(&[("OMB_TEAMMATE_SKILLS", "0")]),
        ),
        (
            "cloud-home-sharing",
            with(&[
                ("OMB_CLOUD_HOME", "1"),
                ("OMB_SHARED_COMPUTERS_ENABLED", "1"),
                ("OMB_VOICE_NOTES", "1"),
            ]),
        ),
        (
            "room-thread",
            with(&[("OMB_ROOM", "1"), ("OMB_COMPUTER_SELECTION", "0")]),
        ),
        (
            "tools-off",
            with(&[("OMB_TOOLS_OFF", "pages,images,unknown,meetings")]),
        ),
        (
            "everything-on",
            with(&[
                ("OMB_TEAM_PEOPLE", "1"),
                ("OMB_TEAM_BOARD", "1"),
                ("OMB_X_RESEARCH", "1"),
                ("OMB_RESEARCH", "1"),
                ("OMB_MEETINGS", "1"),
                ("OMB_APP_HOSTING", "1"),
                ("OMB_SHARED_COMPUTERS_ENABLED", "1"),
                ("OMB_LOCAL_VM", "1"),
            ]),
        ),
        (
            "x-only-research-no-defer",
            with(&[
                ("OMB_X_RESEARCH", "1"),
                ("OMB_AGENTS_DEFER_TOOLS", "0"),
                ("OMB_SPEECH", "0"),
            ]),
        ),
        (
            "watcher-without-burgers-or-memory",
            with(&[
                ("OMB_BOT_ID", "f08dd8e3-f942-4eb4-8783-df32b26b88a4"),
                ("OMB_SKILL_BURGER", "0"),
                ("OMB_MEMORY_ENABLED", "0"),
                ("OMB_CHIEF_OF_STAFF", "0"),
            ]),
        ),
    ])
}

fn frames() -> Vec<Value> {
    vec![
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "initialize"}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "initialize", "params": {"protocolVersion": null}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": "p", "method": "ping"}),
        json!({"jsonrpc": "2.0", "id": 4, "method": "tools/list"}),
        json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "nope", "arguments": {}}}),
        json!({"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {"name": "x_post"}}),
        json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {}}),
        json!({"jsonrpc": "2.0", "id": 8, "method": "resources/list"}),
        Value::String("not json".into()),
        json!({"jsonrpc": "2.0", "method": "tools/list"}),
    ]
}

fn data_frames() -> Vec<Value> {
    vec![
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "resources/list"}),
    ]
}

fn timeout_failure(command: &str) -> Value {
    json!({"event": "PostToolUseFailure", "payload": {
        "hook_event_name": "PostToolUseFailure", "tool_name": "Bash", "tool_input": {"command": command},
        "error": "Command timed out after 2m 0s",
    }})
}

fn probes() -> Vec<Value> {
    let list = json!({"method": "tools/list"});
    let data = "/api/internal/data/mcp";
    let hook = "/api/internal/hook";
    let mut probes = vec![
        json!({"path": data, "token": "none", "body": list}),
        json!({"path": data, "token": "forged", "body": list}),
        json!({"path": data, "token": "lowercase", "body": list}),
        json!({"path": data, "token": "data", "body": list}),
        json!({"path": data, "token": "agents", "body": list}),
        json!({"path": data, "token": "phone", "body": list}),
        json!({"path": data, "token": "hooks", "body": list}),
        json!({"path": hook, "token": "data", "body": {"event": "PreCompact"}}),
        json!({"path": "/api/internal/phone/claim", "token": "agents", "body": {}}),
        json!({"path": format!("{data}?botId=someone-else"), "token": "data", "body": list}),
        json!({"path": format!("{data}?self=someone-else"), "token": "data", "body": list}),
        json!({"path": format!("{data}?fromThreadId=elsewhere"), "token": "data", "body": list}),
        json!({"path": data, "token": "data", "body": {"method": "tools/list", "botId": "someone-else"}}),
        json!({"path": data, "token": "data", "body": {"method": "tools/list", "fromBotId": 7}}),
        json!({"path": data, "token": "data", "body": {"method": "tools/list", "threadId": "elsewhere"}}),
        json!({"path": data, "token": "data", "body": {"method": "tools/list", "fromThreadId": null}}),
        json!({"path": data, "token": "data", "rawBody": "{not json"}),
        json!({"path": data, "token": "data", "bytes": 1_000_001}),
        json!({"path": hook, "token": "hooks", "body": {"event": "SessionStart", "payload": {"source": "startup"}, "threadId": "elsewhere"}}),
    ];
    for body in [
        timeout_failure("find / -name notes.txt"),
        timeout_failure("cd x && sudo find / -type f"),
        timeout_failure("npm run build"),
        json!({"event": "PostToolUseFailure", "payload": {"tool_name": "Read", "error": "Command timed out after 1s"}}),
        json!({"event": "PostToolUseFailure", "payload": {"tool_name": "Bash", "error": "exit 1"}}),
        json!({"event": "SessionStart", "payload": {"source": "startup"}}),
        json!({"event": "SessionStart", "payload": {"source": 3}}),
        json!({"event": "SessionStart", "payload": []}),
        json!({"event": "Notification", "payload": {}}),
        json!({"payload": {}}),
        json!({"event": "PostToolUse", "payload": {"tool_response": "x"}}),
        json!({"event": "PostToolUse", "payload": {"tool_use_id": "toolu_1"}}),
    ] {
        probes.push(json!({"path": hook, "token": "hooks", "body": body}));
    }
    probes
}

fn ended() -> Vec<Value> {
    vec![
        json!({"path": "/api/internal/data/mcp", "token": "data", "body": {"method": "tools/list"}}),
        json!({"path": "/api/internal/hook", "token": "hooks", "body": timeout_failure("npm run build")}),
        json!({"method": "GET", "path": "/api/internal/agents", "token": "agents"}),
        json!({"path": "/api/internal/phone/claim", "token": "phone", "body": {}}),
        json!({"path": "/api/internal/data/mcp", "token": "hooks", "body": {"method": "tools/list"}}),
        json!({"path": "/api/internal/hook", "token": "hooks", "body": {"event": "PostToolUse", "payload": {}}}),
        json!({"path": "/api/internal/hook", "token": "hooks", "body": {"event": "PreCompact", "botId": "someone-else"}}),
    ]
}

fn ordered(text: &str) -> String {
    let parsed: Json = serde_json::from_str(text).unwrap_or_else(|error| panic!("{error}: {text}"));
    serde_json::to_string(&parsed).unwrap()
}

fn stdio_lines(server: StdioServer, env: &BTreeMap<&str, &str>, frames: &[Value]) -> Vec<String> {
    let mut input = String::new();
    for frame in frames {
        match frame {
            Value::String(raw) => input.push_str(raw),
            other => input.push_str(&other.to_string()),
        }
        input.push('\n');
    }
    let mut out = Vec::new();
    serve(
        server,
        &|name| env.get(name).map(|value| (*value).to_owned()),
        input.as_bytes(),
        &mut out,
    )
    .expect("stdio session");
    String::from_utf8(out)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

struct Rust {
    harness: Arc<Harness>,
    generation: String,
    tokens: BTreeMap<&'static str, Option<String>>,
}

impl Rust {
    fn new() -> Self {
        let harness = Arc::new(Harness::new(|id| id == BOT));
        let generation = harness.capabilities.begin_turn(THREAD);
        let mint = |kind| {
            let token = harness
                .capabilities
                .mint(BOT, THREAD, &generation, kind)
                .unwrap();
            Some(format!("Bearer {token}"))
        };
        let data = mint(Kind::Data);
        let lowercase = data
            .as_ref()
            .map(|bearer| bearer.replacen("Bearer", "bearer", 1));
        let tokens = BTreeMap::from([
            ("none", None),
            ("forged", Some(format!("Bearer {}", "ab".repeat(32)))),
            ("lowercase", lowercase),
            ("data", data),
            ("agents", mint(Kind::Agents)),
            ("phone", mint(Kind::Phone)),
            ("hooks", mint(Kind::Hooks)),
        ]);
        Self {
            harness,
            generation,
            tokens,
        }
    }

    async fn probe(&self, probe: &Value) -> Value {
        let method = probe["method"].as_str().unwrap_or("POST");
        let mut request = Request::builder()
            .method(method)
            .uri(probe["path"].as_str().unwrap())
            .header("content-type", "application/json");
        if let Some(Some(bearer)) = self.tokens.get(probe["token"].as_str().unwrap()) {
            request = request.header("authorization", bearer);
        }
        let body = if method == "GET" {
            String::new()
        } else if let Some(bytes) = probe["bytes"].as_u64() {
            "x".repeat(bytes as usize)
        } else if let Some(raw) = probe["rawBody"].as_str() {
            raw.to_owned()
        } else {
            probe.get("body").cloned().unwrap_or(json!({})).to_string()
        };
        let response = router(Arc::clone(&self.harness))
            .oneshot(request.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        let status = response.status().as_u16();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        json!({"status": status, "body": ordered(std::str::from_utf8(&bytes).unwrap())})
    }
}

fn node_answers(answers: &Value) -> Vec<Value> {
    answers
        .as_array()
        .unwrap()
        .iter()
        .map(|answer| json!({"status": answer["status"], "body": ordered(answer["body"].as_str().unwrap())}))
        .collect()
}

const NOT_PORTED: &str = "has not been ported to the Rust backend";

/// Answers matched by request id, since pinned Node answers a call that waits on the harness after later requests.
/// A call to a listed tool is answered by Rust as not ported; Node's answer to it needs a live harness and is skipped.
fn same_lines(label: &str, node: &Value, rust: &[String]) -> usize {
    let by_id = |lines: Vec<&str>| -> BTreeMap<String, String> {
        lines
            .into_iter()
            .map(|line| {
                let parsed: Value = serde_json::from_str(line).unwrap();
                (
                    parsed.get("id").map_or("none".to_owned(), Value::to_string),
                    line.to_owned(),
                )
            })
            .collect()
    };
    let node = by_id(
        node.as_array()
            .unwrap()
            .iter()
            .map(|line| line.as_str().unwrap())
            .collect(),
    );
    let rust = by_id(rust.iter().map(String::as_str).collect());
    assert_eq!(
        node.keys().collect::<Vec<_>>(),
        rust.keys().collect::<Vec<_>>(),
        "{label}: answered ids"
    );
    let mut compared = 0;
    for (id, rust) in &rust {
        if rust.contains(NOT_PORTED) {
            assert!(
                !node[id].contains("\"code\":-32602"),
                "{label}: Node refuses {id} as unknown: {}",
                node[id]
            );
            continue;
        }
        assert_eq!(&node[id], rust, "{label}: answer to {id} differs");
        compared += 1;
    }
    compared
}

/// A data-proxy session of the pinned harness-mcp-proxy.ts against `url`: one answer per frame, as answered.
fn pinned_data_proxy(url: &str, token: &str, frames: &[Value]) -> Vec<String> {
    use std::io::{BufRead, BufReader, Write};
    let mut child = Command::new("node")
        // The proxy runs only as the main module, which Node checks against its resolved path.
        .arg(
            std::fs::canonicalize(test_upstream::root().join("server/harness-mcp-proxy.ts"))
                .unwrap(),
        )
        .arg("data")
        .current_dir(test_upstream::root())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("OMB_MCP_TOKEN_DATA", token)
        .env("OMB_HARNESS_URL", url)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for frame in frames {
        writeln!(stdin, "{frame}").unwrap();
    }
    writeln!(
        stdin,
        "{}",
        json!({"jsonrpc": "2.0", "id": "oracle-end", "method": "ping"})
    )
    .unwrap();
    let mut lines = Vec::new();
    for line in BufReader::new(child.stdout.take().unwrap()).lines() {
        let line = line.unwrap();
        if !line.contains("\"oracle-end\"") {
            lines.push(line);
        }
        if lines.len() == frames.len() {
            break;
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    lines
}

#[tokio::test]
async fn mounted_servers_and_internal_routes_match_pinned_node() {
    let scenarios = tempfile::NamedTempFile::new().unwrap();
    let profiles = profiles();
    let mut frames_with_end = frames();
    frames_with_end.push(json!({"jsonrpc": "2.0", "id": "oracle-end", "method": "ping"}));
    std::fs::write(
        scenarios.path(),
        json!({"profiles": profiles, "frames": frames(), "dataFrames": data_frames(), "probes": probes(), "ended": ended()})
            .to_string(),
    )
    .unwrap();
    let output = Command::new("node")
        .arg(test_upstream::root().join("backend/rust/tests/fixtures/harness-mcp-oracle.mjs"))
        .arg(scenarios.path())
        .output()
        .expect("run the pinned harness oracle with Node 24 or newer");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let node: Value = serde_json::from_slice(&output.stdout).expect("oracle JSON");
    assert_eq!(node["mcpServers"], json!(["agents", "phone", "data"]));

    for (name, env) in &profiles {
        let mut rust = stdio_lines(StdioServer::Agents, env, &frames_with_end);
        rust.pop();
        same_lines(
            &format!("agents {name}"),
            &node["stdio"]["agents"][name],
            &rust,
        );
    }
    let mut phone = stdio_lines(StdioServer::Phone, &BTreeMap::new(), &frames_with_end);
    phone.pop();
    same_lines("phone", &node["stdio"]["phone"], &phone);

    let rust = Rust::new();
    let live = node_answers(&node["live"]);
    for (index, probe) in probes().iter().enumerate() {
        assert_eq!(
            rust.probe(probe).await,
            live[index],
            "live probe {index}: {probe}"
        );
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server =
        tokio::spawn(axum::serve(listener, router(Arc::clone(&rust.harness))).into_future());
    let token = rust.tokens["data"]
        .as_deref()
        .unwrap()
        .trim_start_matches("Bearer ")
        .to_owned();
    let proxied =
        tokio::task::spawn_blocking(move || pinned_data_proxy(&url, &token, &data_frames()))
            .await
            .unwrap();
    server.abort();
    same_lines("data proxy", &node["dataProxy"], &proxied);

    rust.harness.capabilities.end_turn(THREAD, &rust.generation);
    let hooks = rust.tokens["hooks"]
        .as_deref()
        .unwrap()
        .trim_start_matches("Bearer ");
    rust.harness.capabilities.remember_late_tool_results(
        BOT,
        THREAD,
        hooks,
        vec!["held-bash-call".to_owned()],
    );
    let after = node_answers(&node["after"]);
    for (index, probe) in ended().iter().enumerate() {
        assert_eq!(
            rust.probe(probe).await,
            after[index],
            "ended probe {index}: {probe}"
        );
    }
}

#[test]
fn the_release_binary_serves_the_ask_turn_agents_list() {
    use std::io::Write;
    let mut child = Command::new(env!("CARGO_BIN_EXE_omb-backend"))
        .args(["mcp", "agents"])
        .env_clear()
        .envs(ask_turn_env())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(
        child.stdin.take().unwrap(),
        "{}",
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})
    )
    .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let in_process = stdio_lines(
        StdioServer::Agents,
        &ask_turn_env(),
        &[json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})],
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim_end(),
        in_process[0]
    );
}

#[cfg(unix)]
#[tokio::test]
async fn native_claude_hook_requires_the_turns_hook_capability() {
    use std::process::Stdio;
    use std::time::Duration;

    use tokio::io::AsyncWriteExt;

    let fixture = Rust::new();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = router(fixture.harness.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let directory = tempfile::tempdir().unwrap();
    let token_path = directory.path().join("hook-token");
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_omb-backend"));
    command
        .arg("claude-hook")
        .env_clear()
        .env("OMB_HOOK_URL", format!("http://{address}"))
        .env("OMB_HOOK_TOKEN_FILE", &token_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut outputs = Vec::new();
    for capability in ["data", "hooks", "hooks"] {
        let bearer = fixture.tokens[capability].as_deref().unwrap();
        if capability == "data" {
            std::fs::write(&token_path, bearer.strip_prefix("Bearer ").unwrap()).unwrap();
        } else if outputs.len() == 1 {
            assert_eq!(
                fixture
                    .harness
                    .capabilities
                    .write_turn_hook_token(BOT, THREAD, &fixture.generation, &directory,)
                    .unwrap(),
                token_path,
            );
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&token_path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let mut child = command.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(
                timeout_failure("npm run build")["payload"]
                    .to_string()
                    .as_bytes(),
            )
            .await
            .unwrap();
        let output = tokio::time::timeout(Duration::from_secs(6), child.wait_with_output())
            .await
            .unwrap()
            .unwrap();
        assert!(output.status.success());
        assert!(output.stderr.is_empty());
        outputs.push(output.stdout);
        if capability == "hooks" {
            fixture
                .harness
                .capabilities
                .end_turn(THREAD, &fixture.generation);
        }
    }
    assert!(outputs[0].is_empty());
    let reply: Value = serde_json::from_slice(&outputs[1]).unwrap();
    assert_eq!(
        reply["hookSpecificOutput"]["hookEventName"],
        "PostToolUseFailure"
    );
    assert!(outputs[2].is_empty());
    server.abort();
}
