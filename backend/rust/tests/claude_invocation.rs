use std::collections::BTreeMap;
use std::path::PathBuf;

use omb_backend::engine::claude_invocation::{
    ApprovalMode, BotRecord, ClaudeInstance, ClaudeInvocation, CliProbe, CliVersion, DenyEntry,
    Entries, Host, Integrations, LaunchFile, LaunchIds, Session, StdioMount, SystemPrompt,
    ThreadRecord, TurnContext, TurnRequest,
};
use serde_json::{Value, json};

const SCENARIOS: [&str; 3] = ["new-thread", "resumed-thread", "model-selection"];

/// The goldens name machine-specific paths by placeholder; the builder takes real absolute paths.
const PATHS: [(&str, &str); 9] = [
    ("<data:real>", "/golden/data-real"),
    ("<data>", "/golden/data"),
    ("<source:real>", "/golden/source-real"),
    ("<source>", "/golden/source"),
    ("<logs>", "/golden/logs"),
    ("<fake cli>", "/golden/fake-claude-cli.ts"),
    ("<node dir>", "/golden/node-bin"),
    ("<node>", "/golden/node-bin/node"),
    ("omb-claude-<private>", "omb-claude-private"),
];

fn golden(scenario: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../verification/baselines/2026-12-14-pinned/claude-invocation")
        .join(format!("{scenario}.json"));
    let mut text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    for (placeholder, concrete) in PATHS {
        text = text.replace(placeholder, concrete);
    }
    serde_json::from_str(&text).expect("golden JSON")
}

fn text(value: &Value) -> String {
    value
        .as_str()
        .unwrap_or_else(|| panic!("expected a string, got {value}"))
        .to_owned()
}

fn strings(value: &Value) -> Vec<String> {
    value.as_array().expect("array").iter().map(text).collect()
}

fn pairs(value: &Value) -> Entries<String> {
    value
        .as_array()
        .expect("pairs")
        .iter()
        .map(|pair| (text(&pair[0]), text(&pair[1])))
        .collect()
}

fn object(value: &Value) -> Entries<String> {
    value
        .as_object()
        .expect("object")
        .iter()
        .map(|(key, value)| (key.clone(), text(value)))
        .collect()
}

struct Scenario {
    instance: ClaudeInstance,
    host: Host,
    probe: CliProbe,
    bot: BotRecord,
    thread: ThreadRecord,
    context: TurnContext,
    new_session_id: String,
    launch: LaunchIds,
}

