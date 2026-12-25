use std::sync::{Arc, Weak};

use axum::response::Response;
use omb_backend::cloud_send::audience;
use omb_backend::harness_mcp::Capability;
use omb_backend::harness_mcp::SkillToolSource;
use omb_backend::registry::{self, Part};
use omb_backend::skills::bot::{BotSkills, SkillsSource};
use omb_backend::skills::library::RenameBot;
use omb_backend::skills::manage::{BatchAnswer, SkillCards, SkillManage, SwitchAnswer};
use omb_backend::skills::share::ShareBot;
use serde_json::{Value, json};

use super::skills::WorkspaceSkills;
use crate::workspace::{Workspace, history::Anchor};

const ROOM: &str = "skill authoring in a room";
const TOOLS_OFF: &str = "skill authoring for a bot with tools switched off";
/// What pinned Node answers when no parked turn took a settled card's continuation.
const SETTLEMENT_PENDING: &str =
    "The skill request settled, but its continuation could not be sent yet.";

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null | Value::Bool(false)) => false,
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(_) => true,
    }
}

/// `personLanguages.forThread` outside a Team Cloud: the language set on this server, else the one every app that
/// pinged it shows, else none (English).
pub(super) fn line_language(source: &WorkspaceSkills) -> Option<String> {
    if let Some(tag) = source.config()["language"].as_str() {
        return Some(tag.to_owned());
    }
    let file: Value = omb_backend::json_input::from_slice(
        &std::fs::read(source.directory.join("person-languages.json")).ok()?,
    )
    .ok()?;
    let tag = regex::Regex::new(r"\A[a-z]{2,3}(?:-[a-z0-9]{2,8}){0,3}\z").expect("language tag");
    let people = file["people"]
        .as_object()
        .filter(|_| file["version"] == 1)?;
    let mut heard = std::collections::BTreeSet::new();
    for (person, entry) in people {
        let language = entry["language"].as_str().filter(|text| tag.is_match(text));
        let (Some(language), true) = (language, entry["at"].is_number()) else {
            return None;
        };
        if person.is_empty() || person.chars().count() > 200 {
            return None;
        }
        heard.insert(language.to_owned());
    }
    (heard.len() == 1).then(|| heard.into_iter().next().expect("one language"))
}

/// The conversation's cards: written through the workspace's one message writer and announced as Node's store does.
pub(crate) struct WorkspaceCards {
    pub(super) workspace: Weak<Workspace>,
    pub(super) skills: WorkspaceSkills,
}

impl WorkspaceCards {
    fn roster(&self) -> Vec<Value> {
        self.skills.roster()
    }

    pub(super) fn in_room(&self, thread: &str) -> bool {
        let Some(workspace) = self.workspace.upgrade() else {
            return true;
        };
        let state = workspace.state.lock().expect("workspace lock");
        state.snapshot["groups"].as_array().is_none_or(|groups| {
            groups.iter().any(|group| {
                group["threadId"] == thread
                    || group["tasks"]
                        .as_array()
                        .is_some_and(|tasks| tasks.iter().any(|task| task["threadId"] == thread))
            })
        })
    }

    fn publish(&self, workspace: &Workspace, thread: &str, kind: &str, row: &Value) {
        let mut state = workspace.state.lock().expect("workspace lock");
        if let Some(bot) = state.snapshot["bots"]
            .as_array_mut()
            .and_then(|bots| bots.iter_mut().find(|bot| bot["threadId"] == thread))
        {
            crate::workspace::projection::append_snapshot(bot, row);
        }
        workspace.publish_frame(
            &mut state,
            kind,
            json!({ "threadId": thread, "message": row }),
        );
    }
}

impl SkillCards for WorkspaceCards {
    fn append(&self, thread_id: &str, message: Value) -> Result<(), String> {
        let workspace = self.workspace.upgrade().ok_or("the workspace is closing")?;
        let writes = workspace
            .writes
            .get()
            .ok_or("the workspace is not writable")?;
        let held = writes.writable.lease.blocking_lock();
        let row = writes
            .writable
            .messages
            .append_activity(&held, thread_id, message)
            .map_err(|error| error.to_string())?;
        self.publish(&workspace, thread_id, "message", &row);
        Ok(())
    }

