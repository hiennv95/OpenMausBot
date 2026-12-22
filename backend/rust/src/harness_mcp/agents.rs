use super::catalog::{AgentsCatalog, catalog, has, tool_name};
use super::json::Json;

const TOOL_GROUPS: [&str; 5] = ["meetings", "data", "pages", "images", "email"];
const ENFORCED_KEYWORDS: [&str; 8] = [
    "minLength",
    "maxLength",
    "minimum",
    "maximum",
    "minItems",
    "maxItems",
    "uniqueItems",
    "pattern",
];
const GENEROUS_MAX_LENGTH: f64 = 200.0;
const GENEROUS_MAX_ITEMS: f64 = 32.0;
const ALWAYS_LOAD_META: &str = "anthropic/alwaysLoad";

/// The `OMB_*` switches a turn gives the agents server: everything is off unless set to "1", except the switches that
/// are on unless set to "0".
#[derive(Debug, Clone, Default)]
pub struct Profile {
    pub skill_authoring: bool,
    pub skill_burger: bool,
    pub shared_computers: bool,
    pub voice_notes: bool,
    pub speech: bool,
    pub x_research: bool,
    pub research: bool,
    pub cloud_home: bool,
    pub memory_enabled: bool,
    pub chief: bool,
    pub teammate_skills: bool,
    pub bot_id: String,
    pub team: bool,
    pub board: bool,
    pub mausbot: bool,
    pub computer_selection: bool,
    pub local_vm: bool,
    pub room: bool,
    pub image_generation: bool,
    pub video_generation: bool,
    pub meetings: bool,
    pub app_hosting: bool,
    pub tools_off: Vec<&'static str>,
}

impl Profile {
    pub fn from_env(env: &dyn Fn(&str) -> Option<String>) -> Self {
        let on = |name: &str| env(name).as_deref() == Some("1");
        let not_off = |name: &str| env(name).as_deref() != Some("0");
        let named = env("OMB_TOOLS_OFF").unwrap_or_default();
        let named: Vec<&str> = named.split(',').collect();
        Self {
            skill_authoring: on("OMB_SKILL_AUTHORING_ENABLED"),
            skill_burger: not_off("OMB_SKILL_BURGER"),
            shared_computers: on("OMB_SHARED_COMPUTERS_ENABLED"),
            voice_notes: on("OMB_VOICE_NOTES"),
            speech: on("OMB_SPEECH"),
            x_research: on("OMB_X_RESEARCH"),
            research: on("OMB_RESEARCH"),
            cloud_home: on("OMB_CLOUD_HOME"),
            memory_enabled: not_off("OMB_MEMORY_ENABLED"),
            chief: on("OMB_CHIEF_OF_STAFF"),
            teammate_skills: not_off("OMB_TEAMMATE_SKILLS"),
            bot_id: env("OMB_BOT_ID").unwrap_or_default(),
            team: on("OMB_TEAM_PEOPLE"),
            board: on("OMB_TEAM_BOARD"),
            mausbot: on("OMB_MAUSBOT"),
            computer_selection: on("OMB_COMPUTER_SELECTION"),
            local_vm: not_off("OMB_LOCAL_VM"),
            room: on("OMB_ROOM"),
            image_generation: on("OMB_IMAGE_GENERATION"),
            video_generation: on("OMB_VIDEO_GENERATION"),
            meetings: on("OMB_MEETINGS"),
            app_hosting: on("OMB_APP_HOSTING"),
            tools_off: TOOL_GROUPS
                .into_iter()
                .filter(|group| named.contains(group))
                .collect(),
        }
    }
}

/// What the agents server lists, and may run, for one turn.
pub struct AgentsTools {
    pub available: Vec<Json>,
    pub listed: Vec<Json>,
}

/// Listing transforms the pinned server applies that this one does not.
#[derive(Debug, PartialEq, Eq)]
pub enum Unported {
    ToolBridge,
    SchemaProfile,
    ToolLimit,
}

