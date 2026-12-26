use super::*;

fn turn(extra: Value) -> Turn {
    let mut turn = json!({"threadId": "t", "text": "hello", "approvalMode": "ask", "cwd": "/work"});
    for (key, value) in extra.as_object().into_iter().flatten() {
        turn[key] = value.clone();
    }
    Turn::parse(&turn.to_string()).expect("turn")
}

fn engine(kind: &str) -> Engine {
    Engine::from_kind(kind).expect("engine")
}

fn line(value: Value) -> String {
    value.to_string()
}

/// The replies an agent gives up to the prompt of a new session, by request id.
fn opening(kind: &str) -> Vec<String> {
    let session = json!({
        "sessionId": "s",
        "modes": {"availableModes": [{"id": "ask"}], "currentModeId": "ask"},
        "configOptions": [{"id": "mode", "currentValue": "default"}],
    });
    let mut lines = vec![line(
        json!({"id": 1, "result": {"authMethods": [{"id": "cached_token"}]}}),
    )];
    let mut id = 2;
    if kind == "grokAgent" {
        lines.push(line(json!({"id": id, "result": {}})));
        id += 1;
    }
    lines.push(line(json!({"id": id, "result": session})));
    lines
}

fn permission(options: Value) -> String {
    line(
        json!({"jsonrpc": "2.0", "id": "ask-1", "method": "session/request_permission", "params": {
            "sessionId": "s",
            "toolCall": {"toolCallId": "c1", "kind": "execute", "title": "ls", "rawInput": {"command": "ls"}},
            "options": options,
        }}),
    )
}

fn every_option() -> Value {
    json!([
        {"optionId": "forever", "kind": "allow_always"},
        {"optionId": "once", "kind": "allow_once"},
        {"optionId": "no", "kind": "reject_once"},
    ])
}

fn answer(writes: &[Value]) -> Option<&Value> {
    writes.iter().find(|write| write["id"] == "ask-1")
}

fn prompted(kind: &str, then: &str, decision: Option<Decision>) -> (Vec<Value>, Vec<Value>) {
    let mut lines = opening(kind);
    if kind == "geminiAgent" {
        lines.truncate(2);
    }
    lines.push(then.to_owned());
    replay_output(engine(kind), turn(json!({})), &lines.join("\n"), decision)
}

#[test]
fn a_permission_request_waits_for_the_person() {
    let (events, writes) = prompted("geminiAgent", &permission(every_option()), None);
    assert!(answer(&writes).is_none());
    let card = events
        .iter()
        .find(|e| e["type"] == "request.opened")
        .expect("card");
    assert_eq!(card["requestType"], "permission");
    assert_eq!(card["tool"], "shell");
    assert_eq!(card["command"], json!({"command": "ls", "cwd": "/work"}));
    assert!(card.get("allowSession").is_none());
}

#[test]
fn allowing_grants_this_call_only() {
    let (_, writes) = prompted(
        "geminiAgent",
        &permission(every_option()),
        Some(Decision::Allow),
    );
    let reply = answer(&writes).expect("reply");
    assert_eq!(reply["result"]["outcome"]["optionId"], "once");
    let (_, writes) = prompted(
        "geminiAgent",
        &permission(every_option()),
        Some(Decision::Deny),
    );
    assert_eq!(
        answer(&writes).expect("reply")["result"]["outcome"]["optionId"],
        "no"
    );
}

#[test]
fn a_request_offering_only_a_saved_grant_is_cancelled() {
    let options = json!([{"optionId": "forever", "kind": "allow_always"}]);
    let (events, writes) = prompted("geminiAgent", &permission(options), None);
    assert_eq!(
        answer(&writes).expect("reply")["result"]["outcome"]["outcome"],
        "cancelled"
    );
    assert!(events.iter().all(|e| e["type"] != "request.opened"));
}

#[test]
fn unknown_and_file_requests_are_refused() {
    for (method, code) in [
        ("terminal/create", -32601),
        ("elicitation/create", -32601),
        ("_x.ai/ask_user_question", -32601),
        ("fs/read_text_file", -32602),
        ("fs/write_text_file", -32602),
    ] {
        let request = line(
            json!({"id": "ask-1", "method": method, "params": {"path": "/work/a", "content": "x"}}),
        );
        let (_, writes) = prompted("geminiAgent", &request, Some(Decision::Allow));
        let reply = answer(&writes).expect("reply");
        assert_eq!(reply["error"]["code"], code, "{method}");
        assert!(reply.get("result").is_none());
    }
}

