use omb_backend::engine::claude_invocation::{
    AGENTS_TOKEN_PLACEHOLDER, Entries, PHONE_TOKEN_PLACEHOLDER, StdioMount,
};
use serde_json::Value;

fn flag(on: bool) -> String {
    if on { "1" } else { "0" }.to_owned()
}

fn chief_level(bot: &Value) -> bool {
    if bot["chiefOfStaff"] == true {
        return true;
    }
    let Some(default_bot) = bot["defaultBot"].as_object() else {
        return false;
    };
    default_bot
        .get("person")
        .and_then(Value::as_str)
        .is_none_or(|person| person.trim().is_empty())
}

/// The agents server for one turn. Host facts the Rust backend cannot read yet (a configured voice, research and
/// hosting credentials, meetings, the local VM runtime, cloud home, team) are reported off.
pub(super) fn agents_mount(
    backend: &str,
    harness_url: &str,
    config: &Value,
    bot: &Value,
    thread: &Value,
    thread_id: &str,
) -> StdioMount {
    let chief = chief_level(bot);
    let bot_driven = ["openedBy", "routineRunId"]
        .iter()
        .any(|key| !thread[key].is_null() && thread[key] != false && thread[key] != "")
        || thread["botApi"] == true;
    let tools_off = bot["toolsOff"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(",");
    let teammate_skills = config["teammateSkills"]
        .as_str()
        .map(|mode| mode.trim().to_lowercase())
        .is_none_or(|mode| mode != "off");
    let env: Entries<String> = [
        ("OMB_AGENTS_TOOL_BRIDGE", "0".to_owned()),
        ("OMB_HARNESS_URL", harness_url.to_owned()),
        (
            "OMB_BOT_ID",
            bot["id"].as_str().unwrap_or_default().to_owned(),
        ),
        ("OMB_THREAD_ID", thread_id.to_owned()),
        ("OMB_COMMS_TOKEN", AGENTS_TOKEN_PLACEHOLDER.to_owned()),
        (
            "OMB_SKILL_AUTHORING_ENABLED",
            flag(config["features"]["skillAuthoring"] != false),
        ),
        (
            "OMB_SKILL_BURGER",
            flag(config["features"]["skillBurger"] != false),
        ),
        ("OMB_MEMORY_ENABLED", flag(bot["memoryEnabled"] != false)),
        ("OMB_SHARED_COMPUTERS_ENABLED", flag(false)),
        ("OMB_CLOUD_HOME", flag(false)),
        ("OMB_TEAM_PEOPLE", flag(false)),
        ("OMB_TEAM_BOARD", flag(false)),
        ("OMB_ROOM", flag(false)),
        ("OMB_VOICE_NOTES", flag(false)),
        ("OMB_SPEECH", flag(cfg!(any(target_os = "macos", windows)))),
        ("OMB_X_RESEARCH", flag(false)),
        ("OMB_RESEARCH", flag(false)),
        ("OMB_CHIEF_OF_STAFF", flag(chief)),
        ("OMB_MAUSBOT", flag(chief && bot["defaultBot"].is_object())),
        ("OMB_TEAMMATE_SKILLS", flag(teammate_skills)),
        ("OMB_IMAGE_GENERATION", flag(true)),
        ("OMB_VIDEO_GENERATION", flag(true)),
        ("OMB_MEETINGS", flag(false)),
        ("OMB_APP_HOSTING", flag(false)),
        (
            "OMB_COMPUTER_SELECTION",
            flag(bot["computer"] != "off" && !bot_driven),
        ),
        ("OMB_LOCAL_VM", flag(false)),
        ("OMB_TOOLS_OFF", tools_off),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_owned(), value))
    .collect();
    StdioMount {
        command: backend.to_owned(),
        args: vec!["mcp".to_owned(), "agents".to_owned()],
        env,
    }
}

/// The USB phone server pinned Node mounts on every desktop turn of an engine with `phoneMcp`.
pub(super) fn phone_mount(backend: &str, harness_url: &str, host: &Entries<String>) -> StdioMount {
    let mut env: Entries<String> = [
        ("OMB_PHONE_TOKEN", PHONE_TOKEN_PLACEHOLDER.to_owned()),
        ("OMB_HARNESS_URL", harness_url.to_owned()),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_owned(), value))
    .collect();
    for key in ["OMB_ADB_PATH", "OMB_RESOURCES_PATH", "PH_ANDROID_SERIAL"] {
        if let Some(value) = host.get(key).filter(|value| !value.is_empty()) {
            env.set(key, value.clone());
        }
    }
    StdioMount {
        command: backend.to_owned(),
        args: vec!["mcp".to_owned(), "phone".to_owned()],
        env,
    }
}
