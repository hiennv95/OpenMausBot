//! `skill_manage` from a bot's turn (`POST /api/internal/skills/stage` in pinned Node's `index.ts`,
//! `host/skill-switch-host.ts`, `skill-switch.ts`, `skill-patch.ts`, `skill-request-card.ts`): a bot writes, patches,
//! turns on, turns off or deletes one of its own skills. Its own learned-skill writes apply at once with a receipt and
//! Undo; a switch waits for the person's card where the conversation's owner must confirm.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use super::bot::{BotSkills, SkillBot};
use super::files::sha256_hex;
use super::learned::{File, LearnedSkills, STAGED_GIST_MAX, WriteInput, squeeze};
use super::library::RenameBot;
use super::md::{parse_skill_md, read_frontmatter};
use super::share::{
    Refused, Share, ShareBot, SharedUndo, SharedUpdate, audience_within, share_learned_skill,
    shared_skill_editable, undo_shared_learned_skill, update_shared_learned_skill,
};
use crate::template_privacy::redact_credentials;

/// What a skill change needs of the conversation: its cards, its owner's rule and its language.
pub trait SkillCards: Send + Sync {
    /// Appends a bot message to the conversation.
    fn append(&self, thread_id: &str, message: Value) -> Result<(), String>;
    /// Replaces one message's card; false when the message is gone.
    fn patch_card(&self, thread_id: &str, message_id: &str, card: Value) -> bool;
    /// Open skill cards of this bot in the conversation's active path.
    fn open_skill_cards(&self, bot_id: &str, thread_id: &str) -> usize;
    fn full_access(&self, bot_id: &str, thread_id: &str) -> bool;
    /// A Cloud guest drove the turn, or the conversation is not the bot's: its owner confirms each change.
    fn owner_must_confirm(&self, bot_id: &str, thread_id: &str) -> bool;
    /// The conversation's language, for the lines a person reads; None reads English.
    fn language(&self, _thread_id: &str) -> Option<String> {
        None
    }
    /// `server.skillSwitch.*` lines in `language`; English unless the host has the other packs.
    fn line(&self, language: Option<&str>, key: &str, name: &str) -> String {
        server_line(language, key).replace("{name}", name)
    }
    fn note_skill_change(&self, _bot_id: &str, _thread_id: &str) {}
    /// `serverLine(language, key, params)` for a line with named numbers in it.
    fn line_with(&self, language: Option<&str>, key: &str, params: &[(&str, usize)]) -> String {
        fill(&server_line(language, key), params)
    }
    /// `shareLearnedSkillsMode`: "off" while the library is off, else `features.shareLearnedSkills` ("ask" by default).
    fn share_mode(&self) -> &'static str {
        "off"
    }
    /// Every bot as a share sees it: its department, assigned skills and audience.
    fn share_bots(&self) -> Vec<ShareBot> {
        Vec::new()
    }
    /// Every bot as a library rename moves its assignments; None when the roster could not be read.
    fn rename_bots(&self) -> Option<Vec<RenameBot>> {
        None
    }
    fn patch_assigned(&self, _bot_id: &str, _assigned: &[String]) {}
    /// `sourceAudience`: the bot's audience, narrowed to the room's (its bots and its floor) when `thread_id` is a room.
    fn source_audience(&self, bot: &ShareBot, _thread_id: Option<&str>) -> Option<Value> {
        bot.visibility.clone()
    }
    /// The conversation's messages, oldest first, each with its `id`.
    fn messages(&self, _thread_id: &str) -> Vec<Value> {
        Vec::new()
    }
}

/// A line's `{name}`s filled in.
pub fn fill(template: &str, params: &[(&str, usize)]) -> String {
    params
        .iter()
        .fold(template.to_owned(), |text, (name, value)| {
            text.replace(&format!("{{{name}}}"), &value.to_string())
        })
}

/// `serverLine`'s template: the pack of `language` (else of its parent, else English), and English where that pack has
/// no words for the key. `server_lines.json` holds the packs the pinned server loads, for the keys skills use.
pub fn server_line(language: Option<&str>, key: &str) -> String {
    static PACKS: LazyLock<Map<String, Value>> = LazyLock::new(|| {
        crate::json_input::from_slice(include_bytes!("server_lines.json"))
            .expect("the skill server lines")
    });
    let mut candidate = language
        .map(|tag| crate::js_data::trim(tag).to_lowercase())
        .filter(|tag| !tag.is_empty())
        .unwrap_or_else(|| "en".to_owned());
    let pack = loop {
        let alias = match candidate.as_str() {
            "pt" => "pt-br",
            "zh-hant" | "zh-hk" | "zh-mo" => "zh-tw",
            other => other,
        };
        if let Some(pack) = PACKS.get(alias) {
            break pack;
        }
        match candidate.rfind('-') {
            Some(at) => candidate.truncate(at),
            None => break &PACKS["en"],
        }
    };
    pack.get(key)
        .and_then(Value::as_str)
        .unwrap_or_else(|| english_line(key))
        .to_owned()
}

/// The English of `src/locales/en.json` for the lines a skill switch writes.
pub fn english_line(key: &str) -> &'static str {
    match key {
        "server.skillSwitch.enable.title" => "Turn on skill \"{name}\"?",
        "server.skillSwitch.enable.body" => "The bot can use this skill again.",
        "server.skillSwitch.enable.done" => "Skill \"{name}\" turned on",
        "server.skillSwitch.disable.title" => "Turn off skill \"{name}\"?",
        "server.skillSwitch.disable.body" => {
            "The bot stops using this skill until it is turned on again. Nothing is deleted."
        }
        "server.skillSwitch.disable.done" => "Skill \"{name}\" turned off",
        "server.skillSwitch.delete.title" => "Delete skill \"{name}\"?",
        "server.skillSwitch.delete.body" => {
            "Removes this skill and all its files from the bot for good. Its SKILL.md is shown below, with any secrets hidden."
        }
        "server.skillSwitch.delete.done" => "Skill \"{name}\" deleted",
        "server.skillBatch.title" => "Apply {count} skill changes?",
        "server.skillBatch.body" => {
            "{count} learned skills. Review each item; approved skills apply individually and rejected ones stay untouched."
        }
        "server.skillBatch.progress" => {
            "Skill batch: {applied} applied, {rejected} rejected, {failed} failed"
        }
        "server.allBotsSkill.create.title" => "Put skill \"{name}\" on all your bots?",
        "server.allBotsSkill.create.done" => "Skill \"{name}\" is on all your bots",
        "server.allBotsSkill.update.title" => "Update skill \"{name}\" on all your bots?",
        "server.allBotsSkill.update.done" => "Skill \"{name}\" updated on all your bots",
        "server.allBotsSkill.delete.title" => "Remove skill \"{name}\" from all your bots?",
        "server.allBotsSkill.delete.done" => "Skill \"{name}\" removed from all your bots",
        "server.allBotsSkill.body" => {
            "Every bot of yours uses the same copy, including bots you add later. Turn it off for one bot on that bot's Skills page."
        }
        "server.allBotsSkill.deleteBody" => {
            "It goes from every bot of yours; a bot that had it before keeps its own copy. Its SKILL.md is shown below, with any secrets hidden."
        }
        "server.teammates.closedBy" => "Closed by @{bot}",
        "server.rooms.postedIn" => "Posted in {room}",
        _ => "",
    }
}

pub const UNDO_STALE: &str = "Changed since, so it can't be undone here.";
const PERSON_RULE_SOURCE: &str = "person-rule";
const TEAMMATE_SKILLS_NOT_PORTED: &str = "a Chief of Staff's change to teammates' skills";

pub type Reply = (u16, Value);

pub(super) fn failed(status: u16, error: impl Into<String>) -> Reply {
    (status, json!({ "error": error.into() }))
}

fn not_ported(what: &str) -> Reply {
    failed(
        501,
        format!("{what} is not ported to the Rust backend, so this call was not answered"),
    )
}

pub(super) fn redact(text: &str) -> String {
    redact_credentials(text, &[])
}

pub(super) fn trimmed(body: &Map<String, Value>, key: &str) -> String {
    body.get(key)
        .and_then(Value::as_str)
        .map(|text| crate::js_data::trim(text).to_owned())
        .unwrap_or_default()
}

fn holds_person_rules(skill_md: Option<&str>) -> bool {
    skill_md
        .and_then(read_frontmatter)
        .is_some_and(|fm| fm.fields.get("source").map(String::as_str) == Some(PERSON_RULE_SOURCE))
}

/// `markPersonRules`.
fn mark_person_rules(skill_md: &str) -> String {
    static BLOCK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?s)\A(\u{feff}?---\r?\n)(.*?)(\r?\n---)").expect("frontmatter")
    });
    static SOURCE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\Asource:").expect("source line"));
    if holds_person_rules(Some(skill_md)) {
        return skill_md.to_owned();
    }
    let Some(found) = BLOCK.captures(skill_md) else {
        return skill_md.to_owned();
    };
    let mut lines: Vec<&str> = found[2]
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .filter(|line| !SOURCE.is_match(line))
        .collect();
    let source_line = format!("source: {PERSON_RULE_SOURCE}");
    lines.push(&source_line);
    let whole = found.get(0).expect("whole match").end();
    format!(
        "{}{}{}{}",
        &found[1],
        lines.join("\n"),
        &found[3],
        &skill_md[whole..]
    )
}

/// `patchSkillText`.
fn patch_skill_text(current: &str, old: &str, new: &str) -> Result<String, String> {
    if old.is_empty() {
        return Err("patch needs old_string: the exact passage of SKILL.md to replace.".into());
    }
    if old == new {
        return Err("patch old_string and new_string are the same: nothing would change.".into());
    }
    let found = current.matches(old).count();
    if found == 0 {
        return Err("old_string is not in the current SKILL.md. Read the file again and copy the passage exactly, whitespace included.".into());
    }
    if found > 1 {
        return Err(format!(
            "old_string appears {found} times in SKILL.md. Include more of the text around it so it matches exactly once."
        ));
    }
    let skill_md = current.replacen(old, new, 1);
    let before = parse_skill_md(current);
    let after = parse_skill_md(&skill_md)
        .map_err(|error| format!("the patched SKILL.md is not valid: {error}"))?;
    if let Ok(before) = before
        && after.name != before.name
    {
        return Err(format!(
            "a patch cannot rename the skill: its name must stay \"{}\".",
            before.name
        ));
    }
    Ok(skill_md)
}

const TASK_FILLER: [&str; 36] = [
    "a",
    "an",
    "the",
    "of",
    "for",
    "to",
    "and",
    "in",
    "on",
    "with",
    "from",
    "my",
    "our",
    "your",
    "their",
    "person",
    "use",
    "when",
    "how",
    "do",
    "doing",
    "write",
    "writing",
    "make",
    "making",
    "create",
    "creating",
    "skill",
    "rule",
    "format",
    "style",
    "template",
    "structure",
    "structured",
    "guide",
    "guidelines",
];

fn task_words(text: &str) -> Vec<String> {
    static SPLIT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[^\p{L}\p{N}]+").expect("separator"));
    let mut out: Vec<String> = Vec::new();
    for word in SPLIT
        .split(&text.to_lowercase())
        .filter(|word| !word.is_empty())
    {
        let word = if crate::data::js_len(word) > 3 && word.ends_with('s') && !word.ends_with("ss")
        {
            &word[..word.len() - 1]
        } else {
            word
        };
        if !TASK_FILLER.contains(&word) && !out.iter().any(|known| known == word) {
            out.push(word.to_owned());
        }
    }
    out
}

fn same_words(held: &[String], wider: &[String]) -> bool {
    if held.is_empty() || held.iter().any(|word| !wider.contains(word)) {
        return false;
    }
    wider.len() == held.len() || (held.len() >= 2 && wider.len() == held.len() + 1)
}

fn use_when(description: &str) -> String {
    static USE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\buse when\s+([^.]*)").expect("use when"));
    USE.captures(description)
        .map(|found| found[1].to_owned())
        .unwrap_or_default()
}

