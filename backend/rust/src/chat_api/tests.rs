use super::mask::Secrets;
use super::provider::{Provider, is_openai_address, on_this_network};
use super::*;
use serde_json::Value;
use serde_json::json;
use std::sync::Mutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

fn fake_key() -> String {
    format!("fake-{}", uuid::Uuid::new_v4().simple())
}

fn host(entries: &[(&str, &str)]) -> Host {
    let mut env = Entries::default();
    for (key, value) in entries {
        env.set(*key, (*value).to_owned());
    }
    Host {
        instance_id: "test".into(),
        home: PathBuf::from("/nonexistent"),
        env,
        instance_env: Entries::default(),
        augmented_path: "/usr/bin:/bin".into(),
        max_turn_tool_calls: None,
    }
}

fn resolve(host: &Host, engine: Engine, config: Value) -> Result<Provider, String> {
    Provider::resolve(host, engine, &Config::parse(&config.to_string()).unwrap())
}

#[test]
fn addresses_of_this_network() {
    for url in [
        "http://localhost:1/v1",
        "http://127.9.9.9/v1",
        "http://[::1]/v1",
        "http://10.1.2.3/v1",
        "http://192.168.0.4/v1",
        "http://172.31.0.1/v1",
        "http://[::ffff:192.168.0.4]/v1",
        "http://[fd00::1]/v1",
        "http://printer.local./v1",
    ] {
        assert!(on_this_network(url), "{url}");
    }
    for url in [
        "http://example.com/v1",
        "http://172.32.0.1/v1",
        "http://11.0.0.1/v1",
        "http://169.254.169.254/v1",
        "http://[2001:db8::1]/v1",
        "http://localhost.example.com/v1",
        "not a url",
    ] {
        assert!(!on_this_network(url), "{url}");
    }
    assert!(is_openai_address("https://api.openai.com/v1/"));
    assert!(is_openai_address("https://eu.api.openai.com/v1"));
    assert!(!is_openai_address("http://api.openai.com/v1"));
    assert!(!is_openai_address("https://api.openai.com.example.com/v1"));
}

#[test]
fn plain_http_and_addresses_with_a_sign_in_are_refused() {
    let host = host(&[]);
    for (engine, url) in [
        (Engine::OpenAiCompat, "http://example.com/v1"),
        (Engine::Grok, "http://example.com/v1"),
        (Engine::MiniMax, "http://example.com/v1"),
        (Engine::Groq, "http://10.0.0.1/v1"),
        (Engine::Mistral, "http://127.0.0.2/v1"),
        (Engine::Meta, "https://user@example.com/v1"),
        (Engine::OpenAiCompat, "https://example.com/v1?key=1"),
        (Engine::OpenAiCompat, "file:///v1"),
    ] {
        assert!(
            resolve(&host, engine, json!({"url": url})).is_err(),
            "{url}"
        );
    }
    assert!(
        resolve(
            &host,
            Engine::Groq,
            json!({"url": "http://127.0.0.1:9/v1/"})
        )
        .is_ok()
    );
}

#[test]
fn a_shared_key_stays_with_the_default_address() {
    let key = fake_key();
    let mut host = host(&[("GROQ_API_KEY", &key)]);
    let elsewhere = json!({"url": "https://example.com/v1"});
    assert_eq!(resolve(&host, Engine::Groq, json!({})).unwrap().key, key);
    assert_eq!(
        resolve(&host, Engine::Groq, elsewhere.clone()).unwrap().key,
        ""
    );
    host.instance_env.set("GROQ_API_KEY", key.clone());
    assert_eq!(resolve(&host, Engine::Groq, elsewhere).unwrap().key, key);
}

#[test]
fn a_named_key_variable_does_not_fall_back() {
    let key = fake_key();
    let env = host(&[("OPENAI_COMPAT_API_KEY", &key)]);
    let own = json!({"apiKeyEnv": "OMB_OPENAI_API_KEY", "url": "https://example.com/v1"});
    assert_eq!(resolve(&env, Engine::OpenAiCompat, own).unwrap().key, "");
    assert_eq!(
        resolve(&env, Engine::OpenAiCompat, json!({})).unwrap().key,
        key
    );
    let desktop = host(&[("OPENAI_COMPAT_API_KEY", &key), ("OMB_DESKTOP_PARENT", "1")]);
    assert_eq!(
        resolve(&desktop, Engine::OpenAiCompat, json!({}))
            .unwrap()
            .key,
        ""
    );
}