#[test]
fn a_request_before_the_prompt_is_cancelled() {
    let (events, writes) = replay_output(
        engine("geminiAgent"),
        turn(json!({})),
        &permission(every_option()),
        Some(Decision::Allow),
    );
    assert_eq!(
        answer(&writes).expect("reply")["result"]["outcome"]["outcome"],
        "cancelled"
    );
    assert!(events.iter().all(|e| e["type"] != "request.opened"));
}

#[test]
fn a_command_named_two_ways_or_outside_an_absolute_folder_is_not_exact() {
    for input in [
        json!({"command": "ls", "CommandLine": "rm -r ."}),
        json!({"command": "ls", "cwd": "relative"}),
        json!({"command": "ls", "cwd": "/a", "workdir": "/b"}),
    ] {
        let params = json!({"toolCall": {"kind": "execute", "rawInput": input}, "options": []});
        let card = permission::card(&params, &params["toolCall"], "/work");
        assert!(card.event.get("command").is_none(), "{input}");
    }
}

#[test]
fn a_card_masks_a_credential() {
    let secret = format!("sk-ant-{}", "a1".repeat(20));
    let params = json!({"toolCall": {"kind": "execute", "rawInput": {"command": format!("echo {secret}")}}, "options": []});
    let card = permission::card(&params, &params["toolCall"], "/work");
    assert!(
        !card.event["summary"]
            .as_str()
            .unwrap_or_default()
            .contains(&secret)
    );
}

#[test]
fn a_dialled_up_approval_level_and_an_unasking_engine_are_refused() {
    for mode in [json!("full"), json!("auto"), json!("edits"), Value::Null] {
        let driver = driver("geminiAgent", false);
        let refused = start(&driver, turn(json!({"approvalMode": mode})));
        assert!(refused.contains("Ask level"), "{refused}");
    }
    for kind in ["customAcp", "ompAgent", "opencodeGo", "pi"] {
        let refused = start(&driver(kind, false), turn(json!({})));
        assert!(refused.contains("without asking"), "{kind}: {refused}");
    }
    let refused = start(
        &driver("geminiAgent", false),
        turn(json!({"model": "ollama::x"})),
    );
    assert!(refused.contains("local model"));
}

#[test]
fn unsupported_turn_fields_and_integrations_are_refused() {
    for extra in [
        json!({"images": [{"data": "x"}]}),
        json!({"systemStable": "a"}),
        json!({"integrations": {"custom": {}}}),
        json!({"integrations": {"localComputer": {}}}),
        json!({"allowedTools": []}),
    ] {
        let mut value = json!({"threadId": "t", "text": "x"});
        for (key, field) in extra.as_object().into_iter().flatten() {
            value[key] = field.clone();
        }
        assert!(Turn::parse(&value.to_string()).is_err(), "{value}");
    }
}

fn host(unasked: bool) -> Host {
    let mut env = Entries::default();
    for name in [
        "ANTHROPIC_API_KEY",
        "OPENAI_API_KEY",
        "GEMINI_API_KEY",
        "XAI_API_KEY",
        "OMB_LICENSE_KEY",
        "OMB_CLOUD_AI_TOKEN",
        "COMPOSIO_API_KEY",
        "openai_api_key",
        "COPILOT_ALLOW_ALL",
        "GH_TOKEN",
        "OPENROUTER_API_KEY",
    ] {
        env.set(name, "value".to_owned());
    }
    env.set("LANG", "C".to_owned());
    Host {
        instance_id: "engine".to_owned(),
        data_dir: PathBuf::from("/nonexistent/data"),
        home: PathBuf::from("/nonexistent/home"),
        env,
        instance_env: Entries::default(),
        augmented_path: "/usr/bin".to_owned(),
        engine_tag: None,
        version: "0".to_owned(),
        usage_data: true,
        pi_extension: None,
        unasked_commands: unasked,
    }
}

fn driver(kind: &str, unasked: bool) -> Driver {
    let config = Config::parse("{\"cli\":\"/nonexistent/engine\"}").expect("config");
    Driver::new(host(unasked), engine(kind), config)
}