fn scenario(inputs: &Value) -> Scenario {
    let version: Vec<u32> = text(&inputs["cliVersion"])
        .split('.')
        .map(|part| part.parse().expect("version"))
        .collect();
    let host_env = object(&inputs["hostEnv"]);
    let mut mounts: BTreeMap<String, StdioMount> = inputs["mounts"]
        .as_array()
        .expect("mounts")
        .iter()
        .map(|mount| {
            assert!(
                mount.get("alwaysLoad").is_none(),
                "a harness mount the driver does not mark"
            );
            (
                text(&mount["name"]),
                StdioMount {
                    command: text(&mount["command"]),
                    args: strings(&mount["args"]),
                    env: pairs(&mount["env"]),
                },
            )
        })
        .collect();
    let session = &inputs["session"];
    let mut selection = json!({ "instanceId": "claude", "model": inputs["model"] });
    if !inputs["effort"].is_null() {
        selection["effort"] = inputs["effort"].clone();
    }
    let bot = json!({ "id": inputs["botId"], "approvalMode": inputs["approvalMode"], "modelSelection": selection });
    let mut thread = json!({ "threadId": inputs["threadId"], "resumeCursors": {} });
    if let Some(cursor) = session.get("resume") {
        thread["resumeCursors"]["claude"] = cursor.clone();
    }
    Scenario {
        instance: ClaudeInstance {
            instance_id: "claude".into(),
            cli: text(&inputs["cli"]),
            tools: None,
            disallowed_tools: Vec::new(),
        },
        host: Host {
            data_dir: text(&inputs["dataDir"]),
            home: host_env.get("HOME").expect("HOME").clone(),
            augmented_path: host_env.get("PATH").expect("PATH").clone(),
            env: host_env,
            node: text(&inputs["hook"]["node"]),
            hook_helper: text(&inputs["hook"]["helper"]),
            engine_tag: Some(text(&inputs["engineTag"])),
            default_approval: ApprovalMode::Full,
        },
        probe: CliProbe {
            version: CliVersion::Known([version[0], version[1], version[2]]),
            help_lists_autocompact: inputs["cliHelpListsAutocompact"].as_bool(),
        },
        bot: serde_json::from_value(bot).expect("bot record"),
        thread: serde_json::from_value(thread).expect("thread record"),
        context: TurnContext {
            cwd: text(&inputs["cwd"]),
            system: SystemPrompt::Split {
                stable: text(&inputs["systemStable"]),
                volatile: text(&inputs["systemVolatile"]),
            },
            text: text(&inputs["text"]),
            integrations: Integrations {
                agents: mounts.remove("agents"),
                phone: mounts.remove("phone"),
                data: mounts.remove("data"),
                hook_url: Some(text(&inputs["hook"]["url"])),
                ..Integrations::default()
            },
            user_skills_dir: None,
            tool_search_setting: None,
            settings_deny: Vec::new(),
            disabled_native_skills: Vec::new(),
        },
        new_session_id: session
            .get("new")
            .map(text)
            .unwrap_or_else(|| "unused".into()),
        launch: LaunchIds {
            private_dir: text(&inputs["privateDir"]),
            request_id: text(&inputs["requestId"]),
        },
    }
}

fn build(scenario: &Scenario) -> Result<ClaudeInvocation, String> {
    let request = TurnRequest::from_records(
        &scenario.instance,
        &scenario.host,
        &scenario.bot,
        &scenario.thread,
        scenario.context.clone(),
        &scenario.new_session_id,
    )
    .map_err(|error| error.to_string())?;
    ClaudeInvocation::build(
        &request,
        &scenario.instance,
        &scenario.host,
        &scenario.probe,
        &scenario.launch,
    )
    .map_err(|error| error.to_string())
}

fn expected(invocation: &Value) -> ClaudeInvocation {
    let env: BTreeMap<String, String> = invocation["env"]
        .as_object()
        .expect("env")
        .iter()
        .map(|(key, value)| (key.clone(), text(value)))
        .collect();
    ClaudeInvocation {
        program: text(&invocation["program"]),
        args: strings(&invocation["args"]),
        cwd: text(&invocation["cwd"]),
        hook_token_file: env.get("OMB_HOOK_TOKEN_FILE").cloned(),
        env,
        files: invocation["files"]
            .as_array()
            .expect("files")
            .iter()
            .map(|file| LaunchFile {
                path: text(&file["path"]),
                mode: u32::try_from(file["mode"].as_u64().expect("mode")).expect("mode fits"),
                contents: text(&file["contents"]),
            })
            .collect(),
        stdin: strings(&invocation["stdin"]),
    }
}

fn assert_same(scenario: &str, built: &ClaudeInvocation, want: &ClaudeInvocation) {
    assert_eq!(built.program, want.program, "{scenario}: program");
    assert_eq!(built.args, want.args, "{scenario}: argv");
    assert_eq!(built.cwd, want.cwd, "{scenario}: cwd");
    for key in built.env.keys().chain(want.env.keys()) {
        assert_eq!(
            built.env.get(key),
            want.env.get(key),
            "{scenario}: env {key}"
        );
    }
    assert_eq!(built.files, want.files, "{scenario}: launch files");
    assert_eq!(
        built.hook_token_file, want.hook_token_file,
        "{scenario}: hook token file"
    );
    assert_eq!(
        built.stdin.len(),
        want.stdin.len(),
        "{scenario}: stdin frame count"
    );
    for (index, (built, want)) in built.stdin.iter().zip(&want.stdin).enumerate() {
        assert_eq!(built, want, "{scenario}: stdin frame {index}");
    }
    assert_eq!(built, want, "{scenario}");
}

