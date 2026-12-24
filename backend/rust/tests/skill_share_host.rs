//! The skills library host's share glue around skill_manage against pinned Node
//! (`verification/skill-share-host-oracle.mjs`): the receipt's Share button, `auto` mode, the editable shared listing, a
//! teammate's update and rename through skill_manage with their receipts and Undo, the Skills page's Share route, the
//! decision log and the files after every step.
#![cfg(unix)]

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use omb_backend::skills::bot::{BotSkills, SkillBot, SkillsSource, TaskPlace};
use omb_backend::skills::library::RenameBot;
use omb_backend::skills::manage::{SkillCards, SkillManage, Turn};
use omb_backend::skills::native::Engine;
use omb_backend::skills::share::ShareBot;
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const GOLDEN: &str = include_str!(
    "../../../verification/baselines/2026-12-24-e4-skills-memory/skill-share-host-node.json"
);

type Roster = Arc<Mutex<Vec<SkillBot>>>;

struct Store(Roster);

impl SkillsSource for Store {
    fn bot(&self, id: &str) -> Option<SkillBot> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .find(|bot| bot.id == id)
            .cloned()
    }
    fn bots(&self) -> Option<Vec<SkillBot>> {
        Some(self.0.lock().unwrap().clone())
    }
    fn patch_assigned(&self, bot_id: &str, assigned: Vec<String>) {
        if let Some(bot) = self
            .0
            .lock()
            .unwrap()
            .iter_mut()
            .find(|bot| bot.id == bot_id)
        {
            bot.assigned_skills = Some(assigned);
        }
    }
    fn task(&self, _: &str, _: &str) -> Option<TaskPlace> {
        None
    }
    fn engine(&self, _: &str) -> Option<Engine> {
        None
    }
    fn claude_user_skills(&self) -> bool {
        false
    }
    fn skills_library(&self) -> bool {
        true
    }
    fn device_ids(&self, _: &SkillBot) -> Vec<String> {
        Vec::new()
    }
    fn section_context(&self, _: &str) -> Option<String> {
        None
    }
    fn home(&self) -> PathBuf {
        PathBuf::from("/nonexistent-home")
    }
    fn env(&self, _: &str) -> Option<String> {
        None
    }
}

struct Cards {
    roster: Roster,
    team: Value,
    mode: Mutex<&'static str>,
    messages: Mutex<Vec<(String, Value)>>,
}

impl SkillCards for Cards {
    fn append(&self, thread_id: &str, message: Value) -> Result<(), String> {
        let mut messages = self.messages.lock().unwrap();
        let id = format!("m{}", messages.len() + 1);
        let mut row = json!({ "id": id });
        for (key, value) in message.as_object().unwrap() {
            row[key] = value.clone();
        }
        messages.push((thread_id.to_owned(), row));
        Ok(())
    }
    fn patch_card(&self, thread_id: &str, message_id: &str, card: Value) -> bool {
        let mut messages = self.messages.lock().unwrap();
        match messages
            .iter_mut()
            .find(|(thread, row)| thread == thread_id && row["id"] == message_id)
        {
            Some((_, row)) => {
                row["card"] = card;
                true
            }
            None => false,
        }
    }
    fn open_skill_cards(&self, _: &str, _: &str) -> usize {
        0
    }
    fn full_access(&self, _: &str, _: &str) -> bool {
        false
    }
    fn owner_must_confirm(&self, bot_id: &str, thread_id: &str) -> bool {
        !self
            .roster
            .lock()
            .unwrap()
            .iter()
            .any(|bot| bot.id == bot_id && bot.thread_id == thread_id)
    }
    fn share_mode(&self) -> &'static str {
        *self.mode.lock().unwrap()
    }
    fn share_bots(&self) -> Vec<ShareBot> {
        self.roster
            .lock()
            .unwrap()
            .iter()
            .map(|bot| ShareBot {
                id: bot.id.clone(),
                name: bot.name.clone(),
                section: bot.section.clone(),
                assigned_skills: bot.assigned_skills.clone(),
                visibility: Some(self.team.clone()),
            })
            .collect()
    }
    fn rename_bots(&self) -> Option<Vec<RenameBot>> {
        Some(
            self.roster
                .lock()
                .unwrap()
                .iter()
                .map(|bot| RenameBot {
                    id: bot.id.clone(),
                    created_at: bot.created_at,
                    assigned_skills: bot.assigned_skills.clone(),
                })
                .collect(),
        )
    }
    fn patch_assigned(&self, bot_id: &str, assigned: &[String]) {
        if let Some(bot) = self
            .roster
            .lock()
            .unwrap()
            .iter_mut()
            .find(|bot| bot.id == bot_id)
        {
            bot.assigned_skills = Some(assigned.to_vec());
        }
    }
    fn messages(&self, thread_id: &str) -> Vec<Value> {
        self.messages
            .lock()
            .unwrap()
            .iter()
            .filter(|(thread, _)| thread == thread_id)
            .map(|(_, row)| row.clone())
            .collect()
    }
}