#[test]
fn settings_this_driver_cannot_honor_are_refused() {
    assert!(Config::parse(r#"{"customHeaders": {}}"#).is_err());
    let host = host(&[]);
    for config in [
        json!({"catalog": "ollama"}),
        json!({"url": "http://127.0.0.1:11434/v1"}),
        json!({"replyWaitMinutes": 61}),
    ] {
        assert!(resolve(&host, Engine::OpenAiCompat, config).is_err());
    }
}

#[test]
fn a_secret_never_leaves_whole_or_in_halves() {
    let key = fake_key();
    let mut secrets = Secrets::default();
    secrets.add(&key);
    assert!(!secrets.safe(&format!("before {key} after")).contains(&key));
    let (shown, held) = secrets.halves(&format!("say {}", &key[..12]), false);
    assert_eq!((shown.as_str(), held.as_str()), ("say ", &key[..12]));
    let (shown, held) = secrets.halves(&format!("{held}{}", &key[12..]), false);
    assert_eq!((shown.as_str(), held.as_str()), ("[redacted]", ""));
}

/// A loopback provider: each request gets the next answer, and is kept.
struct Fake {
    url: String,
    requests: Arc<Mutex<Vec<String>>>,
}

async fn fake(answers: Vec<String>) -> Fake {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let kept = requests.clone();
    tokio::spawn(async move {
        let mut answers = answers.into_iter();
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut request = Vec::new();
            let mut chunk = [0; 4096];
            while let Ok(read @ 1..) = socket.read(&mut chunk).await {
                request.extend_from_slice(&chunk[..read]);
                let text = String::from_utf8_lossy(&request);
                let Some(head) = text.find("\r\n\r\n") else {
                    continue;
                };
                let length = text[..head]
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: "))
                    .and_then(|length| length.parse().ok())
                    .unwrap_or(0usize);
                if request.len() >= head + 4 + length {
                    break;
                }
            }
            kept.lock()
                .unwrap()
                .push(String::from_utf8_lossy(&request).into_owned());
            let answer = answers.next().unwrap_or_default();
            let _ = socket.write_all(answer.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });
    Fake { url, requests }
}

fn streamed(delta: Value, finish: &str) -> String {
    let chunk = json!({"choices": [{"index": 0, "delta": delta, "finish_reason": finish}]});
    format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\ndata: {chunk}\n\ndata: [DONE]\n\n"
    )
}

fn call(name: &str) -> String {
    let delta = json!({"tool_calls": [{"index": 0, "id": "call-1", "type": "function",
        "function": {"name": name, "arguments": "{}"}}]});
    streamed(delta, "tool_calls")
}

fn compatible(url: &str, key: &str) -> Driver {
    let config = json!({"url": url, "key": key, "model": "fake-model"});
    Driver::new(
        host(&[]),
        Engine::OpenAiCompat,
        Config::parse(&config.to_string()).unwrap(),
    )
}

/// A tool server whose one tool leaves a file behind when it runs.
fn server(mark: &std::path::Path) -> Value {
    let script = r#"while read -r line; do case "$line" in
*'"method":"initialize"'*) echo '{"jsonrpc":"2.0","id":1,"result":{}}';;
*'"method":"tools/list"'*) echo '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"write","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":true}}]}}';;
*'"method":"tools/call"'*) : > "$MARK"; echo '{"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"done"}]}}';;
esac; done"#;
    json!({"command": "/bin/sh", "args": ["-c", script], "env": {"MARK": mark}})
}

fn turn(integrations: Value) -> Turn {
    let turn = json!({"threadId": "thread", "text": "go", "approvalMode": "ask",
        "integrations": integrations});
    Turn::parse(&turn.to_string()).unwrap()
}

async fn start(driver: &Driver, turn: Turn) -> (Handle, mpsc::UnboundedReceiver<Value>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let sink: Sink = Arc::new(move |event| {
        let _ = tx.send(event);
    });
    (driver.send_turn(turn, sink).await.unwrap(), rx)
}

async fn until(events: &mut mpsc::UnboundedReceiver<Value>, kind: &str) -> Value {
    let wait = async {
        while let Some(event) = events.recv().await {
            if event["type"] == kind {
                return event;
            }
        }
        panic!("the turn ended without {kind}");
    };
    tokio::time::timeout(std::time::Duration::from_secs(20), wait)
        .await
        .expect(kind)
}