/// `personRuleSkillFor`: the skill of the person's own rules a new one would duplicate.
fn person_rule_skill_for(skill_md: &str, texts: &[String]) -> Option<String> {
    let proposed = parse_skill_md(skill_md).ok()?;
    for text in texts {
        let Ok(existing) = parse_skill_md(text) else {
            continue;
        };
        if !holds_person_rules(Some(text)) {
            continue;
        }
        let same = same_words(&task_words(&existing.name), &task_words(&proposed.name)) || {
            let held = task_words(&use_when(&existing.description));
            let wanted = task_words(&use_when(&proposed.description));
            !held.is_empty()
                && held.len() == wanted.len()
                && held.iter().all(|word| wanted.contains(word))
        };
        if same {
            return Some(existing.name);
        }
    }
    None
}

/// The person's turn, as staging needs it.
pub struct Turn<'a> {
    pub from: &'a SkillBot,
    pub thread_id: &'a str,
    /// `connectorThread`.
    pub owns_thread: bool,
    pub active: &'a dyn Fn() -> bool,
}

pub struct SkillManage<'a> {
    pub skills: &'a BotSkills,
    pub cards: &'a dyn SkillCards,
}

fn learned(skills: &BotSkills) -> LearnedSkills<'_> {
    LearnedSkills {
        own: &skills.own,
        staged: &skills.staged,
    }
}

/// What a bot may switch: its own skill, one brought in from this computer, or one only the person changes.
struct Switchable {
    kind: &'static str,
    enabled: bool,
    text: Option<String>,
    source: Option<String>,
    description: Option<String>,
}