#[test]
fn reproduces_the_pinned_node_invocations() {
    for name in SCENARIOS {
        let golden = golden(name);
        assert_eq!(
            golden["referenceRevision"],
            "0674580efe916bd6853dcaa52ec452f4b052f10b"
        );
        let built =
            build(&scenario(&golden["inputs"])).unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_same(name, &built, &expected(&golden["invocation"]));
    }
}

#[test]
fn a_resumed_thread_resumes_the_first_turns_session() {
    let first = golden("new-thread");
    let second = golden("resumed-thread");
    assert_eq!(
        first["inputs"]["session"]["new"],
        second["inputs"]["session"]["resume"]
    );
    let request = {
        let scenario = scenario(&second["inputs"]);
        TurnRequest::from_records(
            &scenario.instance,
            &scenario.host,
            &scenario.bot,
            &scenario.thread,
            scenario.context,
            "ignored-new-id",
        )
        .expect("request")
    };
    assert_eq!(
        request.session(),
        &Session::Resume(text(&second["inputs"]["session"]["resume"]))
    );
}

#[test]
fn engine_credentials_never_reach_the_cli() {
    let mut scenario = scenario(&golden("new-thread")["inputs"]);
    for (key, value) in [
        ("xai_api_key", "x"),
        ("Anthropic_Api_Key", "x"),
        ("OMB_CLOUD_ANYTHING", "x"),
        ("omb_license_key", "x"),
        ("CLAUDECODE", "1"),
        ("NODE_OPTIONS", "--inspect"),
        ("DEBUG", "1"),
        ("CLAUDE_CODE_ENTRYPOINT", "cli"),
    ] {
        scenario.host.env.set(key, value.to_owned());
    }
    let built = build(&scenario).expect("invocation");
    for key in [
        "xai_api_key",
        "Anthropic_Api_Key",
        "OMB_CLOUD_ANYTHING",
        "omb_license_key",
        "CLAUDECODE",
        "NODE_OPTIONS",
        "DEBUG",
    ] {
        assert!(!built.env.contains_key(key), "{key} reached the CLI");
    }
    assert_eq!(
        built.env.get("CLAUDE_CODE_ENTRYPOINT").map(String::as_str),
        Some("sdk-ts")
    );
}

#[test]
fn a_deny_rule_that_may_cover_ask_user_keeps_ask_user_question() {
    let mut scenario = scenario(&golden("new-thread")["inputs"]);
    scenario.context.settings_deny = vec![DenyEntry::Rule("mcp__ogb".into())];
    let built = build(&scenario).expect("invocation");
    let at = built
        .args
        .iter()
        .position(|arg| arg == "--disallowedTools")
        .expect("disallowed tools");
    assert_eq!(
        built.args[at + 1],
        "Workflow,ScheduleWakeup,ReportFindings,ListAgents"
    );
}

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, bound: usize) -> usize {
        usize::try_from(self.next() % u64::try_from(bound).expect("bound")).expect("index")
    }

    fn pick<'a>(&mut self, choices: &[&'a str]) -> &'a str {
        choices[self.below(choices.len())]
    }

    fn string(&mut self) -> String {
        const PIECES: [&str; 22] = [
            "", "a", "claude", "::", "-", "--", "=", "\0", " ", "/", "..", "é", "🐁", "\u{2028}",
            "'", "\"", "\\", "auto:", "1e2", "*", "(", "mcp__ogb",
        ];
        (0..self.below(5)).map(|_| self.pick(&PIECES)).collect()
    }

    fn value(&mut self, depth: usize) -> Value {
        match self.below(if depth > 2 { 5 } else { 7 }) {
            0 => Value::Null,
            1 => Value::Bool(self.below(2) == 0),
            2 => json!(i64::try_from(self.next() % 7).expect("small") - 3),
            3 => Value::String(
                self.pick(&[
                    "ask", "edits", "auto", "full", "custom", "claude", "high", "max",
                ])
                .to_owned(),
            ),
            4 => Value::String(self.string()),
            5 => Value::Array((0..self.below(3)).map(|_| self.value(depth + 1)).collect()),
            _ => {
                let keys = [
                    "threadOnly",
                    "threadId",
                    "instanceId",
                    "model",
                    "effort",
                    "claude",
                    "x",
                ];
                Value::Object(
                    (0..self.below(4))
                        .map(|_| (self.pick(&keys).to_owned(), self.value(depth + 1)))
                        .collect(),
                )
            }
        }
    }

    fn field(&mut self, object: &mut serde_json::Map<String, Value>, key: &str) {
        if self.below(3) > 0 {
            object.insert(key.to_owned(), self.value(0));
        }
    }
}