fn with_thread(thread: &str, row: &Value) -> Value {
    let mut out = json!({ "thread": thread });
    for (key, value) in row.as_object().unwrap() {
        out[key] = value.clone();
    }
    out
}

fn tree(data: &Path, dir: &Path, out: &mut Vec<Value>) {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    let shown = data.to_string_lossy().into_owned();
    for name in names {
        let full = dir.join(&name);
        let meta = fs::symlink_metadata(&full).unwrap();
        let path = full.to_string_lossy().replace(&shown, "<DATA>");
        if meta.file_type().is_symlink() {
            out.push(json!({ "path": path, "kind": "link", "target": fs::read_link(&full).unwrap().to_string_lossy().replace(&shown, "<DATA>") }));
        } else if meta.is_dir() {
            out.push(json!({ "path": path, "kind": "dir" }));
            if name != "link-removal" {
                tree(data, &full, out);
            }
        } else if !path.contains("/decisions/") && !path.contains("/staged/") {
            let text = String::from_utf8_lossy(&fs::read(&full).unwrap()).replace(&shown, "<DATA>");
            out.push(json!({ "path": path, "kind": "file", "mode": meta.permissions().mode() & 0o777, "text": text }));
        }
    }
}

/// Ids and times differ between runs: each id becomes its order of first appearance, a revision named after an id
/// becomes that id's order, and times become fixed.
struct Masks {
    ids: HashMap<String, usize>,
}