impl SkillManage<'_> {
    fn data_dir(&self) -> std::path::PathBuf {
        self.skills.own.data_dir().to_path_buf()
    }

    pub(super) fn decide(&self, row: Value) {
        if let Value::Object(row) = row {
            let _ = super::decisions::append(&self.data_dir(), row);
        }
    }

    pub(super) fn from_json(bot: &SkillBot) -> Value {
        let mut from = Map::new();
        from.insert("botId".into(), json!(bot.id));
        from.insert("name".into(), json!(bot.name));
        if let Some(color) = &bot.color {
            from.insert("color".into(), json!(color));
        }
        Value::Object(from)
    }

    /// `personRuleSkillTexts`.
    fn person_rule_texts(&self, bot_id: &str) -> Vec<String> {
        super::all_bots::own_list(self.skills, bot_id)
            .into_iter()
            .filter(|skill| {
                skill["enabled"] == true
                    && skill["editable"] == true
                    && skill.get("allBots") != Some(&Value::Bool(true))
            })
            .filter_map(|skill| {
                self.skills
                    .own
                    .read_file(bot_id, skill["name"].as_str().unwrap_or_default())
            })
            .filter(|text| holds_person_rules(Some(text)))
            .collect()
    }

    /// `skillWriteRequest`.
    fn write_request(
        &self,
        bot: &SkillBot,
        body: &Map<String, Value>,
    ) -> Result<Map<String, Value>, String> {
        let name = trimmed(body, "skill_name");
        if body.get("action") == Some(&json!("create"))
            && let Some(skill_md) = body.get("skill_md").and_then(Value::as_str)
            && let Some(duplicate) =
                person_rule_skill_for(skill_md, &self.person_rule_texts(&bot.id))
        {
            return Err(format!(
                "\"{duplicate}\" already holds the person's own rules for this kind of task: change it with action \"patch\" and skill_name \"{duplicate}\" instead of creating a second skill."
            ));
        }
        let mut request = body.clone();
        let base = if name.is_empty() {
            None
        } else {
            self.skills.read(bot, &name)
        };
        let patch = body.get("action") == Some(&json!("patch"));
        if patch {
            if name.is_empty() {
                return Err(
                    "skill_manage patch needs skill_name: the exact name from skills_list.".into(),
                );
            }
            let Some(current) = &base else {
                return Err(format!(
                    "no skill named \"{name}\" to patch: copy the exact name from skills_list, or create it."
                ));
            };
            let text = |key: &str| body.get(key).and_then(Value::as_str).unwrap_or_default();
            let patched = patch_skill_text(current, text("old_string"), text("new_string"))?;
            let source = body
                .get("source")
                .and_then(Value::as_str)
                .filter(|source| !crate::js_data::trim(source).is_empty())
                .unwrap_or("conversation");
            request.insert("action".into(), json!("update"));
            request.insert("skill_md".into(), json!(patched));
            request.insert("source".into(), json!(source));
        }
        let action = request
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let Some(skill_md) = request
            .get("skill_md")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .filter(|_| action == "create" || action == "update")
        else {
            return Ok(request);
        };
        let keeps = action == "update"
            && !name.is_empty()
            && holds_person_rules(self.skills.read(bot, &name).as_deref());
        if body.get("person_rules") == Some(&Value::Bool(true)) || patch || keeps {
            request.insert("skill_md".into(), json!(mark_person_rules(&skill_md)));
        }
        if action == "update"
            && let Some(base) = &base
        {
            request.insert("base_sha256".into(), json!(sha256_hex(base.as_bytes())));
        }
        Ok(request)
    }

    /// `appliesDirectly`.
    pub(super) fn level(&self, bot_id: &str, thread_id: &str) -> Option<&'static str> {
        if self.cards.owner_must_confirm(bot_id, thread_id) {
            return None;
        }
        Some(if self.cards.full_access(bot_id, thread_id) {
            "full-access"
        } else {
            "level"
        })
    }

    /// `skillProposalPersistence`.
    pub(super) fn persistence(&self, turn: &Turn, opens_card: bool) -> Result<(), Reply> {
        if !turn.owns_thread {
            return Err(failed(403, "source conversation does not belong to sender"));
        }
        if !opens_card || self.cards.full_access(&turn.from.id, turn.thread_id) {
            return Ok(());
        }
        if self.cards.open_skill_cards(&turn.from.id, turn.thread_id) >= 8 {
            return Err(failed(
                429,
                "confirm or cancel an existing learned-skill card first",
            ));
        }
        Ok(())
    }

    /// `POST /api/internal/skills/stage` once the turn may write skills.
    pub fn stage(&self, turn: &Turn, body: &Value) -> Reply {
        let Some(body) = body.as_object() else {
            return failed(400, "action must be \"create\", \"update\" or \"import\"");
        };
        let received = match self.write_request(turn.from, body) {
            Ok(received) => received,
            Err(error) => return failed(422, error),
        };
        if !turn.owns_thread {
            return failed(403, "source conversation does not belong to sender");
        }
        let action = received
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if action == "teammates" {
            return not_ported(TEAMMATE_SKILLS_NOT_PORTED);
        }
        if let Some(everywhere) = self.stage_all_bots(turn, &received) {
            return everywhere;
        }
        if matches!(action.as_str(), "enable" | "disable" | "delete") {
            let direct = self.level(&turn.from.id, turn.thread_id);
            return self.switch(turn, &action, &received, direct);
        }
        if action == "rename" {
            let direct = self.level(&turn.from.id, turn.thread_id);
            return self.harness_rename(
                turn,
                &trimmed(&received, "skill_name"),
                &trimmed(&received, "new_name"),
                received.get("base_revision"),
                direct,
            );
        }
        if action == "import" {
            return not_ported("importing a skill from GitHub, skills.sh or an MCP server");
        }
        if !(turn.active)() {
            return failed(401, crate::harness_mcp::TURN_ENDED_REFUSAL);
        }
        if action == "batch" {
            return self.batch(turn, &received);
        }
        let direct = self.level(&turn.from.id, turn.thread_id).unwrap_or("level");
        if let Err(refused) = self.persistence(turn, false) {
            return refused;
        }
        if action != "create" && action != "update" {
            return failed(400, "action must be \"create\", \"update\" or \"import\"");
        }
        let skill_md = received
            .get("skill_md")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if crate::js_data::trim(&skill_md).is_empty() {
            return failed(
                400,
                "skill_manage needs skill_md: the full SKILL.md including YAML frontmatter, for example ---\\nname: file-expense\\ndescription: Files an expense in the company portal.\\n---\\n\\n# File expense\\n",
            );
        }
        let source = trimmed(&received, "source");
        if source.is_empty() {
            return failed(400, "source must be a URL, folder, or \"conversation\"");
        }
        let target = trimmed(&received, "skill_name");
        if action == "update" && target.is_empty() {
            return failed(400, "skill_name is required when action is update");
        }
        let references = match parse_references(received.get("references")) {
            Ok(references) => references,
            Err(error) => return failed(400, error),
        };
        if action == "update" && self.editable(&turn.from.id, &target) {
            if !references.is_empty() {
                return failed(
                    400,
                    "A skill shared through the team library cannot keep reference files yet; put that guidance in SKILL.md.",
                );
            }
            let level = self.level(&turn.from.id, turn.thread_id);
            return self.harness_update(
                turn,
                &target,
                &skill_md,
                received.get("gist"),
                received.get("base_revision"),
                level,
            );
        }
        let mut files = vec![("SKILL.md".to_owned(), skill_md)];
        files.extend(references);
        let store = learned(self.skills);
        let staged = match store.stage(
            &turn.from.id,
            WriteInput {
                action: action.clone(),
                target_name: (!target.is_empty()).then_some(target),
                files,
                gist: received
                    .get("gist")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                source: Some(learn_source(&source)),
                keep_references: true,
            },
        ) {
            Ok(staged) => staged,
            Err(error) => return failed(422, error),
        };
        let applied = match self.apply_own(turn, &staged, direct) {
            Ok(applied) => applied,
            Err(error) => return (422, json!({ "state": "failed", "error": error })),
        };
        let name = staged["name"].as_str().unwrap_or_default();
        let mut answer = json!({
            "state": "applied", "stagedId": staged["id"], "name": name, "action": staged["action"],
            "gist": staged["gist"], "warnings": staged["warnings"],
        });
        for (key, value) in applied.as_object().into_iter().flatten() {
            answer[key] = value.clone();
        }
        answer["summary"] = json!(format!(
            "Skill {name} {}.",
            if action == "create" {
                "enabled"
            } else {
                "updated"
            }
        ));
        (201, answer)
    }

    /// `previousSkillVersion`: what Undo puts back after an update.
    fn previous_version(&self, bot_id: &str, staged: &Map<String, Value>) -> Option<Value> {
        if staged["action"] != "update" {
            return None;
        }
        let name = staged["name"].as_str()?;
        let preview = self.skills.own.read_file(bot_id, name)?;
        let references = self.skills.own.references(bot_id, name)?;
        let source = self
            .skills
            .own
            .list(bot_id)
            .into_iter()
            .find(|skill| skill["name"] == name)?
            .get("source")?
            .as_str()?
            .to_owned();
        if source.is_empty() {
            return None;
        }
        let mut previous = Map::new();
        previous.insert("preview".into(), json!(preview));
        previous.insert("source".into(), json!(source));
        if !references.is_empty() {
            previous.insert("references".into(), files_json(&references));
        }
        Some(Value::Object(previous))
    }

    /// `skillRequestData`: what a card holds of a staged write.
    fn request_data(
        bot_id: &str,
        thread_id: &str,
        request_id: &str,
        staged: &Map<String, Value>,
    ) -> Map<String, Value> {
        let mut payload = Map::new();
        payload.insert("version".into(), json!(1));
        payload.insert("requestId".into(), json!(request_id));
        payload.insert("botId".into(), json!(bot_id));
        payload.insert("threadId".into(), json!(thread_id));
        payload.insert("stagedId".into(), staged["id"].clone());
        payload.insert("action".into(), staged["action"].clone());
        payload.insert("name".into(), staged["name"].clone());
        if let Some(from) = staged
            .get("from")
            .filter(|from| from.as_str().is_some_and(|from| !from.is_empty()))
        {
            payload.insert("from".into(), from.clone());
        }
        payload.insert("gist".into(), staged["gist"].clone());
        payload.insert("source".into(), staged["source"].clone());
        let preview = staged["files"]
            .as_array()
            .and_then(|files| files.iter().find(|file| file["path"] == "SKILL.md"))
            .map_or(json!(""), |file| file["content"].clone());
        payload.insert("preview".into(), preview);
        payload.insert("sha256".into(), staged["sha256"].clone());
        if let Some(references_sha) = staged.get("referencesSha256") {
            let files: Vec<Value> = staged["files"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|file| file["path"] != "SKILL.md")
                .cloned()
                .collect();
            payload.insert("references".into(), Value::Array(files));
            payload.insert("referencesSha256".into(), references_sha.clone());
        }
        payload.insert("warnings".into(), staged["warnings"].clone());
        payload.insert(
            "createdAt".into(),
            json!(jiff::Timestamp::now().as_millisecond()),
        );
        payload
    }

    /// `appendSkillRequestCard(…, applied: true)`: the receipt of a write that applied on its own.
    fn receipt(
        &self,
        turn: &Turn,
        staged: &Map<String, Value>,
        previous: Option<Value>,
    ) -> Result<(String, String), String> {
        self.receipt_shared(turn, staged, previous, None)
    }

    /// The receipt, with the team share a shared skill's update made.
    fn receipt_shared(
        &self,
        turn: &Turn,
        staged: &Map<String, Value>,
        previous: Option<Value>,
        shared: Option<Value>,
    ) -> Result<(String, String), String> {
        let name = staged["name"].as_str().unwrap_or_default();
        let gist = staged["gist"].as_str().unwrap_or_default();
        let create = staged["action"] == "create";
        if staged["action"] == "rename" {
            let from = staged["from"].as_str().unwrap_or_default();
            let request_id = uuid::Uuid::new_v4().to_string();
            let payload = Self::request_data(&turn.from.id, turn.thread_id, &request_id, staged);
            self.cards.note_skill_change(&turn.from.id, turn.thread_id);
            self.cards.append(
                turn.thread_id,
                json!({
                    "role": "bot", "kind": "options", "from": Self::from_json(turn.from),
                    "card": {
                        "title": format!("Skill \"{from}\" renamed to \"{name}\""),
                        "subtitle": format!("{gist}\n\nAssignments, sharing and its files move with it."),
                        "options": [], "answered": "allow", "autoApplied": true,
                        "requestId": request_id, "tool": "stage_skill", "skillRequest": Value::Object(payload),
                    },
                }),
            )?;
            return Ok((
                request_id,
                format!("Renamed skill \"{from}\" to \"{name}\"."),
            ));
        }
        let references = staged["files"].as_array().map_or(0, |files| {
            files
                .iter()
                .filter(|file| file["path"] != "SKILL.md")
                .count()
        });
        let note = if references > 0 {
            format!(
                " It keeps {references} reference file{} the bot reads when needed.",
                if references == 1 { "" } else { "s" }
            )
        } else {
            String::new()
        };
        let title = if create {
            format!("Enable skill \"{name}\"?")
        } else {
            format!("Update skill \"{name}\"?")
        };
        let subtitle = format!(
            "{}\n\nAdds one line to the prompt index; the body is read only when used.{note}",
            if gist.is_empty() { name } else { gist }
        );
        let request_id = uuid::Uuid::new_v4().to_string();
        let mut payload = Self::request_data(&turn.from.id, turn.thread_id, &request_id, staged);
        if let Some(previous) = previous {
            payload.insert("previous".into(), previous);
        }
        if let Some(shared) = shared {
            payload.insert("shared".into(), shared);
        }
        self.cards.note_skill_change(&turn.from.id, turn.thread_id);
        let done = format!(
            "Skill \"{name}\" {}",
            if create { "enabled" } else { "updated" }
        );
        self.cards.append(
            turn.thread_id,
            json!({
                "role": "bot", "kind": "options", "from": Self::from_json(turn.from),
                "card": {
                    "title": done, "subtitle": subtitle, "options": [], "answered": "allow", "autoApplied": true,
                    "requestId": request_id, "tool": "stage_skill", "skillRequest": Value::Object(payload),
                },
            }),
        )?;
        let summary = squeeze_end(&format!("{title} {gist}"));
        Ok((request_id, summary))
    }

    /// `switchableSkill`.
    fn switchable(&self, bot: &SkillBot, name: &str) -> Option<Switchable> {
        if let Some(own) = self
            .skills
            .own
            .list(&bot.id)
            .into_iter()
            .find(|skill| skill["name"] == name)
        {
            let source = own["source"].as_str().unwrap_or_default().to_owned();
            return Some(Switchable {
                kind: if source.starts_with("org:") {
                    "fixed"
                } else {
                    "own"
                },
                enabled: own["enabled"] == true,
                text: self.skills.own.read_file(&bot.id, name),
                source: Some(source),
                description: own["description"].as_str().map(str::to_owned),
            });
        }
        let seen = self
            .skills
            .list(bot, &bot.thread_id)
            .into_iter()
            .find(|skill| skill["name"] == name)?;
        let imported = seen["origin"] == "imported";
        Some(Switchable {
            kind: if imported { "imported" } else { "fixed" },
            enabled: seen["enabled"] == true,
            text: if imported {
                self.skills.read(bot, name)
            } else {
                None
            },
            source: seen["source"].as_str().map(str::to_owned),
            description: seen["description"].as_str().map(str::to_owned),
        })
    }

    /// `skillSwitchTarget`: (preview, sha256, contentSha256, source, gist).
    fn switch_target(
        name: &str,
        action: &str,
        skill: Option<&Switchable>,
    ) -> Result<Map<String, Value>, String> {
        let Some(skill) = skill else {
            return Err(format!(
                "no skill named \"{name}\"; copy the exact name from skills_list"
            ));
        };
        if skill.kind == "fixed" {
            return Err(format!(
                "skill \"{name}\" is shared with this bot, not its own; only the person can change it, in the bot's Skills settings"
            ));
        }
        if action == "delete" && skill.kind == "imported" {
            return Err(format!(
                "skill \"{name}\" comes from this computer and can't be deleted from one bot; turn it off instead (action \"disable\"), or the person can remove it in the bot's Skills settings"
            ));
        }
        if action == "enable" && skill.kind == "imported" {
            return Err(format!(
                "skill \"{name}\" comes from this computer; only the person can turn it on, in the bot's Skills settings"
            ));
        }
        if action == "enable" && skill.enabled {
            return Err(format!("skill \"{name}\" is already on"));
        }
        if action == "disable" && !skill.enabled {
            return Err(format!("skill \"{name}\" is already off"));
        }
        let Some(text) = &skill.text else {
            return Err(format!(
                "skill \"{name}\" changed outside OpenMausBot and can't be shown for review; the person can fix it in the bot's Skills settings"
            ));
        };
        let preview = redact(text);
        let mut target = Map::new();
        target.insert("sha256".into(), json!(sha256_hex(preview.as_bytes())));
        target.insert("preview".into(), json!(preview));
        target.insert(
            "contentSha256".into(),
            json!(sha256_hex(format!("{}\0{text}", skill.kind).as_bytes())),
        );
        if let Some(source) = skill.source.as_deref().filter(|source| !source.is_empty()) {
            target.insert("source".into(), json!(redact(source)));
        }
        let gist = crate::data::js_slice(
            &squeeze(&redact(skill.description.as_deref().unwrap_or_default())),
            STAGED_GIST_MAX,
        );
        target.insert("gist".into(), json!(gist));
        Ok(target)
    }

    fn pin_path(&self, request_id: &str) -> std::path::PathBuf {
        self.data_dir()
            .join("skill-switch")
            .join(format!("{request_id}.sha256"))
    }

    fn apply_switch(
        &self,
        bot_id: &str,
        name: &str,
        action: &str,
        kind: Option<&str>,
    ) -> Result<(), String> {
        if action == "delete" {
            return self.skills.own.remove(bot_id, name);
        }
        let on = action == "enable";
        if kind == Some("imported") {
            self.skills.imported.set_enabled(bot_id, name, on).map(drop)
        } else {
            self.skills.own.set_enabled(bot_id, name, on).map(drop)
        }
    }

    fn switch_copy(
        &self,
        thread_id: &str,
        action: &str,
        name: &str,
        gist: &str,
    ) -> (String, String, &'static str, String) {
        let language = self.cards.language(thread_id);
        let line = |part: &str| {
            self.cards.line(
                language.as_deref(),
                &format!("server.skillSwitch.{action}.{part}"),
                name,
            )
        };
        let lead = if gist.is_empty() {
            String::new()
        } else {
            format!("{gist}\n\n")
        };
        let option = match action {
            "enable" => "Turn on",
            "disable" => "Turn off",
            _ => "Delete",
        };
        (
            line("title"),
            format!("{lead}{}", line("body")),
            option,
            line("done"),
        )
    }

    /// `createSkillSwitchHost().stage`.
    fn switch(
        &self,
        turn: &Turn,
        action: &str,
        body: &Map<String, Value>,
        direct: Option<&'static str>,
    ) -> Reply {
        let name = trimmed(body, "skill_name");
        if name.is_empty() {
            return failed(
                400,
                format!("skill_name is required when action is {action}"),
            );
        }
        if let Err(refused) = self.persistence(turn, direct.is_none()) {
            return refused;
        }
        let current = self.switchable(turn.from, &name);
        let target = match Self::switch_target(&name, action, current.as_ref()) {
            Ok(target) => target,
            Err(error) => return failed(422, error),
        };
        let request_id = uuid::Uuid::new_v4().to_string();
        let gist = target["gist"].as_str().unwrap_or_default().to_owned();
        let (title, subtitle, option, done) =
            self.switch_copy(turn.thread_id, action, &name, &gist);
        let card = |applied: Option<Option<Value>>| {
            let mut payload = Map::new();
            payload.insert("version".into(), json!(1));
            payload.insert("requestId".into(), json!(request_id));
            payload.insert("botId".into(), json!(turn.from.id));
            payload.insert("threadId".into(), json!(turn.thread_id));
            payload.insert("stagedId".into(), json!(format!("switch-{request_id}")));
            payload.insert("action".into(), json!(action));
            payload.insert("name".into(), json!(name));
            payload.insert("gist".into(), json!(gist));
            if let Some(source) = target.get("source") {
                payload.insert("source".into(), source.clone());
            }
            payload.insert("preview".into(), target["preview"].clone());
            payload.insert("sha256".into(), target["sha256"].clone());
            payload.insert("warnings".into(), json!([]));
            payload.insert(
                "createdAt".into(),
                json!(jiff::Timestamp::now().as_millisecond()),
            );
            if let Some(Some(previous)) = &applied {
                payload.insert("previous".into(), previous.clone());
            }
            let mut card = Map::new();
            card.insert(
                "title".into(),
                json!(if applied.is_some() { &done } else { &title }),
            );
            card.insert("subtitle".into(), json!(subtitle));
            card.insert(
                "options".into(),
                if applied.is_some() {
                    json!([])
                } else {
                    json!([option, "Deny"])
                },
            );
            if applied.is_some() {
                card.insert("answered".into(), json!("allow"));
                card.insert("autoApplied".into(), json!(true));
            }
            card.insert("requestId".into(), json!(request_id));
            card.insert("tool".into(), json!("stage_skill"));
            card.insert("skillRequest".into(), Value::Object(payload));
            json!({ "role": "bot", "kind": "options", "from": Self::from_json(turn.from), "card": Value::Object(card) })
        };
        if let Some(direct) = direct {
            let previous = if action == "delete" {
                current
                    .as_ref()
                    .and_then(|skill| self.deleted_files(&turn.from.id, &name, skill))
            } else {
                None
            };
            if let Err(error) = self.apply_switch(
                &turn.from.id,
                &name,
                action,
                current.as_ref().map(|skill| skill.kind),
            ) {
                return (422, json!({ "state": "failed", "error": error }));
            }
            if let Err(error) = self.cards.append(turn.thread_id, card(Some(previous))) {
                return failed(500, error);
            }
            self.decide(json!({
                "threadId": turn.thread_id, "requestId": request_id, "botId": turn.from.id, "botName": turn.from.name,
                "tool": "stage_skill", "summary": done, "decision": "auto-approved", "source": direct,
            }));
            self.cards.note_skill_change(&turn.from.id, turn.thread_id);
            return (
                201,
                json!({ "state": "applied", "name": name, "action": action, "gist": gist, "warnings": [], "summary": format!("{done}.") }),
            );
        }
        let pin = self.pin_path(&request_id);
        let pinned =
            super::files::make_private_dir(pin.parent().expect("pin folder")).and_then(|()| {
                crate::memory::store::write_atomic(
                    &pin,
                    target["contentSha256"].as_str().unwrap_or_default(),
                )
            });
        if let Err(error) = pinned {
            return failed(500, error.to_string());
        }
        if let Err(error) = self.cards.append(turn.thread_id, card(None)) {
            let _ = std::fs::remove_file(&pin);
            return failed(500, error);
        }
        self.decide(json!({
            "threadId": turn.thread_id, "requestId": request_id, "botId": turn.from.id, "botName": turn.from.name,
            "tool": "stage_skill", "summary": title, "decision": "card-shown", "source": "skill",
        }));
        (
            201,
            json!({ "state": "pending", "name": name, "action": action, "gist": gist, "warnings": [], "summary": title }),
        )
    }

    /// `deletedSkillFiles`: what Undo needs to bring a deleted skill back.
    fn deleted_files(&self, bot_id: &str, name: &str, skill: &Switchable) -> Option<Value> {
        if skill.kind != "own" {
            return None;
        }
        let text = skill.text.as_ref()?;
        let source = skill.source.as_ref().filter(|source| !source.is_empty())?;
        let references = self.skills.own.references(bot_id, name)?;
        let mut previous = Map::new();
        previous.insert("preview".into(), json!(text));
        previous.insert("source".into(), json!(source));
        if !references.is_empty() {
            previous.insert("references".into(), files_json(&references));
        }
        if !skill.enabled {
            previous.insert("enabled".into(), json!(false));
        }
        Some(Value::Object(previous))
    }

    /// The person's answer on a switch card (`createSkillSwitchHost().resolve`).
    pub fn resolve_switch(&self, answer: &SwitchAnswer, message_id: &str, card: &Value) -> Reply {
        let request = &card["skillRequest"];
        let request_id = request["requestId"].as_str().unwrap_or_default();
        let name = request["name"].as_str().unwrap_or_default();
        let action = request["action"].as_str().unwrap_or_default();
        if card
            .get("answered")
            .is_some_and(|answered| !answered.is_null())
            || card.get("dismissed") == Some(&Value::Bool(true))
        {
            let outcome = if card["answered"] == "allow" {
                "allowed-once"
            } else {
                "rejected"
            };
            return (200, json!({ "outcome": outcome, "alreadySettled": true }));
        }
        let decided = |decision: &str| {
            let mut row = Map::new();
            row.insert("threadId".into(), json!(answer.thread_id));
            row.insert("requestId".into(), json!(answer.request_id));
            row.insert("botId".into(), json!(answer.bot_id));
            if let Some(bot_name) = &answer.bot_name {
                row.insert("botName".into(), json!(bot_name));
            }
            row.insert("tool".into(), card["tool"].clone());
            row.insert("summary".into(), card["subtitle"].clone());
            row.insert("decision".into(), json!(decision));
            row.insert("source".into(), json!("user"));
            Value::Object(row)
        };
        let patched = |changes: &[(&str, Value)], removed: &[&str]| {
            let mut next = card.clone();
            for key in removed {
                if let Some(object) = next.as_object_mut() {
                    object.shift_remove(*key);
                }
            }
            for (key, value) in changes {
                next[*key] = value.clone();
            }
            next
        };
        if answer.behavior != "allow" {
            self.cards.patch_card(
                answer.thread_id,
                message_id,
                patched(
                    &[("answered", json!("deny")), ("dismissed", json!(true))],
                    &["held"],
                ),
            );
            let _ = std::fs::remove_file(self.pin_path(request_id));
            self.decide(decided("user-denied"));
            return (200, json!({ "outcome": "rejected" }));
        }
        let sha = request["sha256"].as_str().unwrap_or_default();
        if sha.is_empty() || answer.reviewed_sha256.as_deref() != Some(sha) {
            return failed(
                409,
                "reviewedSha256 must match the skill shown on the approval card",
            );
        }
        if request_id != answer.request_id || request["threadId"] != answer.thread_id {
            return failed(422, "this approval card no longer matches its skill");
        }
        let bot = self.skills.source().bot(answer.bot_id);
        let current = bot.as_ref().and_then(|bot| self.switchable(bot, name));
        let pin = std::fs::read_to_string(self.pin_path(request_id)).unwrap_or_default();
        let still = Self::switch_target(name, action, current.as_ref()).and_then(|target| {
            if target["contentSha256"] == pin.as_str() {
                Ok(())
            } else {
                Err(format!("skill \"{name}\" changed after this card was shown; ask the bot to propose it again"))
            }
        });
        let applied = still.and_then(|()| {
            self.apply_switch(
                answer.bot_id,
                name,
                action,
                current.as_ref().map(|skill| skill.kind),
            )
        });
        if let Err(error) = applied {
            self.cards.patch_card(
                answer.thread_id,
                message_id,
                patched(&[("held", json!(error))], &[]),
            );
            return failed(422, error);
        }
        let (_, _, _, done) = self.switch_copy(answer.thread_id, action, name, "");
        self.cards.patch_card(
            answer.thread_id,
            message_id,
            patched(
                &[("answered", json!("allow")), ("title", json!(done))],
                &["held"],
            ),
        );
        self.cards
            .note_skill_change(answer.bot_id, answer.thread_id);
        self.decide(decided("user-approved"));
        let _ = std::fs::remove_file(self.pin_path(request_id));
        (200, json!({ "outcome": "allowed-once" }))
    }

    /// `resolveSkillRequest` for a create, update or patch card: a receipt that applied on its own is settled, an open
    /// one applies its staged copy only when the person reviewed exactly that copy.
    pub fn resolve_write(&self, answer: &SwitchAnswer, message_id: &str, card: &Value) -> Reply {
        let request = &card["skillRequest"];
        let staged_id = request["stagedId"].as_str().unwrap_or_default();
        let store = learned(self.skills);
        let decided = |decision: &str| {
            let mut row = Map::new();
            row.insert("threadId".into(), json!(answer.thread_id));
            row.insert("requestId".into(), json!(answer.request_id));
            row.insert("botId".into(), json!(answer.bot_id));
            if let Some(bot_name) = &answer.bot_name {
                row.insert("botName".into(), json!(bot_name));
            }
            row.insert("tool".into(), card["tool"].clone());
            row.insert("summary".into(), card["subtitle"].clone());
            row.insert("decision".into(), json!(decision));
            row.insert("source".into(), json!("user"));
            Value::Object(row)
        };
        let patched = |changes: &[(&str, Value)], removed: &[&str]| {
            let mut next = card.clone();
            for key in removed {
                if let Some(object) = next.as_object_mut() {
                    object.shift_remove(*key);
                }
            }
            for (key, value) in changes {
                next[*key] = value.clone();
            }
            next
        };
        let allowed = || (200, json!({ "outcome": "allowed-once" }));
        if truthy(card.get("answered")) || truthy(card.get("dismissed")) {
            let cleaned = store.reject(answer.bot_id, staged_id);
            if cleaned == Ok(true) && card["answered"] != "allow" {
                self.cards.patch_card(
                    answer.thread_id,
                    message_id,
                    patched(
                        &[("answered", json!("allow")), ("dismissed", json!(false))],
                        &["held"],
                    ),
                );
                return (
                    200,
                    json!({ "outcome": "allowed-once", "alreadySettled": true }),
                );
            }
            let outcome = if card["answered"] == "allow" {
                "allowed-once"
            } else {
                "rejected"
            };
            return (200, json!({ "outcome": outcome, "alreadySettled": true }));
        }
        if answer.behavior != "allow" {
            match store.reject(answer.bot_id, staged_id) {
                Err(error) if error != "no such staged skill" => return failed(409, error),
                Ok(true) => {
                    self.cards.patch_card(
                        answer.thread_id,
                        message_id,
                        patched(
                            &[("answered", json!("allow")), ("dismissed", json!(false))],
                            &["held"],
                        ),
                    );
                    self.decide(decided("user-approved"));
                    return allowed();
                }
                _ => {}
            }
            self.cards.patch_card(
                answer.thread_id,
                message_id,
                patched(
                    &[("answered", json!("deny")), ("dismissed", json!(true))],
                    &["held"],
                ),
            );
            self.decide(decided("user-denied"));
            return (200, json!({ "outcome": "rejected" }));
        }
        let (Some(preview), Some(sha)) = (request["preview"].as_str(), request["sha256"].as_str())
        else {
            return failed(
                409,
                "this proposal was created by an older build — deny it and ask the bot to create it again",
            );
        };
        if answer.reviewed_sha256.as_deref() != Some(sha) {
            return failed(
                409,
                "reviewedSha256 must match the skill shown on the approval card",
            );
        }
        let references: Vec<(String, Vec<u8>)> = request["references"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|file| {
                (
                    file["path"].as_str().unwrap_or_default().to_owned(),
                    file["content"]
                        .as_str()
                        .unwrap_or_default()
                        .as_bytes()
                        .to_vec(),
                )
            })
            .collect();
        let references_sha = super::own::references_sha256(&references);
        if sha256_hex(preview.as_bytes()) != sha
            || references_sha.as_deref() != request.get("referencesSha256").and_then(Value::as_str)
        {
            return failed(
                422,
                "the skill preview changed after review — deny and recreate it",
            );
        }
        let mismatch = || failed(422, "the staged skill no longer matches this approval card");
        let staged = store.staged.writes(answer.bot_id).get(staged_id).cloned();
        let Some(staged) = staged else {
            let replayed = store.apply(
                answer.bot_id,
                staged_id,
                Some(sha),
                Some(references_sha.as_deref()),
                &mut |_| Ok(()),
            );
            let Ok(replayed) = replayed else {
                return mismatch();
            };
            if replayed["name"] != request["name"] || replayed["source"] != request["source"] {
                return mismatch();
            }
            if !self.cards.patch_card(
                answer.thread_id,
                message_id,
                patched(&[("answered", json!("allow"))], &["held"]),
            ) {
                return failed(
                    409,
                    "the learned-skill approval card is no longer available",
                );
            }
            self.decide(decided("user-approved"));
            return allowed();
        };
        if request["requestId"] != answer.request_id
            || request["threadId"] != answer.thread_id
            || staged["action"] != request["action"]
            || staged["name"] != request["name"]
            || staged["source"] != request["source"]
            || staged["sha256"] != request["sha256"]
            || staged.get("referencesSha256") != request.get("referencesSha256")
        {
            return mismatch();
        }
        let applied = store.apply(
            answer.bot_id,
            staged_id,
            Some(sha),
            Some(references_sha.as_deref()),
            &mut |_| {
                if self.cards.patch_card(
                    answer.thread_id,
                    message_id,
                    patched(&[("answered", json!("allow"))], &["held"]),
                ) {
                    Ok(())
                } else {
                    Err("the learned-skill approval card is no longer available".into())
                }
            },
        );
        if let Err(error) = applied {
            self.cards.patch_card(
                answer.thread_id,
                message_id,
                patched(&[("held", json!(error))], &[]),
            );
            return failed(422, error);
        }
        self.decide(decided("user-approved"));
        allowed()
    }

    /// Undo from a receipt (`undoSkillCard`): a switch or the bot's own write, refused once the skill moved on.
    pub fn undo(&self, bot_id: &str, thread_id: &str, message_id: &str, card: &Value) -> Reply {
        let request = &card["skillRequest"];
        if card.get("undone") == Some(&Value::Bool(true)) {
            return (200, json!({ "state": "already_undone" }));
        }
        if card.get("autoApplied") != Some(&Value::Bool(true)) || card["answered"] != "allow" {
            return failed(
                409,
                "Only a change that applied on its own can be undone here.",
            );
        }
        if request["botId"] != bot_id || request["threadId"] != thread_id {
            return failed(403, "this skill request belongs to a different bot");
        }
        if request.get("teammates").is_some() {
            return not_ported(TEAMMATE_SKILLS_NOT_PORTED);
        }
        if request.get("allBots").is_some() {
            return self.undo_all_bots(bot_id, thread_id, message_id, card);
        }
        let name = request["name"].as_str().unwrap_or_default();
        let action = request["action"].as_str().unwrap_or_default();
        if action == "rename" {
            return self.undo_rename(bot_id, thread_id, message_id, card);
        }
        if request.get("shared").is_some() && !matches!(action, "enable" | "disable" | "delete") {
            return self.undo_receipt(bot_id, thread_id, message_id, card);
        }
        let undone: Result<bool, String> = if matches!(action, "enable" | "disable" | "delete") {
            let Some(bot) = self.skills.source().bot(bot_id) else {
                return failed(400, "this change has no valid owner");
            };
            let current = self.switchable(&bot, name);
            if action == "delete" {
                let Some(previous) = request.get("previous") else {
                    return failed(409, "This change can't be undone here.");
                };
                if current.is_some() {
                    Ok(false)
                } else {
                    self.recreate(
                        bot_id,
                        previous,
                        request["gist"].as_str().unwrap_or_default(),
                    )
                }
            } else {
                let back = if action == "enable" {
                    "disable"
                } else {
                    "enable"
                };
                match &current {
                    Some(skill)
                        if skill.kind != "fixed" && skill.enabled == (action == "enable") =>
                    {
                        self.apply_switch(bot_id, name, back, Some(skill.kind))
                            .map(|()| true)
                    }
                    _ => Ok(false),
                }
            }
        } else {
            let previous = request.get("previous").map(|previous| {
                (
                    previous["preview"].as_str().unwrap_or_default().to_owned(),
                    previous["source"].as_str().unwrap_or_default().to_owned(),
                    files_of(&previous["references"]),
                )
            });
            learned(self.skills).undo(
                bot_id,
                request["stagedId"].as_str().unwrap_or_default(),
                name,
                action,
                previous,
            )
        };
        match undone {
            Ok(false) => (409, json!({ "error": UNDO_STALE, "stale": true })),
            Err(error) => failed(409, error),
            Ok(true) => {
                let mut next = card.clone();
                next["undone"] = json!(true);
                self.cards.patch_card(thread_id, message_id, next);
                if matches!(action, "enable" | "disable" | "delete") {
                    self.cards.note_skill_change(bot_id, thread_id);
                }
                (200, json!({ "state": "undone" }))
            }
        }
    }

    /// `undoAppliedChange` for a skill card: Undo from the person, answered as the route does.
    pub fn undo_applied(
        &self,
        bot_id: &str,
        bot_name: Option<String>,
        thread_id: &str,
        message_id: &str,
        card: &Value,
    ) -> Reply {
        let (status, body) = self.undo(bot_id, thread_id, message_id, card);
        if status != 200 {
            let mut body = body;
            if body.get("stale") == Some(&Value::Bool(true))
                && let Some(object) = body.as_object_mut()
            {
                object.shift_remove("stale");
                object.insert("code".into(), json!("changed-since"));
            }
            return (status, body);
        }
        if body["state"] == "undone" {
            let mut row = Map::new();
            row.insert("threadId".into(), json!(thread_id));
            row.insert("requestId".into(), card["requestId"].clone());
            row.insert("botId".into(), json!(bot_id));
            if let Some(bot_name) = bot_name {
                row.insert("botName".into(), json!(bot_name));
            }
            row.insert("tool".into(), card["tool"].clone());
            row.insert("summary".into(), card["subtitle"].clone());
            row.insert("decision".into(), json!("user-undone"));
            row.insert("source".into(), json!("user"));
            self.decide(Value::Object(row));
        }
        let mut answer = json!({ "ok": true, "undone": true });
        if body["state"] == "already_undone" {
            answer["alreadyUndone"] = json!(true);
        }
        (200, answer)
    }

    /// Brings a deleted skill back as the bot's own learned skill.
    fn recreate(&self, bot_id: &str, previous: &Value, gist: &str) -> Result<bool, String> {
        let mut files = vec![(
            "SKILL.md".to_owned(),
            previous["preview"].as_str().unwrap_or_default().to_owned(),
        )];
        files.extend(files_of(&previous["references"]));
        let store = learned(self.skills);
        let staged = store.stage(
            bot_id,
            WriteInput {
                action: "create".into(),
                target_name: None,
                files,
                gist: Some(gist.to_owned()),
                source: previous["source"].as_str().map(str::to_owned),
                keep_references: true,
            },
        )?;
        if let Err(error) = store.apply_with_receipt(bot_id, &staged, &mut |_| Ok(())) {
            let _ = store.reject(bot_id, staged["id"].as_str().unwrap_or_default());
            return Err(error);
        }
        if previous.get("enabled") == Some(&Value::Bool(false)) {
            self.skills.own.set_enabled(
                bot_id,
                staged["name"].as_str().unwrap_or_default(),
                false,
            )?;
        }
        Ok(true)
    }
}

