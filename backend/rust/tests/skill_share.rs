//! A learned skill shared through the library against pinned Node (`verification/skill-share-oracle.mjs`): each share,
//! rewrite and Undo's answer, the assignments it saved, what an older conversation keeps and its one-time note, and the
//! files after every step.
#![cfg(unix)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use omb_backend::skills::folder::{FolderFile, install};
use omb_backend::skills::learned::{LearnedSkills, WriteInput};
use omb_backend::skills::library::Library;
use omb_backend::skills::own::OwnSkills;
use omb_backend::skills::share::{
    Refused, Share, ShareBot, SharedUndo, SharedUpdate, conversation_assigned_skills,
    prepare_share_note, share_learned_skill, shared_assignment_times, shared_skill_editable,
    undo_shared_learned_skill, update_shared_learned_skill,
};
use omb_backend::skills::staged::StagedWrites;
use serde_json::{Map, Value, json};

const GOLDEN: &str = include_str!(
    "../../../verification/baselines/2026-12-24-e4-skills-memory/skill-share-node.json"
);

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
        } else if !path.contains("/staged/") {
            let text = String::from_utf8_lossy(&fs::read(&full).unwrap()).replace(&shown, "<DATA>");
            out.push(json!({ "path": path, "kind": "file", "mode": meta.permissions().mode() & 0o777, "text": text }));
        }
    }
}

