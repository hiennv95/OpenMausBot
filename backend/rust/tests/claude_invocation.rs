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
            backend_executable: "<rust backend>".into(),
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
            allow_resume: true,
            has_prior_user_message: true,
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
    let args = strings(&invocation["args"]);
    let expected_session_id = args
        .windows(2)
        .find(|pair| matches!(pair[0].as_str(), "--session-id" | "--resume"))
        .expect("pinned launch has a session ID")[1]
        .clone();
    ClaudeInvocation {
        expected_session_id,
        program: text(&invocation["program"]),
        args,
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
                contents: if text(&file["path"]).ends_with("/settings.json") {
                    text(&file["contents"]).replace(
                        "'/golden/node-bin/node' '/golden/source-real/server/hooks/omb-hook.ts'",
                        "'<rust backend>' claude-hook",
                    )
                } else {
                    text(&file["contents"])
                },
            })
            .collect(),
        stdin: strings(&invocation["stdin"]),
    }
}

fn assert_same(scenario: &str, built: &ClaudeInvocation, want: &ClaudeInvocation) {
    assert_eq!(
        built.expected_session_id, want.expected_session_id,
        "{scenario}: expected session"
    );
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
            "7e949472abb5b3d55549423665845e325070de2a"
        );
        let built =
            build(&scenario(&golden["inputs"])).unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_same(name, &built, &expected(&golden["invocation"]));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn invocation_delivers_the_pinned_startup_stream_to_a_child() {
    use omb_backend::engine::probe_process::ProbeProcess;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use std::os::unix::fs::PermissionsExt;

    let golden = golden("new-thread");
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let mut input = scenario(&golden["inputs"]);
    input.host.data_dir = data.path().to_str().unwrap().into();
    input.launch.private_dir = home.path().to_str().unwrap().into();
    let invocation = build(&input).unwrap();
    let request = TurnRequest::from_records(
        &input.instance,
        &input.host,
        &input.bot,
        &input.thread,
        input.context.clone(),
        &input.new_session_id,
    )
    .unwrap();
    let capabilities = omb_backend::harness_mcp::Capabilities::default();
    let thread = text(&golden["inputs"]["threadId"]);
    let launch_dir = home.path().to_owned();
    let mut launch = invocation
        .prepare_launch(home, &capabilities, &request)
        .unwrap();
    let invocation = &mut launch.invocation;
    let token_path = invocation.hook_token_file.as_deref().unwrap();
    assert_eq!(invocation.env["OMB_HOOK_TOKEN_FILE"], token_path);
    let token_file = std::path::Path::new(token_path);
    let token_folder = token_file.parent().unwrap();
    assert_eq!(
        token_folder.parent().unwrap(),
        std::path::Path::new(&input.host.data_dir).join("hook-tokens")
    );
    assert_eq!(token_file.file_name().unwrap(), "token");
    assert_eq!(
        std::fs::metadata(token_folder)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(
        std::fs::metadata(token_file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let token = std::fs::read_to_string(token_path).unwrap();
    let bearer = format!("Bearer {token}");
    assert_eq!(
        capabilities
            .authorize(Some(bearer.as_bytes()))
            .unwrap()
            .thread_id,
        thread
    );
    let want = expected(&golden["invocation"]);
    assert_eq!(invocation.files.len(), want.files.len());
    for (file, expected_file) in invocation.files.iter().zip(&want.files) {
        assert_eq!(
            std::fs::read_to_string(&file.path).unwrap(),
            expected_file.contents
        );
        assert_eq!(
            std::fs::metadata(&file.path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    assert_eq!(
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&invocation.files[0].path)
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::AlreadyExists,
    );
    invocation.cwd = launch_dir.to_str().unwrap().into();
    invocation.program = "/bin/sh".into();
    invocation.args = vec![
        "-c".into(),
        r#"test -s "$OMB_HOOK_TOKEN_FILE" && exec /bin/cat"#.into(),
    ];
    let mut process = ProbeProcess::spawn(&mut invocation.command()).unwrap();
    let mut stdin = process.take_stdin().unwrap();
    stdin.write_all(&invocation.startup_bytes()).await.unwrap();
    drop(stdin);
    let mut received = String::new();
    let mut stdout = process.take_stdout().unwrap();
    stdout.read_to_string(&mut received).await.unwrap();
    assert_eq!(process.cleanup_on_exit().await.unwrap().code, Some(0));
    process.finish().await.unwrap();
    assert_eq!(received, format!("{}\n", want.stdin.join("\n")));
    drop(launch);
    assert!(capabilities.authorize(Some(bearer.as_bytes())).is_none());
    assert!(!launch_dir.exists());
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
fn replay_uses_a_fresh_session_even_with_a_saved_cursor() {
    let mut scenario = scenario(&golden("resumed-thread")["inputs"]);
    scenario.context.allow_resume = false;
    let request = TurnRequest::from_records(
        &scenario.instance,
        &scenario.host,
        &scenario.bot,
        &scenario.thread,
        scenario.context,
        "replacement-session",
    )
    .expect("request");
    assert_eq!(
        request.session(),
        &Session::New("replacement-session".into())
    );
}

#[test]
fn prior_provider_and_legacy_cursors_control_session_reuse() {
    let scenario = scenario(&golden("resumed-thread")["inputs"]);
    for (previous, multiple, prior_user, resumes) in [
        (Some("claude"), true, true, true),
        (Some("other"), true, true, false),
        (Some("other"), true, false, true),
        (
            Some("__openmaus_external_context__:pending"),
            false,
            false,
            false,
        ),
        (None, false, true, true),
        (None, true, true, false),
    ] {
        let mut thread = scenario.thread.clone();
        thread.last_instance_id = previous.map(str::to_owned);
        if multiple {
            thread
                .resume_cursors
                .insert("other".into(), json!("other-session"));
        }
        let mut context = scenario.context.clone();
        context.has_prior_user_message = prior_user;
        let request = TurnRequest::from_records(
            &scenario.instance,
            &scenario.host,
            &scenario.bot,
            &thread,
            context,
            "replacement-session",
        )
        .unwrap();
        assert_eq!(matches!(request.session(), Session::Resume(_)), resumes);
    }
}

#[test]
fn workspace_replay_reaches_claude_startup_input() {
    use omb_backend::engine::prompt::{
        HostPlatform, PromptWorkspace, Role, TranscriptLine, TurnHistory, TurnInput,
    };

    let golden = golden("resumed-thread");
    let inputs = &golden["inputs"];
    let mut scenario = scenario(inputs);
    let data = tempfile::tempdir().unwrap();
    for (path, contents) in inputs["promptFiles"].as_object().unwrap() {
        let expand = |value: &str| {
            value
                .replace("<bot id>", &scenario.bot.id)
                .replace("<thread id>", &scenario.thread.thread_id)
        };
        let target = data.path().join(expand(path));
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(target, expand(contents.as_str().unwrap())).unwrap();
    }
    let workspace = PromptWorkspace::load(data.path()).unwrap();
    let cwd = data
        .path()
        .join("task-workspaces")
        .join(&scenario.bot.id)
        .join(&scenario.thread.thread_id);
    let input = TurnInput {
        bot_id: &scenario.bot.id,
        thread_id: &scenario.thread.thread_id,
        cwd: Some(&cwd),
        platform: HostPlatform::MacOs,
        clock: None,
        text: "new request",
        history: TurnHistory {
            transcript: vec![TranscriptLine {
                role: Role::User,
                text: "earlier request".into(),
            }],
            ..Default::default()
        },
        busy_teammates: Vec::new(),
        data_guide: false,
        engine_images: false,
    };
    for (previous, allow_resume, rewound, expected_resume) in [
        ("other", true, false, false),
        ("claude", false, false, false),
        ("claude", true, false, true),
        ("claude", true, true, false),
    ] {
        scenario.thread.last_instance_id = Some(previous.into());
        scenario.thread.rewound = rewound;
        let mut context = scenario.context.clone();
        context.allow_resume = allow_resume;
        let context = context
            .with_workspace_prompt(&workspace, &input, &scenario.thread, &scenario.instance)
            .unwrap();
        let request = TurnRequest::from_records(
            &scenario.instance,
            &scenario.host,
            &scenario.bot,
            &scenario.thread,
            context,
            "new-session",
        )
        .unwrap();
        assert_eq!(
            matches!(request.session(), Session::Resume(_)),
            expected_resume
        );
        let launch = ClaudeInvocation::build(
            &request,
            &scenario.instance,
            &scenario.host,
            &scenario.probe,
            &scenario.launch,
        )
        .unwrap();
        assert_eq!(launch.cwd, cwd.to_str().unwrap());
        let startup = String::from_utf8(launch.startup_bytes()).unwrap();
        assert!(startup.contains("new request"));
        assert_eq!(
            startup.contains("The user rewound this conversation"),
            rewound
        );
        assert_eq!(startup.contains("User: earlier request"), !expected_resume);
    }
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

#[cfg(unix)]
#[tokio::test]
async fn claude_probe_reads_flags_and_rejects_a_replaced_executable() -> std::io::Result<()> {
    use std::{fs, os::unix::fs::PermissionsExt};

    let directory = tempfile::tempdir()?;
    let cli = directory.path().join("claude");
    let replacement = directory.path().join("replacement");
    let install = |path: &std::path::Path, script| {
        fs::write(path, script)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
    };
    install(
        &cli,
        r#"#!/bin/sh
case "$1" in
  --version) printf '%s\n' '2.1.321 (Claude Code)' ;;
  --help) printf '%s\n' "$TEST_HELP"; /bin/sleep 9 & ;;
esac
"#,
    )?;
    for (help, supported) in [
        ("Options:\n  --autocompact <tokens>", true),
        ("Options:\n  --autocompactWindow <tokens>", false),
    ] {
        let env = [("TEST_HELP", help.to_owned())].into_iter().collect();
        let probe = CliProbe::read(&cli, &env).await?;
        assert_eq!(probe.version, CliVersion::Known([2, 1, 321]));
        assert_eq!(probe.help_lists_autocompact, Some(supported));
    }

    install(
        &replacement,
        "#!/bin/sh\nprintf '2.1.197 (Claude Code)\\n'\n",
    )?;
    install(
        &cli,
        r#"#!/bin/sh
/bin/mv -f "$TEST_REPLACEMENT" "$0"
printf '2.1.321 (Claude Code)\n'
"#,
    )?;
    let env = [(
        "TEST_REPLACEMENT",
        replacement.to_string_lossy().into_owned(),
    )]
    .into_iter()
    .collect();
    let error = CliProbe::read(&cli, &env).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "Claude executable changed during discovery"
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn prepared_claude_launch_checks_the_discovered_executable() -> std::io::Result<()> {
    use std::{fs, os::unix::fs::PermissionsExt};

    let bin = tempfile::tempdir()?;
    let private = tempfile::tempdir()?;
    let data = tempfile::tempdir()?;
    let cli = bin.path().join("claude");
    fs::write(
        &cli,
        "#!/bin/sh\ntest -z \"${OMB_CLOUD_AI_TOKEN:-}\" || exit 1\nprintf '2.1.321 (Claude Code)\\n'\n",
    )?;
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o700))?;
    let mut input = scenario(&golden("new-thread")["inputs"]);
    input.instance.cli = cli.to_str().unwrap().into();
    input.launch.private_dir = private.path().to_str().unwrap().into();
    input.host.data_dir = data.path().to_str().unwrap().into();
    input.host.env.set("OMB_CLOUD_AI_TOKEN", "test-only".into());
    input
        .host
        .env
        .set("HOME", bin.path().to_str().unwrap().into());
    let settings = bin.path().join(".claude");
    fs::create_dir(&settings)?;
    fs::write(
        settings.join("settings.json"),
        r#"{"permissions":{"deny":["mcp__ogb"]}}"#,
    )?;
    let request = TurnRequest::from_records(
        &input.instance,
        &input.host,
        &input.bot,
        &input.thread,
        input.context,
        &input.new_session_id,
    )
    .unwrap();
    let capabilities = omb_backend::harness_mcp::Capabilities::default();
    for settings in [
        ("OMB_BOT_BOX", " REQUIRED "),
        ("OMB_BOT_BOX", "on"),
        ("OMB_CLOUD_ROLE", "home"),
        ("OMB_CLOUD_ROLE", "team"),
        ("OMB_SERVER_IMAGE", "1"),
        ("OMB_IMAGE", "server"),
    ] {
        let mut host = input.host.clone();
        host.env.set(settings.0, settings.1.into());
        let mut instance = input.instance.clone();
        instance.cli = bin.path().join("missing-claude").to_str().unwrap().into();
        let result = ClaudeInvocation::discover_and_prepare(
            &request,
            &instance,
            &host,
            &input.launch,
            tempfile::tempdir()?,
            &capabilities,
        )
        .await;
        assert_eq!(
            result.err().unwrap().kind(),
            std::io::ErrorKind::PermissionDenied,
        );
    }
    let launch = ClaudeInvocation::discover_and_prepare(
        &request,
        &input.instance,
        &input.host,
        &input.launch,
        private,
        &capabilities,
    )
    .await?;
    assert!(launch.command().is_ok());
    assert!(launch.invocation.args.windows(2).any(|pair| {
        pair == [
            "--disallowedTools",
            "Workflow,ScheduleWakeup,ReportFindings,ListAgents",
        ]
    }));
    let replacement = bin.path().join("replacement");
    fs::write(&replacement, "#!/bin/sh\nexit 1\n")?;
    fs::set_permissions(&replacement, fs::Permissions::from_mode(0o700))?;
    fs::rename(replacement, cli)?;
    assert_eq!(
        launch.command().unwrap_err().to_string(),
        "Claude executable changed before launch",
    );
    Ok(())
}

#[test]
fn task_folder_pins_preserve_legacy_cursor_context() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().to_str().unwrap();
    let private = "/data/task-workspaces/bot/thread";
    let missing = root.path().join("missing");
    let bot: BotRecord = serde_json::from_value(json!({"id":"bot","cwd":project})).unwrap();
    for (patch, keeps_private, cwd, pin, reset_cursors) in [
        (json!({}), false, Some(project), true, false),
        (json!({}), true, Some(private), true, false),
        (
            json!({"resumeCursors":{"claude":"session"}}),
            false,
            None,
            true,
            false,
        ),
        (json!({"cwd":null}), false, None, false, false),
        (json!({"cwd":private}), false, Some(project), true, true),
        (json!({"cwd":private}), true, Some(private), false, false),
        (json!({"cwd":project}), false, Some(project), false, false),
        (json!({"cwd":missing}), false, Some(project), true, true),
    ] {
        let mut record = patch.as_object().unwrap().clone();
        record.insert("threadId".into(), json!("thread"));
        let task: ThreadRecord = serde_json::from_value(Value::Object(record)).unwrap();
        let folder = task.turn_folder(&bot, private, keeps_private).unwrap();
        let home = "/home/fixture";
        assert_eq!(folder.launch_cwd(home), cwd.unwrap_or(home));
        assert_eq!(
            (folder.cwd, folder.pin, folder.reset_cursors),
            (cwd, pin, reset_cursors)
        );
    }
}

#[test]
fn matches_the_pinned_invocation_summary_field_by_field() {
    let summary: Value = serde_json::from_str(
        &std::fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../verification/baselines/2026-12-14-pinned/claude-invocation.json"),
        )
        .expect("summary golden"),
    )
    .expect("summary golden JSON");
    let golden = golden("new-thread");
    let inputs = &golden["inputs"];
    let built = build(&scenario(inputs)).expect("invocation");
    let node = &summary["node"];

    let mut flags: BTreeMap<&str, Option<&str>> = BTreeMap::new();
    let mut args = built.args.iter().peekable();
    while let Some(arg) = args.next() {
        assert!(arg.starts_with("--"), "stray argument {arg}");
        let value = args.next_if(|next| !next.starts_with("--"));
        assert!(
            flags.insert(arg, value.map(String::as_str)).is_none(),
            "{arg} is passed twice"
        );
    }
    assert_eq!(
        flags
            .keys()
            .map(|key| (*key).to_owned())
            .collect::<Vec<_>>(),
        strings(&node["flags"]),
        "flag set"
    );
    for (flag, want) in node["flagValues"].as_object().expect("flagValues") {
        let got = flags[flag.as_str()];
        match flag.as_str() {
            _ if want == &json!(true) => assert_eq!(got, None, "{flag}"),
            "--session-id" => assert_eq!(got, inputs["session"]["new"].as_str(), "{flag}"),
            "--mcp-config" | "--settings" => {
                let path = got.unwrap_or_else(|| panic!("{flag} has no path"));
                assert!(
                    path.starts_with(inputs["dataDir"].as_str().expect("data dir")),
                    "{flag}"
                );
                assert!(built.files.iter().any(|file| file.path == path), "{flag}");
            }
            _ => assert_eq!(got, want.as_str(), "{flag}"),
        }
    }

    let env_keys: Vec<&str> = built
        .env
        .keys()
        .map(String::as_str)
        .filter(|key| !key.starts_with("FAKE_CLAUDE"))
        .collect();
    assert_eq!(env_keys, strings(&node["envKeys"]), "environment names");

    let launch_file = |name: &str| -> Value {
        let file = built
            .files
            .iter()
            .find(|file| file.path.ends_with(name))
            .unwrap_or_else(|| panic!("no {name}"));
        serde_json::from_str(&file.contents).expect("launch file JSON")
    };
    let mcp = launch_file("/mcp.json");
    let mut servers: Vec<&String> = mcp["mcpServers"]
        .as_object()
        .expect("mcpServers")
        .keys()
        .collect();
    servers.sort();
    assert_eq!(json!(servers), node["mcpServers"], "MCP servers");

    let hooks = launch_file("/settings.json")["hooks"].clone();
    for (event, matcher, timeout) in [
        ("PostToolUse", "", 60),
        ("PostToolUseFailure", "Bash", 5),
        ("PreCompact", "", 5),
        ("SessionStart", "compact", 5),
    ] {
        assert_eq!(hooks[event][0]["matcher"], matcher, "{event}");
        assert_eq!(hooks[event][0]["hooks"][0]["timeout"], timeout, "{event}");
    }

    let initialize: Value = serde_json::from_str(&built.stdin[0]).expect("initialize frame");
    assert_eq!(
        initialize["request"]["appendSystemPrompt"], inputs["systemStable"],
        "system prompt"
    );
    let first: Value = serde_json::from_str(&built.stdin[1]).expect("user frame");
    assert!(
        first["message"]["content"]
            .as_str()
            .expect("content")
            .contains(inputs["systemVolatile"].as_str().expect("volatile").trim()),
        "volatile half of the system prompt"
    );
}

#[cfg(all(target_os = "macos", feature = "contract-fixture"))]
#[tokio::test]
async fn prepared_fixture_enforces_the_turns_policy_without_an_unconfined_retry() {
    use omb_backend::engine::isolation::{
        network::NetworkPolicy,
        policy::{BotId, Fleet, PolicySpec, Protected},
    };
    use std::fs;

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let workspace = root.join("work");
    fs::create_dir(&workspace).unwrap();
    fs::write(root.join("outside"), "private\n").unwrap();
    let mut input = scenario(&golden("new-thread")["inputs"]);
    input.bot.id = "fixture".into();
    input.context.cwd = workspace.to_str().unwrap().into();
    let request = TurnRequest::from_records(
        &input.instance,
        &input.host,
        &input.bot,
        &input.thread,
        input.context.clone(),
        &input.new_session_id,
    )
    .unwrap();
    let fleet = Fleet::new(
        vec![PolicySpec {
            bot: input.bot.id.clone(),
            workspace: workspace.clone(),
            state_root: root.join("state"),
            shares: vec![],
            credentials: vec![],
            network: NetworkPolicy::none(),
            may_run: true,
        }],
        &Protected::new(&root.join("user"), &[]),
    )
    .unwrap();
    let policy = fleet.policy(&BotId::new("fixture").unwrap()).unwrap();
    let capabilities = omb_backend::harness_mcp::Capabilities::default();
    let invocation = ClaudeInvocation {
        expected_session_id: input.new_session_id,
        cwd: input.context.cwd,
        program: "/bin/bash".into(),
        args: vec![
            "-c".into(),
            r#"
            test -z "$FAKE_BACKEND_VALUE" || exit 1
            if IFS= read -r line < ../outside; then exit 2; fi
            printf '%s' "$HOME" > own
        "#
            .into(),
        ],
        env: BTreeMap::from([("FAKE_BACKEND_VALUE".into(), "fixture".into())]),
        files: vec![],
        hook_token_file: None,
        stdin: vec![],
    };
    let mut launch = invocation
        .prepare_launch(tempfile::tempdir().unwrap(), &capabilities, &request)
        .unwrap()
        .isolate_fixture(policy.clone());
    let output = launch.command().unwrap().output().await.unwrap();
    assert!(output.status.success());
    assert_eq!(
        fs::read_to_string(workspace.join("own")).unwrap(),
        root.join("state/home").to_str().unwrap()
    );
    launch.invocation.cwd = root.to_str().unwrap().into();
    assert_eq!(
        launch.command().unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
    launch.invocation.cwd = workspace.to_str().unwrap().into();
    fs::rename(&workspace, root.join("removed")).unwrap();
    assert!(launch.command().is_err());
}