#[test]
fn arbitrary_records_never_panic_the_builder() {
    let base = scenario(&golden("new-thread")["inputs"]);
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    let (mut built, mut refused) = (0, 0);
    for _ in 0..20_000 {
        let mut bot = serde_json::Map::new();
        let id = match random.below(8) {
            0 => random.value(0),
            1 | 2 => Value::String(random.string()),
            _ => Value::String(format!("bot-{}", random.string())),
        };
        bot.insert("id".into(), id);
        for key in [
            "approvalMode",
            "autoApprove",
            "approvalGrant",
            "modelSelection",
        ] {
            random.field(&mut bot, key);
        }
        if random.below(2) == 0 {
            bot.insert(
                "modelSelection".into(),
                json!({ "instanceId": random.pick(&["claude", "codex", ""]), "model": random.string(), "effort": random.value(2) }),
            );
        }
        let mut thread = serde_json::Map::new();
        thread.insert(
            "threadId".into(),
            Value::String(format!("thread{}", random.string())),
        );
        for key in ["approvalMode", "autoApprove", "modelSelection"] {
            random.field(&mut thread, key);
        }
        thread.insert("resumeCursors".into(), json!({ "claude": random.value(2) }));
        let (Ok(bot), Ok(thread)) = (
            serde_json::from_value::<BotRecord>(Value::Object(bot)),
            serde_json::from_value::<ThreadRecord>(Value::Object(thread)),
        ) else {
            refused += 1;
            continue;
        };
        let mut scenario = Scenario {
            instance: base.instance.clone(),
            host: base.host.clone(),
            probe: base.probe,
            bot,
            thread,
            context: base.context.clone(),
            new_session_id: format!("session{}", random.string()),
            launch: base.launch.clone(),
        };
        if random.below(4) == 0 {
            scenario.context.text = random.string();
            scenario.context.system = SystemPrompt::Split {
                stable: random.string(),
                volatile: random.string(),
            };
            scenario.context.tool_search_setting = Some(random.string());
            scenario.context.settings_deny =
                vec![DenyEntry::Rule(random.string()), DenyEntry::NotAString];
            scenario.context.disabled_native_skills = vec![random.string()];
            scenario.context.user_skills_dir = Some(random.string());
            scenario.host.env.set(random.string(), random.string());
            scenario
                .host
                .env
                .set("OMB_CLAUDE_AUTOCOMPACT", random.string());
            scenario.instance.cli = format!("/{}", random.string());
            scenario.probe.version = [
                CliVersion::Unread,
                CliVersion::Unparsed,
                CliVersion::Known([2, 1, 300]),
            ][random.below(3)];
        }
        match build(&scenario) {
            Ok(invocation) => {
                built += 1;
                assert_eq!(
                    invocation.args[..5],
                    [
                        "--output-format",
                        "stream-json",
                        "--verbose",
                        "--input-format",
                        "stream-json"
                    ]
                );
                assert!(invocation.args.iter().all(|arg| !arg.contains('\0')));
                assert!(invocation.stdin.iter().all(|line| !line.contains('\n')));
                for line in &invocation.stdin {
                    serde_json::from_str::<Value>(line).expect("each stdin frame is one JSON line");
                }
            }
            Err(_) => refused += 1,
        }
    }
    assert!(
        built > 1_000 && refused > 1_000,
        "the generator reaches both outcomes: {built} built, {refused} refused"
    );
}
