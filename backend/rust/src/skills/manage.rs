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
use super::md::{parse_skill_md, read_frontmatter};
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
    fn line(&self, _language: Option<&str>, key: &str, name: &str) -> String {
        english_line(key).replace("{name}", name)
    }
    fn note_skill_change(&self, _bot_id: &str, _thread_id: &str) {}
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
        _ => "",
    }
}

pub const UNDO_STALE: &str = "Changed since, so it can't be undone here.";
const PERSON_RULE_SOURCE: &str = "person-rule";
const TEAMMATE_SKILLS_NOT_PORTED: &str = "a Chief of Staff's change to teammates' skills";

pub type Reply = (u16, Value);

fn failed(status: u16, error: impl Into<String>) -> Reply {
    (status, json!({ "error": error.into() }))
}

fn not_ported(what: &str) -> Reply {
    failed(
        501,
        format!("{what} is not ported to the Rust backend, so this call was not answered"),
    )
}

fn redact(text: &str) -> String {
    redact_credentials(text, &[])
}

fn trimmed(body: &Map<String, Value>, key: &str) -> String {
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

    fn decide(&self, row: Value) {
        if let Value::Object(row) = row {
            let _ = super::decisions::append(&self.data_dir(), row);
        }
    }

    fn from_json(bot: &SkillBot) -> Value {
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
        self.skills
            .own
            .list(bot_id)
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
    fn level(&self, bot_id: &str, thread_id: &str) -> Option<&'static str> {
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
    fn persistence(&self, turn: &Turn, opens_card: bool) -> Result<(), Reply> {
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
        let all_bots = received.get("all_bots") == Some(&Value::Bool(true));
        if (matches!(action.as_str(), "create" | "import") && all_bots)
            || (matches!(action.as_str(), "update" | "delete") && all_bots)
        {
            return not_ported("a skill on all of the person's bots");
        }
        if matches!(action.as_str(), "enable" | "disable" | "delete") {
            let direct = self.level(&turn.from.id, turn.thread_id);
            return self.switch(turn, &action, &received, direct);
        }
        if action == "rename" {
            return not_ported("renaming a skill shared through the team library");
        }
        if action == "import" {
            return not_ported("importing a skill from GitHub, skills.sh or an MCP server");
        }
        if !(turn.active)() {
            return failed(401, crate::harness_mcp::TURN_ENDED_REFUSAL);
        }
        if action == "batch" {
            return not_ported("a batch of skill writes");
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
        let previous = self.previous_version(&turn.from.id, &staged);
        let mut record = |_: &Value| -> Result<(), String> {
            let (request_id, summary) = self.receipt(turn, &staged, previous.clone())?;
            self.decide(json!({
                "threadId": turn.thread_id, "requestId": request_id, "botId": turn.from.id, "botName": turn.from.name,
                "tool": "stage_skill", "summary": summary, "decision": "auto-approved", "source": direct,
            }));
            Ok(())
        };
        let applied = store.apply_with_receipt(&turn.from.id, &staged, &mut record);
        let applied = match applied {
            Ok(applied) => applied,
            Err(error) => {
                let _ = store.reject(&turn.from.id, staged["id"].as_str().unwrap_or_default());
                return (422, json!({ "state": "failed", "error": error }));
            }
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

    /// `appendSkillRequestCard(…, applied: true)`: the receipt of a write that applied on its own.
    fn receipt(
        &self,
        turn: &Turn,
        staged: &Map<String, Value>,
        previous: Option<Value>,
    ) -> Result<(String, String), String> {
        let name = staged["name"].as_str().unwrap_or_default();
        let gist = staged["gist"].as_str().unwrap_or_default();
        let create = staged["action"] == "create";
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
        let mut payload = Map::new();
        payload.insert("version".into(), json!(1));
        payload.insert("requestId".into(), json!(request_id));
        payload.insert("botId".into(), json!(turn.from.id));
        payload.insert("threadId".into(), json!(turn.thread_id));
        payload.insert("stagedId".into(), staged["id"].clone());
        payload.insert("action".into(), staged["action"].clone());
        payload.insert("name".into(), json!(name));
        payload.insert("gist".into(), json!(gist));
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
        if let Some(previous) = previous {
            payload.insert("previous".into(), previous);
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
            return not_ported("a skill on all of the person's bots");
        }
        if request.get("shared").is_some() {
            return not_ported("a skill shared through the team library");
        }
        let name = request["name"].as_str().unwrap_or_default();
        let action = request["action"].as_str().unwrap_or_default();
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
fn learn_source(request: &str) -> String {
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
fn parse_references(value: Option<&Value>) -> Result<Vec<File>, String> {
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