    fn patch_card(&self, thread_id: &str, message_id: &str, card: Value) -> bool {
        let Some(workspace) = self.workspace.upgrade() else {
            return false;
        };
        let Some(writes) = workspace.writes.get() else {
            return false;
        };
        let held = writes.writable.lease.blocking_lock();
        let Ok(Some(row)) = writes.writable.messages.patch_row(
            &held,
            thread_id,
            message_id,
            json!({ "card": card }),
        ) else {
            return false;
        };
        self.publish(&workspace, thread_id, "message.patch", &row);
        true
    }

    fn open_skill_cards(&self, bot_id: &str, thread_id: &str) -> usize {
        let Some(workspace) = self.workspace.upgrade() else {
            return usize::MAX;
        };
        let Some(writes) = workspace.writes.get() else {
            return usize::MAX;
        };
        let Ok(Some(page)) = writes.history.page(thread_id, 500, Anchor::Latest) else {
            return usize::MAX;
        };
        page.active_branch()
            .iter()
            .filter(|message| {
                let card = &message["card"];
                (card["skillRequest"]["botId"] == bot_id || card["skillBatch"]["botId"] == bot_id)
                    && !truthy(card.get("answered"))
                    && !truthy(card.get("dismissed"))
            })
            .count()
    }

    fn language(&self, _thread_id: &str) -> Option<String> {
        line_language(&self.skills)
    }

    fn full_access(&self, bot_id: &str, thread_id: &str) -> bool {
        let Some(bot) = self.skills.raw_bot(bot_id) else {
            return false;
        };
        let task = bot["tasks"]
            .as_array()
            .and_then(|tasks| tasks.iter().find(|task| task["threadId"] == thread_id));
        task.and_then(|task| task["approvalMode"].as_str())
            .or_else(|| (bot["threadId"] == thread_id).then(|| bot["approvalMode"].as_str())?)
            == Some("full")
    }

    fn share_mode(&self) -> &'static str {
        let config = self.skills.config();
        if config["features"]["skillsLibrary"].as_bool() != Some(true) {
            return "off";
        }
        match config["features"]["shareLearnedSkills"].as_str() {
            Some("off") => "off",
            Some("auto") => "auto",
            _ => "ask",
        }
    }

    fn share_bots(&self) -> Vec<ShareBot> {
        self.roster()
            .iter()
            .map(|bot| ShareBot {
                id: bot["id"].as_str().unwrap_or_default().to_owned(),
                name: bot["name"].as_str().unwrap_or_default().to_owned(),
                section: bot["section"].as_str().map(str::to_owned),
                assigned_skills: bot["assignedSkills"].as_array().map(|names| {
                    names
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                }),
                visibility: Some(audience::stored(&bot["visibility"]).to_value()),
            })
            .collect()
    }

    fn rename_bots(&self) -> Option<Vec<RenameBot>> {
        Some(
            self.skills
                .bots()?
                .into_iter()
                .map(|bot| RenameBot {
                    id: bot.id,
                    created_at: bot.created_at,
                    assigned_skills: bot.assigned_skills,
                })
                .collect(),
        )
    }

    fn patch_assigned(&self, bot_id: &str, assigned: &[String]) {
        self.skills.patch_assigned(bot_id, assigned.to_vec());
    }

    fn source_audience(&self, bot: &ShareBot, thread_id: Option<&str>) -> Option<Value> {
        // Security: no audience reads as everyone, so rooms or bots that cannot be read narrow to admins.
        let (Ok(rooms), Ok(roster)) = (
            registry::read_part(&self.skills.directory, Part::Rooms),
            registry::read_part(&self.skills.directory, Part::Bots),
        ) else {
            return Some(json!("admins"));
        };
        let room = thread_id.and_then(|thread| {
            rooms.as_array()?.iter().find(|room| {
                room["threadId"] == thread
                    || room["tasks"]
                        .as_array()
                        .is_some_and(|tasks| tasks.iter().any(|task| task["threadId"] == thread))
            })
        });
        let Some(room) = room else {
            return bot.visibility.clone();
        };
        let members: Vec<Value> = room["memberIds"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|id| roster.as_array()?.iter().find(|bot| bot["id"] == *id))
            .map(|member| audience::stored(&member["visibility"]).to_value())
            .collect();
        let floor = room["audienceFloor"].clone();
        let mut all: Vec<&Value> = vec![&floor];
        all.extend(members.iter());
        let narrow = audience::narrowest(&all).to_value();
        let own = bot.visibility.clone().unwrap_or(Value::Null);
        Some(audience::intersect(&own, &narrow).to_value())
    }

    fn messages(&self, thread_id: &str) -> Vec<Value> {
        let Some(workspace) = self.workspace.upgrade() else {
            return Vec::new();
        };
        let Some(writes) = workspace.writes.get() else {
            return Vec::new();
        };
        writes
            .history
            .full(thread_id)
            .map(|page| page.messages)
            .unwrap_or_default()
    }

    fn owner_must_confirm(&self, bot_id: &str, thread_id: &str) -> bool {
        !self.skills.raw_bot(bot_id).is_some_and(|bot| {
            bot["threadId"] == thread_id
                || bot["tasks"]
                    .as_array()
                    .is_some_and(|tasks| tasks.iter().any(|task| task["threadId"] == thread_id))
        })
    }
}

