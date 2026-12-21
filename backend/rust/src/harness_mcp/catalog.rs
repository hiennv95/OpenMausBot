use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde::Deserialize;

use super::json::Json;

/// Generated from the pinned reference by `verification/harness-mcp-catalog.mjs`.
const CATALOG: &str = include_str!("catalog.json");

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Catalog {
    pub agents: AgentsCatalog,
    pub phone: ToolList,
    pub data: DataCatalog,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AgentsCatalog {
    pub definitions: Vec<Json>,
    pub mausbot: Vec<Json>,
    pub sets: NameSets,
    pub tool_groups: BTreeMap<String, Vec<String>>,
    pub always_loaded: Vec<String>,
    pub chief_always_loaded: Vec<String>,
    pub watcher_bot_id: String,
    pub chief_profile_target: String,
    pub chief_skill_action: String,
    pub chief_skills_target: String,
    pub cloud_home_surface: Json,
    pub no_local_vm_surface: Json,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct NameSets {
    pub skill: Vec<String>,
    pub shared_computer: Vec<String>,
    pub chief_only: Vec<String>,
    pub chief_target: Vec<String>,
    pub chief_target_fields: Vec<String>,
    pub watcher: Vec<String>,
    pub local_vm: Vec<String>,
    pub room_refused: Vec<String>,
    pub room_plan: Vec<String>,
    pub board: Vec<String>,
    pub image: Vec<String>,
    pub video: Vec<String>,
    pub hosting: Vec<String>,
    pub meeting: Vec<String>,
    pub workflow: Vec<String>,
    pub computer_ask: Vec<String>,
    pub speech: Vec<String>,
    pub research: Vec<String>,
    pub x: Vec<String>,
}

#[derive(Deserialize)]
pub(super) struct ToolList {
    pub tools: Vec<Json>,
}

#[derive(Deserialize)]
pub(super) struct DataCatalog {
    pub tools: Vec<Json>,
    pub instructions: String,
}

pub(super) fn catalog() -> &'static Catalog {
    static PARSED: OnceLock<Catalog> = OnceLock::new();
    PARSED.get_or_init(|| serde_json::from_str(CATALOG).expect("the embedded MCP catalog is valid"))
}

pub(super) fn has(set: &[String], name: &str) -> bool {
    set.iter().any(|member| member == name)
}

pub(super) fn tool_name(tool: &Json) -> &str {
    tool.get("name").and_then(Json::as_str).unwrap_or_default()
}