fn start(driver: &Driver, turn: Turn) -> String {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime");
    runtime
        .block_on(driver.send_turn(turn, Arc::new(|_| {})))
        .err()
        .expect("refused")
}

#[test]
fn an_engine_gets_only_its_own_keys() {
    let secrets = [
        "ANTHROPIC_API_KEY",
        "OPENAI_API_KEY",
        "openai_api_key",
        "XAI_API_KEY",
        "OMB_LICENSE_KEY",
        "OMB_CLOUD_AI_TOKEN",
        "COMPOSIO_API_KEY",
    ];
    for engine in Engine::all() {
        let spec = engine.0;
        let host = host(false);
        let mut env = env::child_env(&host, spec);
        (spec.env)(&mut env, &host, &[]);
        for name in secrets {
            let allowed = spec.keep.contains(&name);
            assert!(
                allowed || env.get(name).is_none(),
                "{} holds {name}",
                spec.kind
            );
        }
        assert_eq!(env.get("LANG").map(String::as_str), Some("C"));
        assert_eq!(
            env.get("GEMINI_API_KEY").is_some(),
            spec.keep.contains(&"GEMINI_API_KEY"),
            "{}",
            spec.kind
        );
    }
}

#[test]
fn an_engine_drops_what_it_would_act_on() {
    let get = |kind: &str| {
        let spec = engine(kind).0;
        let host = host(false);
        let mut env = env::child_env(&host, spec);
        (spec.env)(&mut env, &host, &[]);
        env
    };
    let copilot = get("copilotAgent");
    assert!(copilot.get("COPILOT_ALLOW_ALL").is_none());
    assert!(copilot.get("GH_TOKEN").is_none());
    assert!(get("hermesAgent").get("OPENROUTER_API_KEY").is_none());
    assert!(get("opencodeGo").get("OPENROUTER_API_KEY").is_none());
}

#[test]
fn an_mcp_file_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let servers = turn(
        json!({"integrations": {"agents": {"command": "node", "args": [], "env": {"A": "b"}}}}),
    )
    .mcp;
    for shape in [spec::McpFile::Flag, spec::McpFile::Env("X")] {
        let file = run::mcp_file(
            &spec::Spec {
                mcp_file: shape,
                ..spec::BASE
            },
            &servers,
        )
        .expect("write")
        .expect("file");
        let mode = file
            .as_file()
            .metadata()
            .expect("metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0);
    }
}

#[test]
fn cline_reads_its_saved_provider_and_only_its_key() {
    let home = tempfile::tempdir().expect("home");
    let settings = home.path().join(".cline/data/settings");
    std::fs::create_dir_all(&settings).expect("folder");
    let spec = engine("clineAgent").0;
    let mut host = host(false);
    host.home = home.path().to_owned();
    let read = |host: &Host| {
        let mut env = env::child_env(host, spec);
        let model = (spec.env)(&mut env, host, &[]);
        let note = (spec.signed_out)(&env, host, &[]);
        (env, model, note)
    };
    assert!(read(&host).2.is_some());
    let saved = format!("key-{}", std::process::id());
    let write = |provider: &str| {
        let text = json!({"version": 1, "lastUsedProvider": provider, "providers": {provider: {"settings": {
            "provider": provider, "model": "m", "apiKey": saved}}}});
        std::fs::write(settings.join("providers.json"), text.to_string()).expect("settings");
    };
    write("openrouter");
    let (env, model, note) = read(&host);
    assert_eq!(env.get("CLINE_API_KEY"), Some(&saved));
    assert_eq!(model.as_deref(), Some("m"));
    assert!(note.is_none());
    write("cline");
    let (env, _, note) = read(&host);
    assert!(env.get("CLINE_API_KEY").is_none());
    assert!(note.is_none());
}

#[test]
fn stderr_is_masked_and_a_private_key_dropped() {
    let secret = "x9".repeat(24);
    let mut tail = run::Tail::default();
    tail.feed(b"-----BEGIN RSA PRIVATE KEY-----\nMIIBsecretbody\n-----END RSA PRIVATE KEY-----\n");
    tail.feed(
        format!("open https://example.test/cb?code=123456 token={secret}\n{secret}").as_bytes(),
    );
    let text = tail.text();
    assert!(!text.contains(&secret), "{text}");
    assert!(!text.contains("MIIB"), "{text}");
    assert!(!text.contains("123456"), "{text}");
}

