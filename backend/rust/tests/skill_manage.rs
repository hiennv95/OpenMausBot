//! skill_manage against pinned Node (`verification/skill-manage-oracle.mjs`): every answer, the cards each step adds,
//! the person's answers on switch cards, Undo from each receipt, the decision log and the files after every step.
#![cfg(unix)]

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use omb_backend::skills::bot::{BotSkills, SkillBot, SkillsSource, TaskPlace};
use omb_backend::skills::manage::{SkillCards, SkillManage, SwitchAnswer, Turn};
use omb_backend::skills::native::Engine;
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const GOLDEN: &str = include_str!(
    "../../../verification/baselines/2026-12-24-e4-skills-memory/skill-manage-node.json"
);

struct Store;

impl SkillsSource for Store {
    fn bot(&self, id: &str) -> Option<SkillBot> {
        (id == "bot-a").then(|| SkillBot {
            id: id.into(),
            thread_id: "t-a".into(),
            name: "Ada".into(),
            color: Some("#123456".into()),
            instance_id: "none".into(),
            ..SkillBot::default()
        })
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
        false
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

#[derive(Default)]
struct Cards {
    guest: AtomicBool,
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
    fn open_skill_cards(&self, bot_id: &str, thread_id: &str) -> usize {
        let open = |card: &Value| {
            card["skillRequest"]["botId"] == bot_id
                && card.get("answered").is_none_or(Value::is_null)
                && card
                    .get("dismissed")
                    .is_none_or(|dismissed| dismissed != true)
        };
        self.messages
            .lock()
            .unwrap()
            .iter()
            .filter(|(thread, row)| thread == thread_id && open(&row["card"]))
            .count()
    }
    fn full_access(&self, _: &str, _: &str) -> bool {
        false
    }
    fn owner_must_confirm(&self, _: &str, thread_id: &str) -> bool {
        self.guest.load(Ordering::SeqCst) || !owns(thread_id)
    }
}

fn owns(thread_id: &str) -> bool {
    thread_id == "t-a" || thread_id == "t-guest"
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
        } else if !path.contains("/decisions/") {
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
        CREATED.replace_all(&out, r#""createdAt":0"#).into_owned()
    }
}

#[test]
fn skill_manage_changes_skills_as_pinned_node_does() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().canonicalize().unwrap();
    let shown = data.to_string_lossy().into_owned();
    let mut modes = Vec::new();
    for entry in golden["fixture"].as_array().unwrap() {
        let path = PathBuf::from(entry["path"].as_str().unwrap().replace("<DATA>", &shown));
        match entry["kind"].as_str().unwrap() {
            "dir" => fs::create_dir_all(&path).unwrap(),
            "link" => std::os::unix::fs::symlink(
                entry["target"].as_str().unwrap().replace("<DATA>", &shown),
                &path,
            )
            .unwrap(),
            _ => {
                fs::write(
                    &path,
                    entry["text"].as_str().unwrap().replace("<DATA>", &shown),
                )
                .unwrap();
                modes.push((path, entry["mode"].as_u64().unwrap() as u32));
            }
        }
    }
    for (path, mode) in modes {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }
    let skills = BotSkills::new(data.clone(), Store);
    let cards = Cards::default();
    let manage = SkillManage {
        skills: &skills,
        cards: &cards,
    };
    let bot = Store.bot("bot-a").unwrap();
    let md = |name: &str, description: &str, body: &str| {
        format!("---\nname: {name}\ndescription: {description}\n---\n\n# {name}\n{body}")
    };
    let recap = md(
        "recap-notes",
        "Use when writing meeting recaps.",
        "\n1. List who came.\n2. Note decisions.\n",
    );
    let stage = |thread: &str, body: Value| {
        let active = || true;
        manage.stage(
            &Turn {
                from: &bot,
                thread_id: thread,
                owns_thread: owns(thread),
                active: &active,
            },
            &body,
        )
    };
    let find = |request_id: &str| -> (String, String, Value) {
        let messages = cards.messages.lock().unwrap();
        let (thread, row) = messages
            .iter()
            .find(|(_, row)| row["card"]["requestId"] == request_id)
            .unwrap()
            .clone();
        (
            thread,
            row["id"].as_str().unwrap().to_owned(),
            row["card"].clone(),
        )
    };
    let undo = |request_id: &str| {
        let (thread, id, card) = find(request_id);
        manage.undo("bot-a", &thread, &id, &card)
    };
    let resolve = |request_id: &str, behavior: &str, reviewed: Option<String>| {
        let (thread, id, card) = find(request_id);
        manage.resolve_switch(
            &SwitchAnswer {
                bot_id: "bot-a",
                bot_name: Some("Ada".into()),
                thread_id: &thread,
                request_id,
                behavior,
                reviewed_sha256: reviewed,
            },
            &id,
            &card,
        )
    };
    let mut last: HashMap<String, (String, String)> = HashMap::new();
    let mut saved: HashMap<&str, (String, String)> = HashMap::new();
    let mut observed: Vec<Value> = Vec::new();
    let steps = golden["steps"].as_array().unwrap();
    for step in steps {
        let label = step["label"].as_str().unwrap();
        let before = cards.messages.lock().unwrap().len();
        let receipt = |key: &str| saved.get(key).cloned().unwrap();
        let (status, answer) = match label {
            "create with a reference" => stage(
                "t-a",
                json!({ "action": "create", "skill_md": recap, "source": "conversation", "gist": "Meeting  recaps\nformat", "references": [{ "path": " references/example.md ", "content": "An example recap.\n" }] }),
            ),
            "create again" => stage(
                "t-a",
                json!({ "action": "create", "skill_md": recap, "source": "conversation" }),
            ),
            "patch it" => stage(
                "t-a",
                json!({ "action": "patch", "skill_name": "recap-notes", "old_string": "2. Note decisions.", "new_string": "2. Note decisions and owners." }),
            ),
            "patch with a passage not there" => stage(
                "t-a",
                json!({ "action": "patch", "skill_name": "recap-notes", "old_string": "nowhere", "new_string": "x" }),
            ),
            "patch an unknown skill" => stage(
                "t-a",
                json!({ "action": "patch", "skill_name": "ghost", "old_string": "a", "new_string": "b" }),
            ),
            "create a second skill of the person's rules" => stage(
                "t-a",
                json!({ "action": "create", "skill_md": md("meeting-recap", "Use when writing meeting recaps.", ""), "source": "conversation" }),
            ),
            "update without a name" => stage(
                "t-a",
                json!({ "action": "update", "skill_md": recap, "source": "conversation" }),
            ),
            "create without SKILL.md" => stage(
                "t-a",
                json!({ "action": "create", "skill_md": "  ", "source": "conversation" }),
            ),
            "create without source" => stage(
                "t-a",
                json!({ "action": "create", "skill_md": md("other", "Other.", ""), "source": " " }),
            ),
            "bad references" => stage(
                "t-a",
                json!({ "action": "create", "skill_md": md("other", "Other.", ""), "source": "conversation", "references": "no" }),
            ),
            "unknown action" => stage("t-a", json!({ "action": "dance", "source": "x" })),
            "invalid SKILL.md" => stage(
                "t-a",
                json!({ "action": "create", "skill_md": "no frontmatter", "source": "conversation" }),
            ),
            "a secret is hidden" => stage(
                "t-a",
                json!({ "action": "create", "skill_md": md("api-call", "Calls the API.", "\nUse key sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGH to call it.\n"), "source": "https://example.com/doc" }),
            ),
            "turn off the learned skill" | "turn it off again" => stage(
                "t-a",
                json!({ "action": "disable", "skill_name": "recap-notes" }),
            ),
            "turn on without a name" => {
                stage("t-a", json!({ "action": "enable", "skill_name": " " }))
            }
            "turn on an unknown skill" => {
                stage("t-a", json!({ "action": "enable", "skill_name": "ghost" }))
            }
            "delete a skill from this computer" => stage(
                "t-a",
                json!({ "action": "delete", "skill_name": "from-computer" }),
            ),
            "turn on a skill from this computer" => stage(
                "t-a",
                json!({ "action": "enable", "skill_name": "from-computer" }),
            ),
            "turn off a skill from this computer" => stage(
                "t-a",
                json!({ "action": "disable", "skill_name": "from-computer" }),
            ),
            "delete the folder skill" => stage(
                "t-a",
                json!({ "action": "delete", "skill_name": "folder-skill" }),
            ),
            "a conversation not the bot's" => stage(
                "t-other",
                json!({ "action": "disable", "skill_name": "recap-notes" }),
            ),
            "a guest's turn: turn it on" => {
                cards.guest.store(true, Ordering::SeqCst);
                stage(
                    "t-guest",
                    json!({ "action": "enable", "skill_name": "recap-notes" }),
                )
            }
            "the person answers with another skill's hash" => {
                resolve(&receipt("pending").0, "allow", Some("0".repeat(64)))
            }
            "the person approves" | "approved again" => {
                resolve(&receipt("pending").0, "allow", Some(receipt("pending").1))
            }
            "the person denies" => resolve(&receipt("denied").0, "deny", None),
            "undo turning off the skill from this computer" => {
                cards.guest.store(false, Ordering::SeqCst);
                undo(&receipt("importedOff").0)
            }
            "undo the turn-off" | "undo the turn-off again" => undo(&receipt("disable").0),
            "undo the patch" => undo(&receipt("patch").0),
            "undo the delete" | "undo the delete again" => undo(&receipt("delete").0),
            "undo the create" => undo(&receipt("create").0),
            _ => stage(
                "t-guest",
                json!({ "action": "disable", "skill_name": "recap-notes" }),
            ),
        };
        let appended: Vec<Value> = cards.messages.lock().unwrap()[before..]
            .iter()
            .map(|(thread, row)| {
                let mut out = json!({ "thread": thread });
                for (key, value) in row.as_object().unwrap() {
                    out[key] = value.clone();
                }
                out
            })
            .collect();
        for message in &appended {
            let request = &message["card"]["skillRequest"];
            last.insert(
                request["action"].as_str().unwrap().to_owned(),
                (
                    message["card"]["requestId"].as_str().unwrap().to_owned(),
                    request["sha256"].as_str().unwrap_or_default().to_owned(),
                ),
            );
        }
        let keep = |key: &str| last.get(key).cloned();
        match label {
            "patch it" => saved.insert("patch", keep("update").unwrap()),
            "a secret is hidden" => saved.insert("create", keep("create").unwrap()),
            "turn off the learned skill" => saved.insert("disable", keep("disable").unwrap()),
            "turn off a skill from this computer" => {
                saved.insert("importedOff", keep("disable").unwrap())
            }
            "delete the folder skill" => saved.insert("delete", keep("delete").unwrap()),
            "a guest's turn: turn it on" => saved.insert("pending", keep("enable").unwrap()),
            "a guest's turn: turn it off" => saved.insert("denied", keep("disable").unwrap()),
            _ => None,
        };
        let mut files = Vec::new();
        tree(&data, &data, &mut files);
        let answer: Value =
            serde_json::from_str(&answer.to_string().replace(&shown, "<DATA>")).unwrap();
        let appended: Value =
            serde_json::from_str(&Value::Array(appended).to_string().replace(&shown, "<DATA>"))
                .unwrap();
        observed.push(json!({ "label": label, "status": status, "answer": answer, "appended": appended, "tree": files }));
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
        for key in ["status", "answer", "appended", "tree"] {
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
                        .skip(at.saturating_sub(160))
                        .take(400)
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
    assert_eq!(steps.len(), 44);
}