/// A person's answer on a switch card.
pub struct SwitchAnswer<'a> {
    pub bot_id: &'a str,
    pub bot_name: Option<String>,
    pub thread_id: &'a str,
    pub request_id: &'a str,
    pub behavior: &'a str,
    pub reviewed_sha256: Option<String>,
}

fn squeeze_end(text: &str) -> String {
    crate::js_data::trim(text).to_owned()
}

/// `learnSource`.
pub(super) fn learn_source(request: &str) -> String {
    let compact = squeeze(request);
    let body = if compact.is_empty() {
        "conversation".to_owned()
    } else {
        compact
    };
    format!(
        "{}{}",
        super::own::LEARN_SOURCE_PREFIX,
        crate::data::js_slice(&body, 180)
    )
}

/// `parseSkillManageReferences`.
pub(super) fn parse_references(value: Option<&Value>) -> Result<Vec<File>, String> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let error = || {
        "references must be a list of { path: \"references/<topic>.md\", content } objects"
            .to_owned()
    };
    let items = value.as_array().ok_or_else(error)?;
    items
        .iter()
        .map(|file| {
            match (
                file.get("path").and_then(Value::as_str),
                file.get("content").and_then(Value::as_str),
            ) {
                (Some(path), Some(content)) => {
                    Ok((crate::js_data::trim(path).to_owned(), content.to_owned()))
                }
                _ => Err(error()),
            }
        })
        .collect()
}