#[test]
fn a_command_line_is_split_as_node_splits_it() {
    assert_eq!(
        run::split_cli("agent  --flag \"two words\" 'and three more'"),
        ["agent", "--flag", "two words", "and three more"]
    );
    assert!(run::split_cli("  ").is_empty());
}

#[test]
fn pi_resumes_only_a_file_of_its_own_conversation() {
    let data = tempfile::tempdir().expect("data");
    let one = pi::session_dir(data.path(), "i", &turn(json!({"botId": "a"})));
    let other = pi::session_dir(data.path(), "i", &turn(json!({"botId": "b"})));
    assert_ne!(one, other);
    for dir in [&one, &other] {
        std::fs::create_dir_all(dir).expect("folder");
        std::fs::write(dir.join("s.jsonl"), "").expect("session");
    }
    let resumed = |path: &std::path::Path| pi::session_path(&one, path.to_str());
    assert!(resumed(&one.join("s.jsonl")).is_some());
    assert!(resumed(&other.join("s.jsonl")).is_none());
    assert!(resumed(&one.join("missing.jsonl")).is_none());
    std::os::unix::fs::symlink(other.join("s.jsonl"), one.join("link.jsonl")).expect("link");
    assert!(resumed(&one.join("link.jsonl")).is_none());
    assert!(resumed(&one.join("../x")).is_none());
}

#[test]
fn pi_confirms_only_when_the_person_allows() {
    let lines = [
        json!({"type": "response", "id": "get_state", "success": true, "data": {"sessionId": "s"}}),
        json!({"type": "response", "id": "prompt", "success": true}),
        json!({"type": "extension_ui_request", "id": "c", "method": "confirm", "title": "Run it?"}),
    ]
    .map(|line| line.to_string())
    .join("\n");
    let sent = |answer| {
        let (events, writes) = replay_output(engine("pi"), turn(json!({})), &lines, answer);
        assert!(events.iter().any(|e| e["type"] == "request.opened"));
        writes.into_iter().find(|write| write["id"] == "c")
    };
    assert!(sent(None).is_none());
    assert_eq!(
        sent(Some(Decision::Allow)).expect("reply")["confirmed"],
        true
    );
    assert_eq!(
        sent(Some(Decision::Deny)).expect("reply")["cancelled"],
        true
    );
    assert_eq!(
        sent(Some(Decision::Answer)).expect("reply")["cancelled"],
        true
    );
}

#[test]
fn a_picture_goes_to_a_runtime_that_takes_it_and_stops_the_turn_at_one_that_does_not() {
    let start = |init: Value, replayed| {
        let mut pictured = turn(json!({"images": [{"path": "/store/x.png", "mime": "image/png"}]}));
        pictured.only_replayed_images = replayed;
        let mut lines = opening("grokAgent");
        lines[0] = line(json!({"id": 1, "result": init}));
        replay_output(engine("grokAgent"), pictured, &lines.join("\n"), None)
    };
    let sent = |writes: &[Value]| {
        writes
            .iter()
            .find(|write| write["method"] == "session/prompt")
            .map(|write| write["params"]["prompt"][1]["mimeType"].clone())
    };
    let grok = |version: &str| {
        json!({
            "authMethods": [{"id": "cached_token"}],
            "_meta": {"grokShell": true, "agentVersion": version},
        })
    };
    let mut advertised = grok("1.0.24");
    advertised["agentCapabilities"] = json!({"promptCapabilities": {"image": true}});
    for takes in [advertised, grok("1.0.25")] {
        assert_eq!(sent(&start(takes, false).1), Some(json!("image/png")));
    }
    for version in ["1.0.24", "1.1.30", "1.0.x"] {
        let (events, writes) = start(grok(version), false);
        assert_eq!(sent(&writes), None, "{version}");
        assert!(
            events.iter().any(|event| event["message"]
                .as_str()
                .is_some_and(|words| words.contains("does not advertise ACP image input"))),
            "{events:?}"
        );
    }
    let (_, writes) = start(grok("1.0.24"), true);
    let prompt = writes
        .iter()
        .find(|write| write["method"] == "session/prompt")
        .expect("Grok continues when only older pictures are unavailable");
    assert!(
        prompt["params"]["prompt"]
            .as_array()
            .unwrap()
            .iter()
            .all(|block| block["type"] != "image")
    );
}