pub fn agents_tools(env: &dyn Fn(&str) -> Option<String>) -> Result<AgentsTools, Unported> {
    if env("OMB_AGENTS_TOOL_BRIDGE").as_deref() == Some("1") {
        return Err(Unported::ToolBridge);
    }
    if env("OMB_TOOL_SCHEMA_PROFILE").is_some_and(|profile| !profile.is_empty()) {
        return Err(Unported::SchemaProfile);
    }
    if env("OMB_TOOL_LIMIT").is_some_and(|limit| {
        (1..=5).contains(&limit.len()) && limit.bytes().all(|byte| byte.is_ascii_digit())
    }) {
        return Err(Unported::ToolLimit);
    }
    let profile = Profile::from_env(env);
    let available = available_tools(&profile);
    let listed = if env("OMB_AGENTS_DEFER_TOOLS").as_deref() == Some("1") {
        with_defer_marks(&available, profile.chief)
    } else {
        available.clone()
    };
    Ok(AgentsTools { available, listed })
}

pub fn available_tools(profile: &Profile) -> Vec<Json> {
    let agents = &catalog().agents;
    let off: Vec<&String> = profile
        .tools_off
        .iter()
        .filter_map(|group| agents.tool_groups.get(*group))
        .flatten()
        .collect();
    let surface = if profile.cloud_home {
        Some(&agents.cloud_home_surface)
    } else if !profile.local_vm {
        Some(&agents.no_local_vm_surface)
    } else {
        None
    };
    catalog_tools(agents, profile)
        .into_iter()
        .filter(|tool| !off.iter().any(|name| *name == tool_name(tool)))
        .filter(|tool| surface.is_none() || !has(&agents.sets.local_vm, tool_name(tool)))
        .map(|tool| match surface {
            Some(surface) if tool_name(&tool) == "select_computer" => {
                let schema = tool.get("inputSchema").cloned().unwrap_or(Json::Null);
                let properties = Json::Object(vec![("surface".to_owned(), surface.clone())]);
                tool.with("inputSchema", schema.with("properties", properties))
            }
            _ => tool,
        })
        .map(|tool| {
            let description = tool
                .get("description")
                .and_then(Json::as_str)
                .unwrap_or_default();
            let schema =
                advertised_schema(tool.get("inputSchema").unwrap_or(&Json::Null), description);
            tool.with("inputSchema", schema)
        })
        .collect()
}

fn catalog_tools(agents: &AgentsCatalog, profile: &Profile) -> Vec<Json> {
    let sets = &agents.sets;
    let kept = |name: &str| {
        (profile.bot_id == agents.watcher_bot_id || !has(&sets.watcher, name))
            && (profile.memory_enabled
                || !["memory_update", "memory_log", "propose_team_memory"].contains(&name))
            && (profile.computer_selection || name != "select_computer")
            && (!profile.room || !has(&sets.room_refused, name))
            && (profile.room || !has(&sets.room_plan, name))
            && (profile.board || !has(&sets.board, name))
            && (profile.image_generation || !has(&sets.image, name))
            && (profile.video_generation || !has(&sets.video, name))
            && (profile.app_hosting || !has(&sets.hosting, name))
            && (profile.meetings || (!has(&sets.meeting, name) && name != "reset_cloud_computer"))
            && (profile.skill_burger || !has(&sets.workflow, name))
            && (profile.skill_authoring || !has(&sets.skill, name))
            && (profile.shared_computers || !has(&sets.shared_computer, name))
            && ((profile.shared_computers && profile.cloud_home && !profile.team)
                || !has(&sets.computer_ask, name))
            && if name == "send_voice_note" {
                profile.voice_notes
            } else {
                !has(&sets.speech, name) || profile.speech
            }
            && (!has(&sets.research, name)
                || (profile.x_research && (profile.research || has(&sets.x, name))))
            && (profile.chief || !has(&sets.chief_only, name))
    };
    let mut tools: Vec<Json> = agents
        .definitions
        .iter()
        .filter(|tool| kept(tool_name(tool)))
        .map(|tool| {
            let name = tool_name(tool);
            if name == "skill_manage" && !(profile.chief && profile.teammate_skills) {
                without_teammates(agents, tool)
            } else if !profile.chief && has(&sets.chief_target, name) {
                without_chief_target(agents, tool)
            } else {
                tool.clone()
            }
        })
        .collect();
    if profile.mausbot {
        tools.extend(agents.mausbot.iter().cloned());
    }
    tools
}