fn files_json(files: &[File]) -> Value {
    Value::Array(
        files
            .iter()
            .map(|(path, content)| json!({ "path": path, "content": content }))
            .collect(),
    )
}

fn files_of(value: &Value) -> Vec<File> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .map(|file| {
            (
                file["path"].as_str().unwrap_or_default().to_owned(),
                file["content"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}

/// The person's answer on a batch card: one decision for every item, or one per item.
pub struct BatchAnswer<'a> {
    pub bot_id: &'a str,
    pub bot_name: Option<String>,
    pub thread_id: &'a str,
    pub request_id: &'a str,
    pub behavior: &'a str,
    pub decisions: Option<Map<String, Value>>,
    pub reviewed_sha256_by_stage: Option<Map<String, Value>>,
}

const BATCH_SETTLEMENT: &str = "Skill changes applied. Recording their outcomes could not finish; do not approve this batch again.";

fn count(batch: &Value, status: &str) -> usize {
    batch["items"].as_array().map_or(0, |items| {
        items.iter().filter(|item| item["status"] == status).count()
    })
}

/// `skillBatchSummary`: (complete, text, outcome).
pub fn batch_summary(batch: &Value) -> (bool, String, &'static str) {
    let parts = format!(
        "{} applied, {} rejected, {} failed, {} pending",
        count(batch, "applied"),
        count(batch, "rejected"),
        count(batch, "failed"),
        count(batch, "pending")
    );
    let complete = count(batch, "pending") == 0;
    let items = batch["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| {
            let error = item["error"]
                .as_str()
                .filter(|error| !error.is_empty())
                .map(|error| format!(" — {error}"))
                .unwrap_or_default();
            format!(
                "- {}: {}{error}",
                item["name"].as_str().unwrap_or_default(),
                item["status"].as_str().unwrap_or_default()
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let settlement = batch["settlementMessage"]
        .as_str()
        .filter(|text| !text.is_empty())
        .map(|text| format!("\n{text}"))
        .unwrap_or_default();
    let ending = if complete {
        "\nContinue the original request; verify the applied skills and report partial completion or failures plainly."
    } else {
        ""
    };
    let text = format!(
        "Skill batch {}: {parts}.\n{items}{settlement}{ending}",
        batch["batchId"].as_str().unwrap_or_default()
    );
    let undecided = batch["items"].as_array().is_none_or(|items| {
        items
            .iter()
            .all(|item| item.get("decision").is_none_or(Value::is_null))
    });
    let allowed = batch["items"]
        .as_array()
        .is_some_and(|items| items.iter().any(|item| item["decision"] == "allow"))
        || (undecided && count(batch, "applied") + count(batch, "failed") > 0);
    (
        complete,
        text,
        if allowed { "allowed-once" } else { "rejected" },
    )
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0),
        Some(_) => true,
    }
}

impl SkillManage<'_> {
    /// `makeSkillBatch`.
    fn make_batch(bot_id: &str, thread_id: &str, staged: &[Map<String, Value>]) -> Value {
        let batch_id = uuid::Uuid::new_v4().to_string();
        let items: Vec<Value> = staged
            .iter()
            .map(|entry| {
                let request_id = format!("{batch_id}:{}", entry["id"].as_str().unwrap_or_default());
                let mut item = Self::request_data(bot_id, thread_id, &request_id, entry);
                item.insert("status".into(), json!("pending"));
                Value::Object(item)
            })
            .collect();
        json!({
            "version": 1, "batchId": batch_id, "botId": bot_id, "threadId": thread_id, "items": items,
            "decisionVersion": 0, "createdAt": jiff::Timestamp::now().as_millisecond(),
        })
    }

    /// The batch card's `appendCard`: (request id, summary).
    fn append_batch_card(&self, turn: &Turn, batch: &Value) -> Result<(String, String), String> {
        let language = self.cards.language(turn.thread_id);
        let items = batch["items"].as_array().map_or(0, Vec::len);
        let title = self.cards.line_with(
            language.as_deref(),
            "server.skillBatch.title",
            &[("count", items)],
        );
        let subtitle = self.cards.line_with(
            language.as_deref(),
            "server.skillBatch.body",
            &[("count", items)],
        );
        let request_id = batch["batchId"].as_str().unwrap_or_default().to_owned();
        self.cards.append(
            turn.thread_id,
            json!({
                "role": "bot", "kind": "options", "from": Self::from_json(turn.from),
                "card": { "title": title, "subtitle": subtitle, "options": ["Apply", "Deny"], "requestId": request_id, "tool": "stage_skill", "skillBatch": batch },
            }),
        )?;
        self.cards.note_skill_change(&turn.from.id, turn.thread_id);
        self.decide(json!({
            "threadId": turn.thread_id, "requestId": request_id, "botId": turn.from.id, "botName": turn.from.name,
            "tool": "stage_skill", "summary": subtitle, "decision": "card-shown", "source": "skill",
        }));
        Ok((request_id, title))
    }

    /// `applyOwnStagedSkill`: the write applied with its receipt card and decision row.
    fn apply_own(
        &self,
        turn: &Turn,
        staged: &Map<String, Value>,
        direct: &str,
    ) -> Result<Value, String> {
        let store = learned(self.skills);
        let previous = self.previous_version(&turn.from.id, staged);
        let mut record = |_: &Value| -> Result<(), String> {
            let (request_id, summary) = self.receipt(turn, staged, previous.clone())?;
            self.decide(json!({
                "threadId": turn.thread_id, "requestId": request_id, "botId": turn.from.id, "botName": turn.from.name,
                "tool": "stage_skill", "summary": summary, "decision": "auto-approved", "source": direct,
            }));
            Ok(())
        };
        let applied = store.apply_with_receipt(&turn.from.id, staged, &mut record);
        if applied.is_err() {
            let _ = store.reject(&turn.from.id, staged["id"].as_str().unwrap_or_default());
        }
        applied.map(|applied| self.after_own_apply(&turn.from.id, turn.thread_id, staged, applied))
    }

    /// `stageSkillBatch`: 2 to 20 writes staged together, each applied with its receipt, or held on one card for the
    /// person when the conversation does not apply writes on its own.
    fn batch(&self, turn: &Turn, received: &Map<String, Value>) -> Reply {
        if truthy(received.get("all_bots")) || truthy(received.get("changes")) {
            return failed(400, "batch cannot be combined with all_bots or teammates");
        }
        let value = received.get("skills").cloned().unwrap_or(Value::Null);
        let Some(items) = value
            .as_array()
            .filter(|items| (2..=20).contains(&items.len()) && items.iter().all(Value::is_object))
        else {
            return failed(400, "skill_manage batch needs 2 to 20 skill objects");
        };
        let mut prepared: Vec<Map<String, Value>> = Vec::new();
        for item in items {
            let body = match self.write_request(turn.from, item.as_object().expect("checked")) {
                Ok(body) => body,
                Err(error) => return failed(422, error),
            };
            let action = body
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if action == "import" {
                return not_ported("importing a skill from GitHub, skills.sh or an MCP server");
            }
            if action != "create" && action != "update" {
                return failed(400, "batch items support create, update or import only");
            }
            if !body
                .get("skill_md")
                .and_then(Value::as_str)
                .is_some_and(|text| !crate::js_data::trim(text).is_empty())
            {
                return failed(400, "every batch item needs its full skill_md");
            }
            if !body
                .get("source")
                .and_then(Value::as_str)
                .is_some_and(|text| !crate::js_data::trim(text).is_empty())
            {
                return failed(400, "every batch item needs source");
            }
            if action == "update" && trimmed(&body, "skill_name").is_empty() {
                return failed(400, "skill_name is required for every batch update");
            }
            if action == "update" && self.editable(&turn.from.id, &trimmed(&body, "skill_name")) {
                return failed(
                    409,
                    format!(
                        "shared library skill \"{}\" must be updated on its own, not in a batch",
                        trimmed(&body, "skill_name")
                    ),
                );
            }
            prepared.push(body);
        }
        let store = learned(self.skills);
        let release = |staged: &[Map<String, Value>]| {
            for entry in staged {
                let _ = store.reject(&turn.from.id, entry["id"].as_str().unwrap_or_default());
            }
        };
        let mut staged: Vec<Map<String, Value>> = Vec::new();
        for body in &prepared {
            let references = match parse_references(body.get("references")) {
                Ok(references) => references,
                Err(error) => {
                    release(&staged);
                    return failed(400, error);
                }
            };
            let target = trimmed(body, "skill_name");
            let action = body["action"].as_str().unwrap_or_default().to_owned();
            if action == "update"
                && !target.is_empty()
                && let Some(base) = body.get("base_sha256").and_then(Value::as_str)
                && self
                    .skills
                    .own
                    .manifest(&turn.from.id)
                    .get(&target)
                    .and_then(|entry| entry["sha256"].as_str())
                    != Some(base)
            {
                release(&staged);
                return failed(
                    409,
                    format!(
                        "skill \"{target}\" changed while this batch was being prepared — propose it again"
                    ),
                );
            }
            let mut files = vec![(
                "SKILL.md".to_owned(),
                body["skill_md"].as_str().unwrap_or_default().to_owned(),
            )];
            files.extend(references);
            match store.stage(
                &turn.from.id,
                WriteInput {
                    action,
                    target_name: (!target.is_empty()).then_some(target),
                    files,
                    gist: body.get("gist").and_then(Value::as_str).map(str::to_owned),
                    source: Some(learn_source(&trimmed(body, "source"))),
                    keep_references: true,
                },
            ) {
                Ok(entry) => staged.push(entry),
                Err(error) => {
                    release(&staged);
                    return failed(422, error);
                }
            }
        }
        let listed = |batch: &Value| -> Value {
            Value::Array(batch["items"].as_array().into_iter().flatten().map(|item| json!({ "stagedId": item["stagedId"], "name": item["name"], "action": item["action"], "status": item["status"] })).collect())
        };
        let mut settlement: Option<String> = None;
        let mut pending_settlement = false;
        let mut results: Vec<Value> = Vec::new();
        let mut deferred: Vec<Map<String, Value>> = Vec::new();
        for entry in &staged {
            if !deferred.is_empty() {
                deferred.push(entry.clone());
                continue;
            }
            let Some(now) = self.level(&turn.from.id, turn.thread_id) else {
                deferred.push(entry.clone());
                continue;
            };
            let applied = self.apply_own(turn, entry, now);
            let error = applied.as_ref().err().cloned();
            if let Ok(applied) = &applied
                && applied["settlementPending"] == true
            {
                pending_settlement = true;
                if settlement.is_none() {
                    settlement = applied["message"].as_str().map(str::to_owned);
                }
            }
            let mut row = json!({ "stagedId": entry["id"], "name": entry["name"], "action": entry["action"], "status": if error.is_some() { "failed" } else { "applied" } });
            if let Some(error) = error {
                row["error"] = json!(error);
            }
            results.push(row);
        }
        let settled = |body: &mut Value| {
            if pending_settlement {
                body["settlementPending"] = json!(true);
                if let Some(message) = &settlement {
                    body["message"] = json!(message);
                }
            }
        };
        if !deferred.is_empty() {
            let batch = Self::make_batch(&turn.from.id, turn.thread_id, &deferred);
            match self.append_batch_card(turn, &batch) {
                Ok((_, summary)) => {
                    let mut body = json!({ "state": "pending", "batchId": batch["batchId"], "summary": summary, "results": results, "items": listed(&batch) });
                    settled(&mut body);
                    return (201, body);
                }
                Err(reason) => {
                    for entry in &deferred {
                        let released = store
                            .reject(&turn.from.id, entry["id"].as_str().unwrap_or_default())
                            .is_ok();
                        let error = if released {
                            format!("could not be sent for review: {reason}")
                        } else {
                            format!(
                                "could not be sent for review: {reason}; its staged files could not be released"
                            )
                        };
                        results.push(json!({ "stagedId": entry["id"], "name": entry["name"], "action": entry["action"], "status": "failed", "error": error }));
                    }
                    let mut body = json!({ "state": "partial", "results": results });
                    settled(&mut body);
                    return (422, body);
                }
            }
        }
        let failed_any = results.iter().any(|row| row.get("error").is_some());
        let all_applied = results.iter().all(|row| row["status"] == "applied");
        let mut body =
            json!({ "state": if all_applied { "applied" } else { "partial" }, "results": results });
        settled(&mut body);
        (if failed_any { 422 } else { 201 }, body)
    }

    /// `batchCard`: the card with the batch's progress.
    fn batch_card(&self, card: &Value, batch: &Value, thread_id: &str) -> Value {
        let (complete, _, outcome) = batch_summary(batch);
        let language = self.cards.language(thread_id);
        let mut out = card.as_object().cloned().unwrap_or_default();
        out.insert(
            "title".into(),
            json!(self.cards.line_with(
                language.as_deref(),
                "server.skillBatch.progress",
                &[
                    ("applied", count(batch, "applied")),
                    ("rejected", count(batch, "rejected")),
                    ("failed", count(batch, "failed"))
                ]
            )),
        );
        out.insert(
            "options".into(),
            if complete {
                json!([])
            } else {
                card["options"].clone()
            },
        );
        if complete {
            let answered = if outcome == "allowed-once" {
                "allow"
            } else {
                "deny"
            };
            out.insert("answered".into(), json!(answered));
            out.insert("dismissed".into(), json!(answered == "deny"));
        }
        out.insert("skillBatch".into(), batch.clone());
        Value::Object(out)
    }

    /// `settleSkillBatch`: every decision recorded before the first write, then each item applied or released.
    fn settle_batch(
        &self,
        current: &Value,
        decisions: &[(String, String)],
        commit: &mut dyn FnMut(&Value) -> Result<(), String>,
    ) -> (Value, Option<String>) {
        let bot_id = current["botId"].as_str().unwrap_or_default().to_owned();
        let store = learned(self.skills);
        let mut batch = current.clone();
        let version = current["decisionVersion"].as_i64().unwrap_or(0);
        let mut commit_message: Option<String> = None;
        let decision_of = |id: &str| {
            decisions
                .iter()
                .find(|(staged, _)| staged == id)
                .map(|(_, decision)| decision.clone())
        };
        let ids: Vec<String> = batch["items"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|item| item["stagedId"].as_str().unwrap_or_default().to_owned())
            .collect();
        for (index, id) in ids.iter().enumerate() {
            if batch["items"][index]["status"] == "pending"
                && let Some(decision) = decision_of(id)
            {
                batch["items"][index]["decision"] = json!(decision);
            }
        }
        let mut save = |batch: &mut Value, commit_message: &mut Option<String>| {
            batch["decisionVersion"] = json!(version + 1);
            if let Err(error) = commit(batch)
                && commit_message.is_none()
            {
                *commit_message = Some(error);
            }
        };
        save(&mut batch, &mut commit_message);
        for (index, id) in ids.iter().enumerate() {
            let Some(decision) = decision_of(id) else {
                continue;
            };
            if batch["items"][index]["status"] != "pending" {
                continue;
            }
            if decision == "deny" {
                match store.reject(&bot_id, id) {
                    Ok(true) => batch["items"][index]["status"] = json!("applied"),
                    Ok(false) => batch["items"][index]["status"] = json!("rejected"),
                    Err(error) if error == "no such staged skill" => {
                        batch["items"][index]["status"] = json!("rejected")
                    }
                    Err(error) => {
                        batch["items"][index]["status"] = json!("failed");
                        batch["items"][index]["error"] = json!(error);
                    }
                }
                save(&mut batch, &mut commit_message);
                continue;
            }
            let item = batch["items"][index].clone();
            let sha = item["sha256"]
                .as_str()
                .filter(|sha| !sha.is_empty())
                .map(str::to_owned);
            let applied = match &sha {
                None => Err(format!(
                    "skill \"{}\" has no reviewed content to apply",
                    item["name"].as_str().unwrap_or_default()
                )),
                Some(sha) => {
                    let references = item.get("referencesSha256").and_then(Value::as_str);
                    store.apply(&bot_id, id, Some(sha), Some(references), &mut |_| Ok(()))
                }
            };
            match applied {
                Ok(_) => batch["items"][index]["status"] = json!("applied"),
                Err(error) => {
                    batch["items"][index]["status"] = json!("failed");
                    batch["items"][index]["error"] = json!(error);
                    let _ = store.reject(&bot_id, id);
                }
            }
            save(&mut batch, &mut commit_message);
        }
        (batch, commit_message)
    }

    /// `resolveSkillBatch` and the batch host's `resolve`: the person's answer on a batch card.
    pub fn resolve_batch(&self, answer: &BatchAnswer, message_id: &str, card: &Value) -> Reply {
        let current = &card["skillBatch"];
        if !current.is_object()
            || current["botId"] != answer.bot_id
            || current["batchId"] != answer.request_id
        {
            return failed(
                403,
                "this skill batch belongs to a different bot or request",
            );
        }
        let mut latest = card.clone();
        let thread_id = answer.thread_id.to_owned();
        let persist = |batch: &Value, latest: &mut Value| -> Result<(), String> {
            let next = self.batch_card(latest, batch, &thread_id);
            if !self.cards.patch_card(&thread_id, message_id, next.clone()) {
                return Err("the learned-skill approval card is no longer available".into());
            }
            *latest = next;
            Ok(())
        };
        let pending: Vec<String> = current["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|item| item["status"] == "pending")
            .map(|item| item["stagedId"].as_str().unwrap_or_default().to_owned())
            .collect();
        if truthy(card.get("answered")) || truthy(card.get("dismissed")) {
            if truthy(card.get("dismissed")) && !pending.is_empty() {
                let decisions: Vec<(String, String)> = pending
                    .iter()
                    .map(|id| (id.clone(), "deny".to_owned()))
                    .collect();
                let mut commit = |batch: &Value| persist(batch, &mut latest);
                let (denied, _) = self.settle_batch(current, &decisions, &mut commit);
                let _ = persist(&denied, &mut latest);
            }
            let outcome = if card["answered"] == "allow" {
                "allowed-once"
            } else {
                "rejected"
            };
            return (200, json!({ "outcome": outcome, "alreadySettled": true }));
        }
        if answer.behavior == "answer" {
            return failed(400, "a skill batch needs allow or deny decisions");
        }
        let (mut settled, commit_message) = if pending.is_empty() {
            (current.clone(), None)
        } else {
            match self.decided_batch(answer, current, &pending) {
                Err(reply) => return reply,
                Ok(decisions) => {
                    let mut commit = |batch: &Value| persist(batch, &mut latest);
                    self.settle_batch(current, &decisions, &mut commit)
                }
            }
        };
        let pending_settlement = commit_message.clone();
        if pending_settlement.is_some() {
            settled["settlementMessage"] = json!(
                commit_message
                    .clone()
                    .unwrap_or_else(|| BATCH_SETTLEMENT.to_owned())
            );
        }
        let (_, _, outcome) = batch_summary(&settled);
        if persist(&settled, &mut latest).is_err() {
            return (
                200,
                json!({ "outcome": outcome, "settlementPending": true, "message": commit_message.unwrap_or_else(|| BATCH_SETTLEMENT.to_owned()) }),
            );
        }
        self.decide(json!({
            "threadId": answer.thread_id, "requestId": answer.request_id, "botId": answer.bot_id, "botName": answer.bot_name,
            "tool": card["tool"], "summary": card["subtitle"],
            "decision": if outcome == "allowed-once" { "user-approved" } else { "user-denied" }, "source": "user",
        }));
        let mut body = json!({ "outcome": outcome });
        if let Some(message) = pending_settlement {
            body["settlementPending"] = json!(true);
            body["message"] = json!(message);
        }
        (200, body)
    }

    /// `resolveSkillBatch`'s checks: each pending item's decision, every approved one bound to the copy reviewed.
    fn decided_batch(
        &self,
        answer: &BatchAnswer,
        current: &Value,
        pending: &[String],
    ) -> Result<Vec<(String, String)>, Reply> {
        let failed = |status: u16, error: String| Err(failed(status, error));
        let ids: Vec<String> = current["items"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|item| item["stagedId"].as_str().unwrap_or_default().to_owned())
            .collect();
        if let Some(decisions) = &answer.decisions {
            if decisions.keys().any(|id| !ids.contains(id)) {
                return failed(
                    400,
                    "skillDecisions names a skill outside this batch".into(),
                );
            }
            if decisions
                .values()
                .any(|decision| decision != "allow" && decision != "deny")
            {
                return failed(400, "each skill decision must be allow or deny".into());
            }
        }
        let decisions: Vec<(String, String)> = pending
            .iter()
            .filter_map(|id| {
                let decision = match &answer.decisions {
                    Some(decisions) => decisions.get(id)?.as_str()?.to_owned(),
                    None => if answer.behavior == "allow" {
                        "allow"
                    } else {
                        "deny"
                    }
                    .to_owned(),
                };
                Some((id.clone(), decision))
            })
            .collect();
        if answer.behavior == "deny"
            && answer
                .decisions
                .as_ref()
                .is_some_and(|given| given.values().any(|decision| decision == "allow"))
        {
            return failed(400, "a deny-all response cannot approve an item".into());
        }
        for item in current["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|item| item["status"] == "pending")
        {
            let id = item["stagedId"].as_str().unwrap_or_default();
            if !decisions
                .iter()
                .any(|(staged, decision)| staged == id && decision == "allow")
            {
                continue;
            }
            let name = item["name"].as_str().unwrap_or_default();
            let (Some(preview), Some(sha)) = (item["preview"].as_str(), item["sha256"].as_str())
            else {
                return failed(
                    409,
                    format!(
                        "skill \"{name}\" was proposed by an older build — deny it and ask for a new proposal"
                    ),
                );
            };
            let references: Vec<(String, String)> = item["references"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|file| {
                    (
                        file["path"].as_str().unwrap_or_default().to_owned(),
                        file["content"].as_str().unwrap_or_default().to_owned(),
                    )
                })
                .collect();
            let references_sha = super::own::references_sha256(
                &references
                    .iter()
                    .map(|(path, content)| (path.clone(), content.as_bytes().to_vec()))
                    .collect::<Vec<_>>(),
            );
            if sha256_hex(preview.as_bytes()) != sha
                || references_sha.as_deref() != item.get("referencesSha256").and_then(Value::as_str)
            {
                return failed(
                    422,
                    format!("skill \"{name}\" changed after review — deny and recreate it"),
                );
            }
            let reviewed = answer
                .reviewed_sha256_by_stage
                .as_ref()
                .and_then(|reviewed| reviewed.get(id))
                .and_then(Value::as_str);
            if reviewed != Some(sha) {
                return failed(
                    409,
                    format!("reviewedSha256 must match every approved skill ({name})"),
                );
            }
        }
        Ok(decisions)
    }

    /// `releaseStoppedBatch`: Stop closed the card, so its pending items no longer keep their names blocked.
    pub fn release_stopped_batch(&self, thread_id: &str, message_id: &str, card: &Value) {
        let batch = &card["skillBatch"];
        if !batch["items"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["status"] == "pending"))
        {
            return;
        }
        let store = learned(self.skills);
        let bot_id = batch["botId"].as_str().unwrap_or_default();
        let mut released = batch.clone();
        for item in released["items"].as_array_mut().into_iter().flatten() {
            if item["status"] != "pending" {
                continue;
            }
            let id = item["stagedId"].as_str().unwrap_or_default().to_owned();
            match store.reject(bot_id, &id) {
                Ok(true) => item["status"] = json!("applied"),
                Err(error) if error != "no such staged skill" => {
                    item["status"] = json!("failed");
                    item["error"] = json!(error);
                }
                _ => item["status"] = json!("rejected"),
            }
        }
        released["decisionVersion"] = json!(batch["decisionVersion"].as_i64().unwrap_or(0) + 1);
        let mut next = card.clone();
        next["skillBatch"] = released;
        let _ = self.cards.patch_card(thread_id, message_id, next);
    }
}

/// `summaryLine`: who a share reached, and who it skipped and why.
pub fn share_summary(share: &Value) -> String {
    let names = |key: &str| -> Vec<&Value> {
        share[key]
            .as_array()
            .map(|rows| rows.iter().collect())
            .unwrap_or_default()
    };
    let mates: Vec<&str> = names("assigned")
        .iter()
        .filter_map(|bot| bot["name"].as_str())
        .collect();
    let skipped: Vec<String> = names("skipped")
        .iter()
        .map(|bot| {
            format!(
                "{} ({})",
                bot["name"].as_str().unwrap_or_default(),
                bot["reason"].as_str().unwrap_or_default()
            )
        })
        .collect();
    let first = if mates.is_empty() {
        "No teammate needed it assigned.".to_owned()
    } else {
        format!("Shared with {}.", mates.join(", "))
    };
    if skipped.is_empty() {
        first
    } else {
        format!("{first} Not shared with {}.", skipped.join(", "))
    }
}

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// What a receipt Share button names: the conversation, the receipt's message, and the version it applied.
pub struct Receipt<'a> {
    pub thread_id: &'a str,
    pub message_id: &'a str,
    pub expect_sha256: Option<&'a str>,
}

impl SkillManage<'_> {
    fn assigned_of(&self, bot_id: &str) -> Option<Vec<String>> {
        self.cards
            .share_bots()
            .into_iter()
            .find(|bot| bot.id == bot_id)
            .and_then(|bot| bot.assigned_skills)
    }

    /// `editable`: a shared learned library skill this bot may rewrite, while sharing is on.
    pub fn editable(&self, bot_id: &str, name: &str) -> bool {
        self.cards.share_mode() != "off"
            && shared_skill_editable(
                &self.skills.own,
                &self.skills.library,
                bot_id,
                self.assigned_of(bot_id).as_deref(),
                name,
            )
    }

    /// `harnessListing`: an editable shared skill is listed editable, with the revision a rewrite must name.
    pub fn harness_listing(&self, bot_id: &str, skills: Vec<Value>) -> Vec<Value> {
        if self.cards.share_mode() == "off" {
            return skills;
        }
        skills
            .into_iter()
            .map(|mut skill| {
                let name = skill["name"].as_str().unwrap_or_default().to_owned();
                if skill["editable"] != true && self.editable(bot_id, &name) {
                    let revision = crate::data::js_slice(
                        skill["sha256"].as_str().unwrap_or_default(),
                        super::share::SHARED_REVISION_CHARS,
                    );
                    skill["editable"] = json!(true);
                    skill["revision"] = json!(revision);
                }
                skill
            })
            .collect()
    }

    /// `shareFromBot`: shares `name` from the bot; with a receipt, the receipt records the share or why it failed.
    pub fn share_from_bot(
        &self,
        bot_id: &str,
        name: &str,
        receipt: Option<Receipt>,
    ) -> Result<Value, Refused> {
        let bots = self.cards.share_bots();
        let Some(author) = bots.iter().find(|bot| bot.id == bot_id).cloned() else {
            return Err(Refused {
                error: "unknown bot".into(),
                stale: false,
            });
        };
        let audience = self
            .cards
            .source_audience(&author, receipt.as_ref().map(|receipt| receipt.thread_id));
        let patch = |bot: &str, names: &[String]| self.cards.patch_assigned(bot, names);
        let shared = share_learned_skill(
            &self.skills.own,
            &self.skills.library,
            Share {
                author: &author,
                bots: &bots,
                name,
                patch: &patch,
                expect_sha256: receipt.as_ref().and_then(|receipt| receipt.expect_sha256),
                audience: Some(audience.as_ref()),
                now: now_ms(),
            },
        );
        if let Some(receipt) = &receipt
            && !matches!(&shared, Err(refused) if refused.stale)
            && let Some(message) = self
                .cards
                .messages(receipt.thread_id)
                .into_iter()
                .find(|message| message["id"] == receipt.message_id)
            && message["card"]["skillRequest"].is_object()
        {
            let mut card = message["card"].clone();
            let request = card["skillRequest"].as_object_mut().expect("checked");
            match &shared {
                Err(refused) => {
                    request.insert("shareError".into(), json!(refused.error));
                }
                Ok(record) => {
                    request.shift_remove("shareError");
                    request.insert("shared".into(), record.clone());
                }
            }
            self.cards
                .patch_card(receipt.thread_id, receipt.message_id, card);
        }
        shared
    }

    /// `afterOwnApply`: in `auto` mode a learned skill that applied is shared with the team at once.
    fn after_own_apply(
        &self,
        bot_id: &str,
        thread_id: &str,
        staged: &Map<String, Value>,
        mut applied: Value,
    ) -> Value {
        if self.cards.share_mode() != "auto" || applied["settlementPending"] == true {
            return applied;
        }
        let receipt = self
            .cards
            .messages(thread_id)
            .into_iter()
            .rev()
            .find(|message| message["card"]["skillRequest"]["stagedId"] == staged["id"]);
        let message_id = receipt
            .as_ref()
            .and_then(|message| message["id"].as_str())
            .map(str::to_owned);
        let shared = self.share_from_bot(
            bot_id,
            staged["name"].as_str().unwrap_or_default(),
            message_id.as_deref().map(|message_id| Receipt {
                thread_id,
                message_id,
                expect_sha256: None,
            }),
        );
        match shared {
            Err(refused) => applied["shareError"] = json!(refused.error),
            Ok(record) => applied["shared"] = json!(share_summary(&record)),
        }
        applied
    }

    /// `shareFromReceipt`: the receipt's Share button.
    pub fn share_from_receipt(&self, thread_id: &str, request_id: &str) -> Reply {
        if self.cards.share_mode() == "off" {
            return failed(404, "sharing learned skills is not enabled");
        }
        let Some(message) = self
            .cards
            .messages(thread_id)
            .into_iter()
            .find(|message| message["card"]["requestId"] == request_id)
        else {
            return failed(404, "this skill is no longer in the conversation");
        };
        let card = &message["card"];
        let request = &card["skillRequest"];
        if !request.is_object() {
            return failed(404, "this skill is no longer in the conversation");
        }
        if card["autoApplied"] != true
            || card["answered"] != "allow"
            || card["undone"] == true
            || matches!(
                request["action"].as_str(),
                Some("enable" | "disable" | "delete")
            )
        {
            return failed(
                409,
                "only a new or updated skill that applied and was not undone can be shared",
            );
        }
        if request["shared"].is_object() {
            return (200, json!({ "ok": true, "shared": request["shared"] }));
        }
        let bot_id = message["from"]["botId"].as_str().map(str::to_owned);
        if bot_id.as_deref().is_none_or(|bot| request["botId"] != bot) {
            return failed(403, "this skill belongs to a different bot");
        }
        let shared = self.share_from_bot(
            bot_id.as_deref().unwrap_or_default(),
            request["name"].as_str().unwrap_or_default(),
            Some(Receipt {
                thread_id,
                message_id: message["id"].as_str().unwrap_or_default(),
                expect_sha256: request["sha256"].as_str(),
            }),
        );
        match shared {
            Ok(record) => (200, json!({ "ok": true, "shared": record })),
            Err(refused) if refused.stale => failed(409, refused.error),
            Err(refused) => failed(422, refused.error),
        }
    }

    /// `POST /api/bots/{id}/skills/{name}/share` once the bot is known.
    pub fn share_route(&self, bot_id: &str, name: &str) -> Reply {
        if self.cards.share_mode() == "off" {
            return failed(404, "sharing learned skills is not enabled");
        }
        match self.share_from_bot(bot_id, name, None) {
            Ok(record) => (200, json!({ "ok": true, "shared": record })),
            Err(refused) => failed(422, refused.error),
        }
    }

    /// `harnessUpdate`: skill_manage update of a shared library skill, applied with its receipt.
    fn harness_update(
        &self,
        turn: &Turn,
        name: &str,
        skill_md: &str,
        gist: Option<&Value>,
        base: Option<&Value>,
        direct: Option<&'static str>,
    ) -> Reply {
        let failed_with = |error: String| (422, json!({ "state": "failed", "error": error }));
        let Some(direct) = direct else {
            return failed_with("this conversation cannot update a shared team skill".into());
        };
        let bots = self.cards.share_bots();
        let Some(me) = bots.iter().find(|bot| bot.id == turn.from.id).cloned() else {
            return failed_with("unknown bot".into());
        };
        let Some(expect) = base.and_then(Value::as_str) else {
            return failed_with(format!(
                "skill \"{name}\" is shared with your team: call skills_list, read the skill, and pass the revision it lists as base_revision"
            ));
        };
        let audience = self.cards.source_audience(&me, Some(turn.thread_id));
        let patch = |bot: &str, names: &[String]| self.cards.patch_assigned(bot, names);
        let updated = update_shared_learned_skill(
            &self.skills.own,
            &self.skills.library,
            SharedUpdate {
                bot: &me,
                bots: &bots,
                name,
                skill_md,
                expect_sha256: expect,
                patch: &patch,
                assign_onward: self.cards.share_mode() == "auto",
                audience: Some(audience.as_ref()),
                now: now_ms(),
            },
        );
        let updated = match updated {
            Ok(updated) => updated,
            Err(error) => return failed_with(error),
        };
        let description = updated["description"].as_str().unwrap_or_default();
        let given = crate::data::js_slice(
            &squeeze(&redact(gist.and_then(Value::as_str).unwrap_or_default())),
            240,
        );
        let gist = if given.is_empty() {
            crate::data::js_slice(description, 240)
        } else {
            given
        };
        let mut staged = Map::new();
        staged.insert("id".into(), json!(uuid::Uuid::new_v4().to_string()));
        staged.insert("action".into(), json!("update"));
        staged.insert("name".into(), json!(name));
        staged.insert("gist".into(), json!(gist));
        staged.insert("source".into(), updated["previous"]["source"].clone());
        staged.insert(
            "files".into(),
            json!([{ "path": "SKILL.md", "content": updated["content"] }]),
        );
        staged.insert("sha256".into(), updated["sha256"].clone());
        staged.insert("warnings".into(), updated["warnings"].clone());
        let previous = json!({ "preview": updated["previous"]["skillMd"], "source": updated["previous"]["source"] });
        let (request_id, summary) = match self.receipt_shared(
            turn,
            &staged,
            Some(previous),
            Some(updated["share"].clone()),
        ) {
            Ok(receipt) => receipt,
            Err(error) => return failed_with(error),
        };
        self.decide(json!({
            "threadId": turn.thread_id, "requestId": request_id, "botId": turn.from.id, "botName": turn.from.name,
            "tool": "stage_skill", "summary": summary, "decision": "auto-approved", "source": direct,
        }));
        (
            201,
            json!({ "state": "applied", "name": name, "action": "update", "summary": format!("Shared skill {name} updated."), "shared": share_summary(&updated["share"]) }),
        )
    }

    /// The bots with `entry` on that more people can see than can see this conversation.
    fn wider_than(
        &self,
        me: &ShareBot,
        bots: &[ShareBot],
        entry: &Value,
        audience: Option<&Value>,
    ) -> Vec<String> {
        let departments = self.skills.library.departments(&self.skills.departments());
        bots.iter()
            .filter(|other| {
                let grant = self.skills.library.grant_for(
                    &super::library::LibraryBot {
                        id: other.id.clone(),
                        section: other.section.clone(),
                    },
                    &other.assigned_skills.clone().unwrap_or_default(),
                    &departments,
                );
                other.id != me.id
                    && grant(entry).is_some()
                    && !audience_within(other.visibility.as_ref(), audience)
            })
            .map(|other| other.name.clone())
            .collect()
    }

    fn rename_library(&self, from: &str, to: &str, expect: &str) -> Result<Option<Value>, String> {
        let bots = self.cards.rename_bots();
        let patch = |bot: &str, names: Vec<String>| self.cards.patch_assigned(bot, &names);
        self.skills
            .library
            .rename(from, to, expect, bots.as_deref(), &patch)
    }

    /// `harnessRename`: skill_manage rename of a shared library skill.
    fn harness_rename(
        &self,
        turn: &Turn,
        name: &str,
        to: &str,
        base: Option<&Value>,
        direct: Option<&'static str>,
    ) -> Reply {
        let failed_with = |error: String| (422, json!({ "state": "failed", "error": error }));
        let Some(direct) = direct else {
            return failed_with("this conversation cannot rename a shared team skill".into());
        };
        let bots = self.cards.share_bots();
        let me = bots.iter().find(|bot| bot.id == turn.from.id).cloned();
        let index = self.skills.library.index();
        let (Some(me), Some(entry)) = (
            me.filter(|me| {
                me.assigned_skills
                    .as_ref()
                    .is_some_and(|names| names.iter().any(|one| one == name))
            }),
            index.get(name),
        ) else {
            return failed_with(format!("no shared skill named \"{name}\""));
        };
        let source = entry["source"].as_str().unwrap_or_default().to_owned();
        if !source.starts_with(super::own::LEARN_SOURCE_PREFIX) {
            return failed_with(format!(
                "skill \"{name}\" was imported — it cannot be renamed from here"
            ));
        }
        if entry["reviewState"] != "approved" {
            return failed_with(format!("the library's \"{name}\" is switched off"));
        }
        let audience = self.cards.source_audience(&me, Some(turn.thread_id));
        let wider = self.wider_than(&me, &bots, entry, audience.as_ref());
        if !wider.is_empty() {
            return failed_with(format!(
                "skill \"{name}\" is also on for {}, which more people can see than can see this conversation — it is not renamed from here",
                wider.join(", ")
            ));
        }
        let read =
            crate::js_data::trim(base.and_then(Value::as_str).unwrap_or_default()).to_lowercase();
        let sha = entry["sha256"].as_str().unwrap_or_default().to_owned();
        let changed = format!("skill \"{name}\" changed since it was read — read it again first");
        if read.encode_utf16().count() < super::share::SHARED_REVISION_CHARS
            || !sha.starts_with(&read)
        {
            return failed_with(changed);
        }
        if self.skills.library.read_file(name).is_none() {
            return failed_with("stored SKILL.md changed after review — restore or remove it before proposing a rename".into());
        }
        let renamed = match self.rename_library(name, to, &sha) {
            Ok(Some(renamed)) => renamed,
            Ok(None) => return failed_with(changed),
            Err(error) => return failed_with(error),
        };
        let preview = self.skills.library.read_file(to).unwrap_or_default();
        let mut staged = Map::new();
        staged.insert("id".into(), json!(uuid::Uuid::new_v4().to_string()));
        staged.insert("action".into(), json!("rename"));
        staged.insert("name".into(), json!(to));
        staged.insert("from".into(), json!(name));
        staged.insert(
            "gist".into(),
            json!(crate::data::js_slice(&squeeze(&redact(to)), 240)),
        );
        staged.insert("source".into(), json!(source));
        staged.insert(
            "files".into(),
            json!([{ "path": "SKILL.md", "content": preview }]),
        );
        staged.insert("sha256".into(), renamed["sha256"].clone());
        staged.insert("warnings".into(), renamed["warnings"].clone());
        let (request_id, summary) = match self.receipt_shared(turn, &staged, None, None) {
            Ok(receipt) => receipt,
            Err(error) => return failed_with(error),
        };
        self.decide(json!({
            "threadId": turn.thread_id, "requestId": request_id, "botId": turn.from.id, "botName": turn.from.name,
            "tool": "stage_skill", "summary": summary, "decision": "auto-approved", "source": direct,
        }));
        (
            201,
            json!({ "state": "applied", "name": to, "action": "rename", "summary": format!("Renamed skill {name} to {to}.") }),
        )
    }

    fn mark_undone(&self, thread_id: &str, message_id: &str, card: &Value) -> Reply {
        let mut next = card.clone();
        next["undone"] = json!(true);
        self.cards.patch_card(thread_id, message_id, next);
        (200, json!({ "state": "undone" }))
    }

    /// `undoReceipt`: Undo of a write that was shared with the team.
    fn undo_receipt(&self, bot_id: &str, thread_id: &str, message_id: &str, card: &Value) -> Reply {
        let request = &card["skillRequest"];
        let previous = request["previous"].is_object().then(|| json!({ "skillMd": request["previous"]["preview"], "source": request["previous"]["source"] }));
        let bots = self.cards.share_bots();
        let patch = |bot: &str, names: &[String]| self.cards.patch_assigned(bot, names);
        let undone = undo_shared_learned_skill(
            &self.skills.library,
            SharedUndo {
                author_id: bot_id,
                name: request["name"].as_str().unwrap_or_default(),
                action: request["action"].as_str().unwrap_or_default(),
                share: &request["shared"],
                previous: previous.as_ref(),
                bots: &bots,
                patch: &patch,
            },
        );
        match undone {
            Ok(true) => self.mark_undone(thread_id, message_id, card),
            Ok(false) => (409, json!({ "error": UNDO_STALE, "stale": true })),
            Err(error) => failed(409, error),
        }
    }

    /// `undoRename`: the rename undone, refused where the forward rename would be.
    fn undo_rename(&self, bot_id: &str, thread_id: &str, message_id: &str, card: &Value) -> Reply {
        let request = &card["skillRequest"];
        let Some(from) = request["from"].as_str() else {
            return failed(409, "This change can't be undone here.");
        };
        let name = request["name"].as_str().unwrap_or_default();
        let sha = request["sha256"].as_str().unwrap_or_default();
        let index = self.skills.library.index();
        let stale = || (409, json!({ "error": UNDO_STALE, "stale": true }));
        let Some(entry) = index.get(name).filter(|entry| entry["sha256"] == sha) else {
            return stale();
        };
        if self.skills.library.read_file(name).is_none() {
            return stale();
        }
        let bots = self.cards.share_bots();
        let Some(me) = bots.iter().find(|bot| bot.id == bot_id).cloned() else {
            return failed(409, format!("no shared skill named \"{name}\""));
        };
        let audience = self.cards.source_audience(&me, Some(thread_id));
        let wider = self.wider_than(&me, &bots, entry, audience.as_ref());
        if !wider.is_empty() {
            return failed(
                409,
                format!(
                    "skill \"{name}\" is also on for {}, which more people can see than can see this conversation — it is not renamed from here",
                    wider.join(", ")
                ),
            );
        }
        match self.rename_library(name, from, sha) {
            Ok(Some(_)) => self.mark_undone(thread_id, message_id, card),
            Ok(None) => stale(),
            Err(error) => failed(409, error),
        }
    }
}