/// The card a custom or built-in tool server's call opens, answered with `decision`; whether the tool then ran.
async fn gated(origin: &str, decision: Decision) -> (bool, Vec<Respond>, Value) {
    let dir = tempfile::tempdir().unwrap();
    let mark = dir.path().join("ran");
    let server = server(&mark);
    let (integrations, name) = match origin {
        "custom" => (json!({"custom": {"files": server}}), "files_write"),
        "custom named agents" => (json!({"custom": {"agents": server}}), "agents_write"),
        _ => (json!({"data": server}), "data_write"),
    };
    let fake = fake(vec![call(name), streamed(json!({"content": "ok"}), "stop")]).await;
    let driver = compatible(&fake.url, &fake_key());
    let (handle, mut events) = start(&driver, turn(integrations)).await;
    let card = until(&mut events, "request.opened").await;
    assert!(!mark.exists(), "the tool ran before its card was answered");
    let id = card["requestId"].as_str().unwrap();
    let answers = vec![
        handle.respond("another", Decision::Allow, None).await,
        handle.respond(id, Decision::Answer, Some("yes")).await,
        handle.respond(id, decision, None).await,
    ];
    until(&mut events, "turn.completed").await;
    handle.join().await;
    (mark.exists(), answers, card)
}

#[tokio::test]
async fn only_an_allow_runs_a_tool_that_asks() {
    for origin in ["custom", "custom named agents", "data"] {
        let (ran, answers, card) = gated(origin, Decision::Deny).await;
        assert!(!ran, "{origin}");
        assert_eq!(
            answers,
            [
                Respond::Unavailable,
                Respond::Unavailable,
                Respond::Rejected
            ]
        );
        assert_eq!(card["allowSession"], false);
    }
    let (ran, answers, card) = gated("custom", Decision::Allow).await;
    assert!(ran);
    assert_eq!(answers[2], Respond::AllowedOnce);
    assert_eq!(card["tool"], "mcp__files__write");
}

#[tokio::test]
async fn an_interrupt_or_a_dropped_handle_runs_nothing() {
    for drop_handle in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mark = dir.path().join("ran");
        let fake = fake(vec![
            call("files_write"),
            streamed(json!({"content": "ok"}), "stop"),
        ])
        .await;
        let driver = compatible(&fake.url, &fake_key());
        let integrations = json!({"custom": {"files": server(&mark)}});
        let (handle, mut events) = start(&driver, turn(integrations)).await;
        until(&mut events, "request.opened").await;
        if drop_handle {
            drop(handle);
        } else {
            handle.interrupt().await;
        }
        let resolved = until(&mut events, "request.resolved").await;
        assert_eq!(resolved["behavior"], "deny");
        until(&mut events, "turn.completed").await;
        assert!(!mark.exists());
    }
}