fn masked(value: &Value) -> String {
    let text = serde_json::to_string(value).unwrap();
    let text = regex::Regex::new(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z")
        .unwrap()
        .replace_all(&text, "<time>")
        .into_owned();
    regex::Regex::new(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
        .unwrap()
        .replace_all(&text, "<id>")
        .into_owned()
}

fn names(value: &Value) -> Option<Vec<String>> {
    value.as_array().map(|names| {
        names
            .iter()
            .map(|name| name.as_str().unwrap().to_owned())
            .collect()
    })
}

fn number(at: f64) -> Value {
    if at.fract() == 0.0 {
        json!(at as i64)
    } else {
        json!(at)
    }
}

fn refusal(refused: Refused) -> Value {
    let mut out = json!({ "error": refused.error });
    if refused.stale {
        out["stale"] = json!(true);
    }
    out
}

#[test]
fn learned_skills_are_shared_as_pinned_node_shares_them() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().canonicalize().unwrap();
    let shown = data.to_string_lossy().into_owned();
    let own = OwnSkills::new(data.clone());
    let staged = StagedWrites::new(data.clone());
    let learned = LearnedSkills {
        own: &own,
        staged: &staged,
    };
    let library = Library::new(data.clone());
    let bots: RefCell<Vec<ShareBot>> = RefCell::new(
        golden["bots"]
            .as_array()
            .unwrap()
            .iter()
            .map(|bot| ShareBot {
                id: bot["id"].as_str().unwrap().to_owned(),
                name: bot["name"].as_str().unwrap().to_owned(),
                section: bot["section"].as_str().map(str::to_owned),
                assigned_skills: None,
                visibility: bot.get("visibility").cloned(),
            })
            .collect(),
    );
    let mut answers: HashMap<String, Value> = HashMap::new();
    let mut failures = Vec::new();
    let steps = golden["steps"].as_array().unwrap();
    for step in steps {
        let patches: RefCell<Vec<Value>> = RefCell::new(Vec::new());
        let patch = |bot_id: &str, names: &[String]| {
            patches
                .borrow_mut()
                .push(json!({ "botId": bot_id, "assignedSkills": names }));
            bots.borrow_mut()
                .iter_mut()
                .find(|bot| bot.id == bot_id)
                .unwrap()
                .assigned_skills = Some(names.to_vec());
        };
        let who = step["bot"]
            .as_str()
            .or(step["author"].as_str())
            .unwrap_or_default()
            .to_owned();
        let snapshot = bots.borrow().clone();
        let bot = snapshot.iter().find(|bot| bot.id == who).cloned();
        let skill_md = step["skillMd"].as_str().unwrap_or_default();
        let answer = match step["op"].as_str().unwrap() {
            "learn" => {
                let mut files = vec![("SKILL.md".to_owned(), skill_md.to_owned())];
                for file in step["references"].as_array().into_iter().flatten() {
                    files.push((
                        file["path"].as_str().unwrap().to_owned(),
                        file["content"].as_str().unwrap().to_owned(),
                    ));
                }
                let entry = learned
                    .stage(
                        &who,
                        WriteInput {
                            action: "create".into(),
                            target_name: None,
                            files,
                            gist: None,
                            source: Some("learn:conversation".into()),
                            keep_references: true,
                        },
                    )
                    .unwrap();
                learned
                    .apply(&who, entry["id"].as_str().unwrap(), None, None, &mut |_| {
                        Ok(())
                    })
                    .unwrap();
                Value::Null
            }
            "disable" => {
                own.set_enabled(&who, step["name"].as_str().unwrap(), false)
                    .unwrap();
                Value::Null
            }
            "import" => {
                let file = FolderFile {
                    path: "SKILL.md".into(),
                    content: skill_md.as_bytes().to_vec(),
                    executable: false,
                };
                install(&own, &who, "Local folder", &[file]).unwrap();
                let name = skill_md
                    .lines()
                    .nth(1)
                    .unwrap()
                    .trim_start_matches("name: ");
                own.set_enabled(&who, name, true).unwrap();
                Value::Null
            }
            "assign" => {
                bots.borrow_mut()
                    .iter_mut()
                    .find(|one| one.id == who)
                    .unwrap()
                    .assigned_skills = names(&step["names"]);
                Value::Null
            }
            "share" => {
                let audience = step.get("audience");
                match share_learned_skill(
                    &own,
                    &library,
                    Share {
                        author: bot.as_ref().unwrap(),
                        bots: &snapshot,
                        name: step["name"].as_str().unwrap(),
                        patch: &patch,
                        expect_sha256: step["expect"].as_str(),
                        audience: audience.map(Some),
                        now: step["now"].as_i64().unwrap(),
                    },
                ) {
                    Ok(record) => record,
                    Err(refused) => refusal(refused),
                }
            }
            "times" => Value::Object(
                shared_assignment_times(&library, &who)
                    .into_iter()
                    .map(|(name, at)| (name, number(at)))
                    .collect::<Map<_, _>>(),
            ),
            "conversation" => json!(conversation_assigned_skills(
                &library,
                &who,
                bot.as_ref().unwrap().assigned_skills.as_deref(),
                step["startedAt"].as_f64(),
            )),
            "note" => {
                let private = names(&step["private"]).unwrap();
                let thread = step["thread"].as_str().unwrap();
                let note = prepare_share_note(
                    &library,
                    &who,
                    thread,
                    bot.as_ref().unwrap().assigned_skills.as_deref(),
                    step["startedAt"].as_f64(),
                    &private,
                );
                if step["commit"] == true {
                    note.commit(&library, &who, thread);
                }
                json!({ "text": note.text.replace(&shown, "<DATA>") })
            }
            "editable" => json!(shared_skill_editable(
                &own,
                &library,
                &who,
                bot.as_ref().unwrap().assigned_skills.as_deref(),
                step["name"].as_str().unwrap(),
            )),
            "update" => {
                let audience = step.get("audience");
                match update_shared_learned_skill(
                    &own,
                    &library,
                    SharedUpdate {
                        bot: bot.as_ref().unwrap(),
                        bots: &snapshot,
                        name: step["name"].as_str().unwrap(),
                        skill_md,
                        expect_sha256: step["expect"].as_str().unwrap(),
                        patch: &patch,
                        assign_onward: step["assignOnward"] == true,
                        audience: audience.map(Some),
                        now: step["now"].as_i64().unwrap(),
                    },
                ) {
                    Ok(updated) => updated,
                    Err(error) => json!({ "error": error }),
                }
            }
            _ => {
                let from = answers[step["from"].as_str().unwrap()].clone();
                let record = from.get("share").cloned().unwrap_or(from.clone());
                let previous = from.get("previous").filter(|_| who == "bot-b");
                match undo_shared_learned_skill(
                    &library,
                    SharedUndo {
                        author_id: &who,
                        name: step["name"].as_str().unwrap(),
                        action: step["action"].as_str().unwrap(),
                        share: &record,
                        previous,
                        bots: &snapshot,
                        patch: &patch,
                    },
                ) {
                    Ok(true) => json!({ "undone": true }),
                    Ok(false) => json!({ "stale": true }),
                    Err(error) => json!({ "error": error }),
                }
            }
        };
        if let Some(label) = step["label"].as_str() {
            answers.insert(label.to_owned(), answer.clone());
        }
        let mut files = Vec::new();
        tree(&data, &data, &mut files);
        let assigned: Vec<Value> = bots
            .borrow()
            .iter()
            .map(|bot| json!([bot.id, bot.assigned_skills]))
            .collect();
        let want_assigned: Vec<Value> = step["bots"]
            .as_array()
            .unwrap()
            .iter()
            .map(|bot| json!([bot["id"], names(&bot["assignedSkills"])]))
            .collect();
        let label = step["label"]
            .as_str()
            .unwrap_or(step["op"].as_str().unwrap());
        let want_answer = step["answer"].clone();
        for (key, want, got) in [
            ("answer", want_answer, answer),
            (
                "patches",
                step["patches"].clone(),
                Value::Array(patches.into_inner()),
            ),
            (
                "assigned",
                Value::Array(want_assigned),
                Value::Array(assigned),
            ),
            ("tree", step["tree"].clone(), Value::Array(files)),
        ] {
            let (want, got) = (masked(&want), masked(&got));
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
                    "{label} {key}\n  node …{}\n  rust …{}",
                    around(&want),
                    around(&got)
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} differences:\n{}",
        failures.len(),
        failures.join("\n")
    );
    assert_eq!(steps.len(), 42);
}