/// `skills_list` and `skill_manage` for the turns of this workspace, over the same stores as the Skills page.
pub(crate) struct SkillTools {
    skills: BotSkills,
    source: WorkspaceSkills,
    cards: WorkspaceCards,
}

impl SkillTools {
    pub(crate) fn new(source: WorkspaceSkills) -> Self {
        Self {
            skills: BotSkills::new(source.directory.clone(), source.clone()),
            cards: WorkspaceCards {
                workspace: source.workspace.clone(),
                skills: source.clone(),
            },
            source,
        }
    }
}

pub(crate) struct SharedSkillTools(pub(crate) Arc<SkillTools>);

impl SkillToolSource for SharedSkillTools {
    fn skills(&self) -> &BotSkills {
        &self.0.skills
    }

    fn authoring_enabled(&self) -> bool {
        self.0.source.config()["features"]["skillAuthoring"].as_bool() != Some(false)
    }

    fn turn_writes_skills(&self, _capability: &Capability) -> bool {
        true
    }

    fn room_turn(&self, _capability: &Capability) -> Option<bool> {
        None
    }

    fn owns_thread(&self, bot_id: &str, thread_id: &str) -> bool {
        !self.0.cards.owner_must_confirm(bot_id, thread_id)
    }

    fn has_mcp_servers(&self, bot_id: &str) -> bool {
        truthy(self.0.source.config().get("mcpServers"))
            || self
                .0
                .source
                .raw_bot(bot_id)
                .is_some_and(|bot| truthy(bot.get("mcpServers")))
    }

    fn cards(&self) -> Option<&dyn SkillCards> {
        Some(&self.0.cards)
    }

    fn unported(&self, capability: &Capability) -> Option<&'static str> {
        let (bot, thread) = (&capability.bot_id, &capability.thread_id);
        if self.0.cards.in_room(thread) {
            return Some(ROOM);
        }
        let bot = self.0.source.raw_bot(bot)?;
        if truthy(bot.get("toolsOff")) || truthy(bot.get("toolScope")) {
            return Some(TOOLS_OFF);
        }
        None
    }
}

/// `answeringCardAs`: a card the person's answer closed carries who answered it.
fn stamp_answerer(
    writes: &crate::workspace::writable::CloudWrites,
    cards: &WorkspaceCards,
    thread: &str,
    request_id: &str,
) {
    let Ok(Some(row)) = writes.history.card_message(thread, request_id) else {
        return;
    };
    let mut card = row["card"].clone();
    if card.get("answeredBy").is_some()
        || card["answered"] == "unavailable"
        || !(truthy(card.get("answered")) || truthy(card.get("dismissed")))
    {
        return;
    }
    card["answeredBy"] = json!({ "kind": "loopback" });
    cards.patch_card(thread, row["id"].as_str().unwrap_or_default(), card);
}