impl Masks {
    fn apply(&mut self, text: &str) -> String {
        static UUID: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
            Regex::new(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}").unwrap()
        });
        static ISO: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
            Regex::new(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z").unwrap()
        });
        static CREATED: std::sync::LazyLock<Regex> =
            std::sync::LazyLock::new(|| Regex::new(r#""createdAt":\d+"#).unwrap());
        let mut out = text.to_owned();
        for found in UUID.find_iter(text) {
            let next = self.ids.len();
            self.ids.entry(found.as_str().to_owned()).or_insert(next);
        }
        for (id, order) in &self.ids {
            out = out.replace(id, &format!("<id{order}>"));
            let revision = format!("{:x}", Sha256::digest(id.as_bytes()));
            out = out.replace(&revision, &format!("<revision{order}>"));
        }
        let out = ISO.replace_all(&out, "<time>");
        static SHARED_AT: std::sync::LazyLock<Regex> =
            std::sync::LazyLock::new(|| Regex::new(r#""sharedAt":\d+"#).unwrap());
        let out = CREATED.replace_all(&out, r#""createdAt":0"#);
        static SHARED_TIME: std::sync::LazyLock<Regex> =
            std::sync::LazyLock::new(|| Regex::new(r#"(\\"[a-z0-9-]+\\": )1[0-9]{12}"#).unwrap());
        let out = SHARED_AT.replace_all(&out, r#""sharedAt":0"#);
        SHARED_TIME.replace_all(&out, "${1}0").into_owned()
    }
}

#[test]
fn the_share_glue_around_skill_manage_matches_pinned_node() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().canonicalize().unwrap();
    let shown = data.to_string_lossy().into_owned();
    let roster: Roster = Arc::new(Mutex::new(
        golden["bots"]
            .as_array()
            .unwrap()
            .iter()
            .map(|bot| SkillBot {
                id: bot["id"].as_str().unwrap().into(),
                thread_id: bot["threadId"].as_str().unwrap().into(),
                name: bot["name"].as_str().unwrap().into(),
                color: bot["color"].as_str().map(str::to_owned),
                instance_id: "none".into(),
                ..SkillBot::default()
            })
            .collect(),
    ));
    let skills = BotSkills::new(data.clone(), Store(roster.clone()));
    let cards = Cards {
        roster: roster.clone(),
        team: golden["team"].clone(),
        mode: Mutex::new("ask"),
        messages: Mutex::new(Vec::new()),
    };
    let manage = SkillManage {
        skills: &skills,
        cards: &cards,
    };
    let record = |id: &str| {
        roster
            .lock()
            .unwrap()
            .iter()
            .find(|bot| bot.id == id)
            .cloned()
            .unwrap()
    };
    let mut receipts: HashMap<String, String> = HashMap::new();
    let mut observed: Vec<Option<Value>> = Vec::new();
    let steps = golden["steps"].as_array().unwrap();
    for step in steps {
        if step["label"].is_null() {
            *cards.mode.lock().unwrap() = match step["value"].as_str().unwrap() {
                "auto" => "auto",
                "off" => "off",
                _ => "ask",
            };
            observed.push(None);
            continue;
        }
        let before = cards.messages.lock().unwrap().len();
        let (status, answer) = match step["op"].as_str().unwrap() {
            "stage" => {
                let bot = record(step["bot"].as_str().unwrap());
                let mut body = step["body"].clone();
                if let Some(name) = body["base_revision"]
                    .as_str()
                    .and_then(|base| base.strip_prefix("$revision:"))
                {
                    let index: Value = serde_json::from_slice(
                        &fs::read(data.join("skills-library/index.json")).unwrap(),
                    )
                    .unwrap();
                    body["base_revision"] =
                        json!(index[name]["sha256"].as_str().unwrap()[..12].to_owned());
                }
                let active = || true;
                manage.stage(
                    &Turn {
                        from: &bot,
                        thread_id: &bot.thread_id,
                        owns_thread: true,
                        active: &active,
                    },
                    &body,
                )
            }
            "listing" => {
                let bot = record(step["bot"].as_str().unwrap());
                let listed: Vec<Value> = skills
                    .list_with(&bot, &bot.thread_id, false)
                    .into_iter()
                    .filter(|skill| skill.get("disableModelInvocation") != Some(&Value::Bool(true)))
                    .collect();
                let shown: Vec<Value> = manage
                    .harness_listing(&bot.id, listed)
                    .into_iter()
                    .map(|skill| {
                        let mut out = json!({ "name": skill["name"] });
                        if let Some(editable) = skill.get("editable") {
                            out["editable"] = editable.clone();
                        }
                        if let Some(revision) = skill.get("revision") {
                            out["revision"] = revision.clone();
                        }
                        out["enabled"] = skill["enabled"].clone();
                        out
                    })
                    .collect();
                (200, Value::Array(shown))
            }
            "receipt" => {
                let request = step["request"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| receipts[step["receipt"].as_str().unwrap()].clone());
                manage.share_from_receipt(step["thread"].as_str().unwrap(), &request)
            }
            "undo" => {
                let bot = record(step["bot"].as_str().unwrap());
                let request = &receipts[step["receipt"].as_str().unwrap()];
                let message = cards
                    .messages(&bot.thread_id)
                    .into_iter()
                    .find(|message| message["card"]["requestId"] == request.as_str())
                    .unwrap();
                manage.undo(
                    &bot.id,
                    &bot.thread_id,
                    message["id"].as_str().unwrap(),
                    &message["card"],
                )
            }
            _ => manage.share_route(
                step["bot"].as_str().unwrap(),
                step["name"].as_str().unwrap(),
            ),
        };
        let messages = cards.messages.lock().unwrap().clone();
        let appended: Vec<Value> = messages[before..]
            .iter()
            .map(|(thread, row)| with_thread(thread, row))
            .collect();
        if let Some(keep) = step["keep"].as_str()
            && let Some(request) = appended
                .last()
                .and_then(|row| row["card"]["requestId"].as_str())
        {
            receipts.insert(keep.to_owned(), request.to_owned());
        }
        let mut threads: Vec<&String> = Vec::new();
        for (thread, _) in &messages {
            if !threads.contains(&thread) {
                threads.push(thread);
            }
        }
        let all: Vec<Value> = threads
            .iter()
            .flat_map(|wanted| messages.iter().filter(move |(thread, _)| thread == *wanted))
            .map(|(thread, row)| with_thread(thread, row))
            .collect();
        let assigned: Vec<Value> = roster
            .lock()
            .unwrap()
            .iter()
            .map(|bot| json!([bot.id, bot.assigned_skills]))
            .collect();
        let mut files = Vec::new();
        tree(&data, &data, &mut files);
        let hide = |value: Value| -> Value {
            serde_json::from_str(&value.to_string().replace(&shown, "<DATA>")).unwrap()
        };
        observed.push(Some(json!({
            "status": status, "answer": hide(answer), "appended": hide(Value::Array(appended)),
            "cards": hide(Value::Array(all)), "assigned": assigned, "tree": files,
        })));
    }
    let (mut node_masks, mut rust_masks) = (
        Masks {
            ids: HashMap::new(),
        },
        Masks {
            ids: HashMap::new(),
        },
    );
    let mut failures = Vec::new();
    for (node, rust) in steps.iter().zip(&observed) {
        let Some(rust) = rust else {
            continue;
        };
        for key in ["status", "answer", "appended", "cards", "assigned", "tree"] {
            let (mut want, mut got) = (
                node_masks.apply(&serde_json::to_string(&node[key]).unwrap()),
                rust_masks.apply(&serde_json::to_string(&rust[key]).unwrap()),
            );
            if key == "tree" {
                let by_path = |text: &str| {
                    let mut entries: Vec<Value> = serde_json::from_str(text).unwrap();
                    entries.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
                    serde_json::to_string(&entries).unwrap()
                };
                (want, got) = (by_path(&want), by_path(&got));
            }
            if want != got {
                let at = want
                    .chars()
                    .zip(got.chars())
                    .take_while(|(a, b)| a == b)
                    .count();
                let around = |text: &str| {
                    text.chars()
                        .skip(at.saturating_sub(200))
                        .take(500)
                        .collect::<String>()
                };
                failures.push(format!(
                    "{} {key}\n  node …{}\n  rust …{}",
                    node["label"],
                    around(&want),
                    around(&got)
                ));
            }
        }
    }
    let mut rows = Vec::new();
    for entry in fs::read_dir(data.join("decisions")).unwrap().flatten() {
        for line in fs::read_to_string(entry.path()).unwrap().lines() {
            let mut row: Value = serde_json::from_str(line).unwrap();
            row.as_object_mut().unwrap().shift_remove("at");
            rows.push(row);
        }
    }
    let (want, got) = (
        node_masks.apply(&golden["decisions"].to_string()),
        rust_masks.apply(&Value::Array(rows).to_string()),
    );
    if want != got {
        failures.push(format!("decisions\n  node {want}\n  rust {got}"));
    }
    assert!(
        failures.is_empty(),
        "{} differences:\n{}",
        failures.len(),
        failures.join("\n")
    );
    assert_eq!(steps.len(), 26);
}