/// `String.prototype.replace` with a string pattern: the first occurrence only.
fn replace_first(text: &str, pattern: &str) -> String {
    text.replacen(pattern, "", 1)
}

fn properties_of(tool: &Json) -> &[(String, Json)] {
    tool.get("inputSchema")
        .and_then(|schema| schema.get("properties"))
        .and_then(Json::entries)
        .unwrap_or_default()
}

fn with_description_and_properties(
    tool: &Json,
    description: String,
    properties: Vec<(String, Json)>,
) -> Json {
    let schema = tool.get("inputSchema").cloned().unwrap_or(Json::Null);
    tool.with("description", Json::String(description)).with(
        "inputSchema",
        schema.with("properties", Json::Object(properties)),
    )
}

fn without_teammates(agents: &AgentsCatalog, tool: &Json) -> Json {
    let properties = properties_of(tool)
        .iter()
        .filter(|(key, _)| key != "changes")
        .map(
            |(key, value)| match value.get("enum").and_then(Json::as_array) {
                Some(options) if key == "action" => {
                    let kept = options
                        .iter()
                        .filter(|option| {
                            option.as_str() != Some(agents.chief_skill_action.as_str())
                        })
                        .cloned()
                        .collect();
                    (key.clone(), value.with("enum", Json::Array(kept)))
                }
                _ => (key.clone(), value.clone()),
            },
        )
        .collect();
    let description = tool
        .get("description")
        .and_then(Json::as_str)
        .unwrap_or_default();
    with_description_and_properties(
        tool,
        replace_first(description, &agents.chief_skills_target),
        properties,
    )
}

fn without_chief_target(agents: &AgentsCatalog, tool: &Json) -> Json {
    let properties = properties_of(tool)
        .iter()
        .filter(|(key, _)| !has(&agents.sets.chief_target_fields, key))
        .cloned()
        .collect();
    let description = tool
        .get("description")
        .and_then(Json::as_str)
        .unwrap_or_default();
    with_description_and_properties(
        tool,
        replace_first(description, &agents.chief_profile_target),
        properties,
    )
}

fn with_defer_marks(tools: &[Json], chief: bool) -> Vec<Json> {
    let agents = &catalog().agents;
    let loaded = if chief {
        &agents.chief_always_loaded
    } else {
        &agents.always_loaded
    };
    tools
        .iter()
        .map(|tool| {
            if has(loaded, tool_name(tool)) {
                return tool.clone();
            }
            let meta = match tool.get("_meta") {
                Some(meta @ Json::Object(_)) => meta.clone(),
                _ => Json::Object(Vec::new()),
            };
            tool.with("_meta", meta.with(ALWAYS_LOAD_META, Json::Bool(false)))
        })
        .collect()
}

/// The schema tools/list advertises: the full one less the bounds a model reads from the words or never comes near.
pub fn advertised_schema(schema: &Json, tool_words: &str) -> Json {
    compact(schema, tool_words)
}

fn compact(node: &Json, tool_words: &str) -> Json {
    let Json::Object(entries) = node else {
        return node.clone();
    };
    let description = node
        .get("description")
        .and_then(Json::as_str)
        .unwrap_or_default();
    let words = format!("{description} {tool_words}");
    let mut out = Vec::with_capacity(entries.len());
    for (key, value) in entries {
        if ENFORCED_KEYWORDS.contains(&key.as_str()) && left_out(key, value, node, &words) {
            continue;
        }
        let kept = match (key.as_str(), value) {
            ("properties", Json::Object(children)) => Json::Object(
                children
                    .iter()
                    .map(|(name, child)| (name.clone(), compact(child, tool_words)))
                    .collect(),
            ),
            ("items" | "additionalProperties", Json::Object(_)) => compact(value, tool_words),
            _ => value.clone(),
        };
        out.push((key.clone(), kept));
    }
    Json::Object(out)
}