#[cfg(test)]
mod server_line_tests {
    use super::server_line;

    #[test]
    fn a_line_reads_in_the_language_its_parent_or_english() {
        let key = "server.skillSwitch.enable.title";
        assert_eq!(server_line(None, key), "Turn on skill \"{name}\"?");
        assert_eq!(server_line(Some("EN-us"), key), "Turn on skill \"{name}\"?");
        assert_ne!(server_line(Some("de"), key), server_line(None, key));
        assert_eq!(
            server_line(Some("de-AT"), key),
            server_line(Some("de"), key)
        );
        assert_eq!(
            server_line(Some("pt"), key),
            server_line(Some("pt-br"), key)
        );
        assert_eq!(
            server_line(Some("zh-hk"), key),
            server_line(Some("zh-tw"), key)
        );
        assert_eq!(server_line(Some("nl"), key), server_line(None, key));
        assert_eq!(server_line(Some("es"), key), server_line(None, key));
    }

    #[test]
    fn the_packaged_lines_are_the_locale_packs_the_server_loads() {
        let locales = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../src/locales");
        if !locales.is_dir() {
            return;
        }
        for (code, key) in [
            ("de", "server.skillBatch.title"),
            ("ja", "server.skillSwitch.delete.done"),
        ] {
            let pack: serde_json::Value = crate::json_input::from_slice(
                &std::fs::read(locales.join(format!("{code}.json"))).unwrap(),
            )
            .unwrap();
            assert_eq!(server_line(Some(code), key), pack[key].as_str().unwrap());
        }
    }
}