/// `resumeSettledBatch`: whether the turn that asked needs no continuation, because the card still waits on items or
/// was continued. A turn is never parked on a skill card here, so nothing else continues it.
fn continued(
    writes: &crate::workspace::writable::CloudWrites,
    thread: &str,
    request_id: &str,
) -> bool {
    let Ok(Some(row)) = writes.history.card_message(thread, request_id) else {
        return false;
    };
    let card = &row["card"];
    card["skillBatch"]["items"].as_array().is_some_and(|items| {
        items
            .iter()
            .any(|item| item["status"] == "pending" && item["decision"].is_null())
    }) || truthy(card["skillBatch"].get("resumed"))
        || truthy(card["skillRequest"].get("resumed"))
        || truthy(card["skillRequest"].get("postTurnReview"))
}

/// What the person said about a skill card besides allow or deny.
#[derive(Default)]
pub(in crate::workspace) struct SkillAnswer {
    pub behavior: String,
    pub reviewed_sha256: Option<String>,
    pub decisions: Option<serde_json::Map<String, Value>>,
    pub reviewed_sha256_by_stage: Option<serde_json::Map<String, Value>>,
}

/// The person's answer on a skill card, ahead of any turn's question: `None` when the card is not a skill card.
pub(in crate::workspace) fn resolve_skill_card(
    workspace: &Arc<Workspace>,
    directory: &std::path::Path,
    thread: &str,
    request_id: &str,
    answer: SkillAnswer,
) -> Option<Response> {
    use axum::response::IntoResponse;
    let writes = workspace.writes.get()?;
    let row = writes.history.card_message(thread, request_id).ok()??;
    let card = &row["card"];
    if card["skillRequest"].is_null() && card["skillBatch"].is_null() {
        return None;
    }
    let _actor = omb_backend::skills::decisions::ActorGuard::new(json!({ "kind": "loopback" }));
    let unported = |what: &str| {
        Some(
            (
                axum::http::StatusCode::NOT_IMPLEMENTED,
                axum::Json(json!({ "error": format!("{what} is not ported to the Rust backend, so this call was not answered") })),
            )
                .into_response(),
        )
    };
    let batch = !card["skillBatch"].is_null();
    let request = &card["skillRequest"];
    let switch =
        ["enable", "disable", "delete"].contains(&request["action"].as_str().unwrap_or_default());
    if !batch && (truthy(request.get("teammates")) || truthy(request.get("allBots"))) {
        return unported("answering this skill card");
    }
    let source = WorkspaceSkills {
        workspace: Arc::downgrade(workspace),
        directory: directory.to_owned(),
    };
    let owner = |bot: &Value| {
        bot["threadId"] == thread
            || bot["tasks"]
                .as_array()
                .is_some_and(|tasks| tasks.iter().any(|task| task["threadId"] == thread))
    };
    let skills = BotSkills::new(directory.to_owned(), source.clone());
    let cards = WorkspaceCards {
        workspace: Arc::downgrade(workspace),
        skills: source.clone(),
    };
    let manage = SkillManage {
        skills: &skills,
        cards: &cards,
    };
    let reply = if batch {
        let bot_id = source
            .roster()
            .into_iter()
            .find(owner)
            .and_then(|bot| bot["id"].as_str().map(str::to_owned))
            .unwrap_or_default();
        let bot_name = source.bot(&bot_id).map(|bot| bot.name);
        manage.resolve_batch(
            &BatchAnswer {
                bot_id: &bot_id,
                bot_name,
                thread_id: thread,
                request_id,
                behavior: &answer.behavior,
                decisions: answer.decisions,
                reviewed_sha256_by_stage: answer.reviewed_sha256_by_stage,
            },
            row["id"].as_str().unwrap_or_default(),
            card,
        )
    } else {
        let bot_id = request["botId"].as_str().unwrap_or_default().to_owned();
        let bot_name = source.bot(&bot_id).map(|bot| bot.name);
        let thread_owner = source.raw_bot(&bot_id).is_some_and(|bot| owner(&bot));
        let sender = row["from"]["botId"].as_str().map(str::to_owned);
        // Node asks whose card it is by who sent it, else by whose main conversation it is; a card of another sender is refused.
        if sender.as_deref().is_some_and(|sender| sender != bot_id) || !thread_owner {
            return Some(
                (
                    axum::http::StatusCode::FORBIDDEN,
                    axum::Json(json!({ "error": "this skill request belongs to a different bot" })),
                )
                    .into_response(),
            );
        }
        let switched = SwitchAnswer {
            bot_id: &bot_id,
            bot_name,
            thread_id: thread,
            request_id,
            behavior: &answer.behavior,
            reviewed_sha256: answer.reviewed_sha256,
        };
        let id = row["id"].as_str().unwrap_or_default();
        if switch {
            manage.resolve_switch(&switched, id, card)
        } else {
            manage.resolve_write(&switched, id, card)
        }
    };
    let (status, mut body) = reply;
    if status == 200 && !truthy(card.get("answered")) && !truthy(card.get("dismissed")) {
        stamp_answerer(writes, &cards, thread, request_id);
    }
    if status == 200 {
        let mut ok = serde_json::Map::new();
        ok.insert("ok".into(), Value::Bool(true));
        if let Value::Object(rest) = body {
            let settled = truthy(rest.get("outcome"));
            ok.extend(rest);
            if settled
                && !continued(writes, thread, request_id)
                && !ok.contains_key("settlementPending")
            {
                ok.insert("settlementPending".into(), Value::Bool(true));
                ok.insert("message".into(), SETTLEMENT_PENDING.into());
            }
        }
        body = Value::Object(ok);
    }
    Some(
        (
            axum::http::StatusCode::from_u16(status)
                .unwrap_or(axum::http::StatusCode::INTERNAL_SERVER_ERROR),
            axum::Json(body),
        )
            .into_response(),
    )
}