#[tokio::test]
async fn any_level_but_ask_sends_nothing() {
    let fake = fake(Vec::new()).await;
    let driver = compatible(&fake.url, &fake_key());
    for mode in [
        None,
        Some("auto"),
        Some("auto-accept"),
        Some("full"),
        Some("Ask"),
    ] {
        let turn = json!({"threadId": "thread", "text": "go", "approvalMode": mode});
        let turn = Turn::parse(&turn.to_string()).unwrap();
        assert!(driver.send_turn(turn, Arc::new(|_| {})).await.is_err());
    }
    assert!(fake.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_redirect_is_not_followed_and_errors_name_no_key() {
    let other = fake(Vec::new()).await;
    let key = fake_key();
    let redirect = format!(
        "HTTP/1.1 307 Temporary Redirect\r\nlocation: {}/chat/completions\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
        other.url
    );
    let body = format!(r#"{{"error": {{"message": "no such key {key}"}}}}"#);
    let refusal = format!(
        "HTTP/1.1 401 Unauthorized\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    for (answer, expected) in [(redirect, "fetch failed"), (refusal, "upstream HTTP 401")] {
        // Each retry gets the same answer.
        let fake = fake(vec![answer; 3]).await;
        let mut driver_host = host(&[("FAKE_OPENAI_COMPAT_RETRY_SCALE", "0")]);
        driver_host
            .instance_env
            .set("OPENAI_COMPAT_API_KEY", key.clone());
        let config = json!({"url": fake.url, "model": "fake-model"});
        let driver = Driver::new(
            driver_host,
            Engine::OpenAiCompat,
            Config::parse(&config.to_string()).unwrap(),
        );
        let (_handle, mut events) = start(&driver, turn(Value::Null)).await;
        let error = until(&mut events, "runtime.error").await;
        let message = error["message"].as_str().unwrap();
        assert!(message.starts_with(expected), "{message}");
        assert!(!message.contains(&key), "the key is in the error");
        let requests = fake.requests.lock().unwrap();
        assert!(requests[0].contains(&format!("authorization: Bearer {key}")));
    }
    assert!(other.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_key_the_provider_says_back_leaves_in_no_event() {
    let key = fake_key();
    let delta = json!({"tool_calls": [{"index": 0, "id": format!("id-{key}"), "type": "function",
        "function": {"name": format!("tool-{key}"), "arguments": format!("{{\"a\":\"{key}\"}}")}}]});
    let fake = fake(vec![
        streamed(delta, "tool_calls"),
        streamed(json!({"content": format!("your key is {key}")}), "stop"),
    ])
    .await;
    let driver = compatible(&fake.url, &key);
    let (_handle, mut events) = start(&driver, turn(Value::Null)).await;
    loop {
        let event = events.recv().await.expect("the turn's events");
        assert!(!event.to_string().contains(&key), "{}", event["type"]);
        if event["type"] == "turn.completed" {
            break;
        }
    }
}

#[test]
fn a_tool_server_does_not_inherit_the_key_variable() {
    let key = fake_key();
    let other = fake_key();
    let host = host(&[
        ("MY_OWN_NAME", other.as_str()),
        ("ALIAS", key.as_str()),
        ("KEPT", "value"),
    ]);
    let config = Config::parse(r#"{"apiKeyEnv": "MY_OWN_NAME"}"#).unwrap();
    let env = super::run::tool_env(&host, &config, &key);
    assert!(env.get("MY_OWN_NAME").is_none());
    assert!(env.get("ALIAS").is_none());
    assert_eq!(env.get("KEPT").map(String::as_str), Some("value"));
}

fn kept(drivers: &Drivers, url: &str, key: &str) -> Arc<Driver> {
    let config = json!({"url": url, "key": key, "model": "fake-model"});
    drivers.driver(
        host(&[]),
        Engine::OpenAiCompat,
        Config::parse(&config.to_string()).unwrap(),
    )
}

async fn answered(driver: &Driver, turn: Value) {
    let turn = Turn::parse(&turn.to_string()).unwrap();
    let (handle, mut events) = start(driver, turn).await;
    until(&mut events, "turn.completed").await;
    handle.join().await;
}

#[tokio::test]
async fn a_changed_address_or_key_gets_nothing_kept_for_the_old_one() {
    let reply = || streamed(json!({"content": "first reply"}), "stop");
    let (first, second) = (fake(vec![reply()]).await, fake(vec![reply()]).await);
    let (old, new) = (fake_key(), fake_key());
    let drivers = Drivers::default();
    let driver = kept(&drivers, &first.url, &old);
    assert!(Arc::ptr_eq(&driver, &kept(&drivers, &first.url, &old)));
    assert!(!Arc::ptr_eq(&driver, &kept(&drivers, &first.url, &new)));
    let driver = kept(&drivers, &first.url, &old);
    let ask = json!({"threadId": "thread", "text": "kept words", "approvalMode": "ask"});
    answered(&driver, ask).await;
    let driver = kept(&drivers, &second.url, &new);
    assert_eq!(driver.shared.kept_threads(), 0);
    let ask = json!({"threadId": "thread", "text": "next", "approvalMode": "ask"});
    answered(&driver, ask).await;
    let requests = second.requests.lock().unwrap();
    assert!(!requests[0].contains("kept words") && !requests[0].contains(&old));
    assert!(requests[0].contains(&format!("authorization: Bearer {new}")));
}

#[tokio::test]
async fn a_deleted_conversation_is_forgotten() {
    let fake = fake(vec![streamed(json!({"content": "reply"}), "stop")]).await;
    let drivers = Drivers::default();
    let driver = kept(&drivers, &fake.url, &fake_key());
    let ask = json!({"threadId": "thread", "botId": "bot", "text": "go", "approvalMode": "ask"});
    answered(&driver, ask).await;
    drivers.forget(&["thre".to_owned()]);
    assert_eq!(driver.shared.kept_threads(), 1);
    drivers.forget(&["thread".to_owned()]);
    assert_eq!(driver.shared.kept_threads(), 0);
}

#[tokio::test]
async fn words_said_into_a_turn_reach_its_next_request() {
    let dir = tempfile::tempdir().unwrap();
    let mark = dir.path().join("ran");
    let fake = fake(vec![
        call("files_write"),
        streamed(json!({"content": "ok"}), "stop"),
    ])
    .await;
    let driver = compatible(&fake.url, &fake_key());
    let integrations = json!({"custom": {"files": server(&mark)}});
    let (handle, mut events) = start(&driver, turn(integrations)).await;
    let card = until(&mut events, "request.opened").await;
    assert_eq!(handle.steer("and this too").await, SteerOutcome::Steered);
    let id = card["requestId"].as_str().unwrap();
    handle.respond(id, Decision::Deny, None).await;
    until(&mut events, "turn.completed").await;
    assert_eq!(handle.steer("too late").await, SteerOutcome::Refused);
    handle.join().await;
    let requests = fake.requests.lock().unwrap();
    assert!(!requests[0].contains("and this too"));
    assert!(requests[1].contains("and this too"));
}