fn left_out(keyword: &str, value: &Json, node: &Json, words: &str) -> bool {
    if keyword == "uniqueItems" {
        return true;
    }
    let Json::Number(number) = value else {
        return false;
    };
    let Some(amount) = number.as_f64() else {
        return false;
    };
    if stated(number, words) {
        return true;
    }
    match keyword {
        "minLength" | "minItems" => amount <= 1.0,
        "minimum" => node.get("type").and_then(Json::as_str) == Some("integer") && amount <= 1.0,
        "maxLength" => amount >= GENEROUS_MAX_LENGTH,
        "maxItems" => amount >= GENEROUS_MAX_ITEMS,
        _ => false,
    }
}

/// "1440" or "1,440" standing alone in `words`: not preceded by a digit, comma or dot, nor followed by a digit or comma.
fn stated(number: &serde_json::Number, words: &str) -> bool {
    let plain = js_number_text(number);
    let grouped = group_thousands(&plain);
    [plain.as_str(), grouped.as_str()].into_iter().any(|form| {
        words.match_indices(form).any(|(at, _)| {
            let before = words[..at].chars().next_back();
            let after = words[at + form.len()..].chars().next();
            !before.is_some_and(|c| c.is_ascii_digit() || c == ',' || c == '.')
                && !after.is_some_and(|c| c.is_ascii_digit() || c == ',')
        })
    })
}

/// `String(value)` for the integers and short decimals a schema bound holds.
fn js_number_text(number: &serde_json::Number) -> String {
    match number.as_f64() {
        Some(value) if value.fract() == 0.0 && value.abs() < 1e21 => format!("{value:.0}"),
        _ => number.to_string(),
    }
}

/// `String(value).replace(/\B(?=(\d{3})+(?!\d))/g, ",")`.
fn group_thousands(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len() + text.len() / 3);
    for (index, &byte) in bytes.iter().enumerate() {
        if index > 0 && byte.is_ascii_digit() && bytes[index - 1].is_ascii_digit() {
            let run = bytes[index..]
                .iter()
                .take_while(|b| b.is_ascii_digit())
                .count();
            if run % 3 == 0 && bytes.get(index + run).is_none_or(|b| !b.is_ascii_digit()) {
                out.push(',');
            }
        }
        out.push(byte as char);
    }
    out
}

/// The tool a call runs, by the pinned alias table: an alias as its action tool, any other name as it came.
pub fn resolved_tool<'a>(name: &'a str, arguments: &Json) -> &'a str {
    match name {
        "burst" => "swarm",
        "list_triggers" | "list_trigger_events" => "trigger_info",
        "create_trigger" => "trigger",
        "manage_trigger" if arguments.get("action").and_then(Json::as_str) == Some("delete") => {
            "delete_trigger"
        }
        "manage_trigger" => "trigger",
        "create_room" => "manage_room",
        "session_read" => "session_search",
        "update_widget" => "show_widget",
        "update_html" => "show_html",
        "x_user_posts" | "x_post" | "x_profile" => "x_search",
        _ => name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn number(value: u64) -> serde_json::Number {
        value.into()
    }

    #[test]
    fn burst_is_the_old_name_of_swarm() {
        let definitions = &catalog().agents.definitions;
        let names: Vec<&str> = definitions.iter().map(tool_name).collect();
        assert!(names.contains(&"swarm"));
        assert!(!names.contains(&"burst"));
        assert!(has(&catalog().agents.sets.room_refused, "swarm"));
        assert!(!has(&catalog().agents.sets.room_refused, "burst"));
        let arguments = Json::from(serde_json::json!({}));
        assert_eq!(resolved_tool("burst", &arguments), "swarm");
        assert_eq!(resolved_tool("swarm", &arguments), "swarm");
    }

    #[test]
    fn a_bound_counts_as_stated_only_where_it_stands_alone() {
        assert!(stated(&number(1440), "up to 1,440 minutes"));
        assert!(stated(&number(1440), "up to 1440."));
        assert!(!stated(&number(144), "up to 1440"));
        assert!(!stated(&number(40), "1.40 or 2,40"));
        assert_eq!(group_thousands("86400000"), "86,400,000");
        assert_eq!(group_thousands("999"), "999");
    }
}