/// `POST /api/threads/{id}/undo`: Undo of a change that applied on its own. Cards of other kinds are not ported.
pub(in crate::workspace) fn undo_applied_change(
    workspace: &Arc<Workspace>,
    directory: &std::path::Path,
    thread: &str,
    request_id: &str,
    actor: Value,
) -> (u16, Value) {
    let _actor = omb_backend::skills::decisions::ActorGuard::new(actor);
    let Some(writes) = workspace.writes.get() else {
        return (503, json!({ "error": "the workspace is not writable" }));
    };
    let Ok(Some(row)) = writes.history.card_message(thread, request_id) else {
        return (
            404,
            json!({ "error": "this change is no longer in the conversation" }),
        );
    };
    let card = &row["card"];
    let source = WorkspaceSkills {
        workspace: Arc::downgrade(workspace),
        directory: directory.to_owned(),
    };
    let bot_id = row["from"]["botId"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| {
            source
                .roster()
                .into_iter()
                .find(|bot| bot["threadId"] == thread)
                .and_then(|bot| bot["id"].as_str().map(str::to_owned))
        });
    let Some(bot_id) = bot_id else {
        return (400, json!({ "error": "this change has no valid owner" }));
    };
    if [
        "routineRequest",
        "webhookRequest",
        "appTriggerRequest",
        "waitRequest",
        "profileRequest",
        "modelRequest",
        "teamMemoryRequest",
        "teamSetupRequest",
        "appSettingRequest",
    ]
    .iter()
    .any(|key| !card[*key].is_null())
    {
        return (
            501,
            json!({ "error": "undoing this card is not ported to the Rust backend, so this call was not answered" }),
        );
    }
    if card["skillRequest"].is_null() {
        return (
            409,
            json!({ "error": "Only a change that applied on its own can be undone here." }),
        );
    }
    let skills = BotSkills::new(directory.to_owned(), source.clone());
    let cards = WorkspaceCards {
        workspace: Arc::downgrade(workspace),
        skills: source.clone(),
    };
    let bot_name = source.bot(&bot_id).map(|bot| bot.name);
    SkillManage {
        skills: &skills,
        cards: &cards,
    }
    .undo_applied(
        &bot_id,
        bot_name,
        thread,
        row["id"].as_str().unwrap_or_default(),
        card,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_share_from_a_workspace_that_cannot_be_read_reaches_admins_only() {
        let directory = tempfile::tempdir().unwrap();
        for file in ["bots.json", "groups.json"] {
            std::fs::write(directory.path().join(file), "{").unwrap();
        }
        let cards = WorkspaceCards {
            workspace: Weak::new(),
            skills: WorkspaceSkills {
                workspace: Weak::new(),
                directory: directory.path().to_owned(),
            },
        };
        let author = ShareBot {
            id: "author".into(),
            name: "Author".into(),
            section: None,
            assigned_skills: None,
            visibility: None,
        };
        assert_eq!(
            cards.source_audience(&author, Some("room")),
            Some(json!("admins"))
        );
    }
}
