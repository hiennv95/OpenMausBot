use std::fs;
use std::path::{Path, PathBuf};

use omb_backend::engine::claude_invocation::ThreadRecord;
use omb_backend::engine::prompt::{
    HostPlatform, PromptWorkspace, Role, TranscriptLine, TurnClock, TurnHistory, TurnInput, build,
    build_for_claude,
};
use regex::Regex;
use serde_json::Value;

const SCENARIOS: [(&str, &str, bool); 6] = [
    ("new-thread", "Describe the engine invocation", true),
    ("resumed-thread", "And the second turn", false),
    ("model-selection", "Describe the engine invocation", true),
    ("soul-and-rules", "Describe the engine invocation", true),
    ("department", "Describe the engine invocation", true),
    ("skills", "Describe the engine invocation", true),
];

// verification/deviation-registry.md: iCloud Calendar is not on Rust, so its connect prompt is not sent.
const ICLOUD_TO_CONNECT: &str = " iCloud Calendar isn't connected. When a task needs the person's iCloud or Apple calendar, ask the person to connect it in Apps (iCloud Calendar) with their Apple ID and an app-specific password, then end the turn. Never ask for the password in chat.";

const IDS: [(&str, &str); 4] = [
    ("<bot id>", "bot-under-test"),
    ("<thread id>", "thread-under-test"),
    ("<other id 1>", "other-bot-1"),
    ("<other id 2>", "other-thread-2"),
];

fn golden(scenario: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../verification/baselines/2026-12-14-pinned/claude-invocation")
        .join(format!("{scenario}.json"));
    let text =
        fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    serde_json::from_str(&text).expect("golden JSON")
}

fn concrete(text: &str) -> String {
    IDS.iter().fold(text.to_owned(), |text, (placeholder, id)| {
        text.replace(placeholder, id)
    })
}

fn normalized(text: &str, data: &Path) -> String {
    let text = IDS.iter().fold(
        text.replace(data.to_str().expect("UTF-8 temp path"), "<data>"),
        |text, (placeholder, id)| text.replace(id, placeholder),
    );
    Regex::new(r"Current time when this message was sent: [^\n]*?\.")
        .expect("clock pattern")
        .replace_all(&text, "Current time when this message was sent: <time>.")
        .into_owned()
}

fn rebuilt(
    scenario: &str,
    text: &str,
    fresh: bool,
    thread: Option<&ThreadRecord>,
) -> (Value, [String; 3]) {
    let inputs = golden(scenario)["inputs"].clone();
    let data = tempfile::tempdir().expect("temp dir");
    for (path, contents) in inputs["promptFiles"].as_object().expect("promptFiles") {
        let target = data.path().join(concrete(path));
        fs::create_dir_all(target.parent().expect("parent")).expect("folders");
        fs::write(&target, concrete(contents.as_str().expect("file text"))).expect("file");
    }
    let ws = PromptWorkspace::load(data.path()).expect("workspace");
    let cwd = data
        .path()
        .join("task-workspaces/bot-under-test/thread-under-test");
    let input = TurnInput {
        bot_id: "bot-under-test",
        thread_id: "thread-under-test",
        cwd: Some(&cwd),
        platform: HostPlatform::MacOs,
        clock: Some(TurnClock {
            unix_ms: 1_797_236_146_772,
            zone: "UTC".into(),
            utc_offset_minutes: 0,
            generic_name: None,
        }),
        text,
        history: TurnHistory {
            transcript: vec![
                TranscriptLine {
                    role: Role::User,
                    text: "Persisted request".into(),
                },
                TranscriptLine {
                    role: Role::Assistant,
                    text: "Persisted reply".into(),
                },
            ],
            fresh,
            ..TurnHistory::default()
        },
        busy_teammates: Vec::new(),
        data_guide: false,
    };
    let prompt = match thread {
        Some(thread) => build_for_claude(&ws, &input, thread, "claude", true),
        None => build(&ws, &input),
    }
    .unwrap_or_else(|error| panic!("{scenario}: {error}"));
    let got =
        [prompt.stable, prompt.volatile, prompt.text].map(|part| normalized(&part, data.path()));
    (inputs, got)
}

#[test]
fn prompts_match_pinned_node_goldens() {
    for (scenario, text, fresh) in SCENARIOS {
        let (inputs, [stable, volatile, turn]) = rebuilt(scenario, text, fresh, None);
        assert_eq!(
            stable,
            inputs["systemStable"]
                .as_str()
                .expect("stable")
                .replace(ICLOUD_TO_CONNECT, ""),
            "{scenario}: stable system prompt"
        );
        assert_eq!(
            volatile,
            inputs["systemVolatile"].as_str().expect("volatile"),
            "{scenario}: volatile half"
        );
        assert_eq!(
            turn,
            inputs["text"].as_str().expect("text"),
            "{scenario}: turn text"
        );
    }
}

#[test]
fn provider_switch_replays_transcript_even_with_a_claude_cursor() {
    let thread: ThreadRecord = serde_json::from_value(serde_json::json!({
        "threadId": "thread-under-test",
        "lastInstanceId": "other",
        "resumeCursors": { "claude": "old-session" }
    }))
    .unwrap();
    let (inputs, [_, _, turn]) = rebuilt("new-thread", SCENARIOS[0].1, false, Some(&thread));
    assert_eq!(turn, inputs["text"].as_str().unwrap());
}
