//! The skills library switched on and off against pinned Node (`verification/skills-library-migration-oracle.mjs`): each
//! boot sweep's outcomes, assignments and saved assignments, the archive slots, a private entry put back, the rollback
//! sweeps and the files after every step.
#![cfg(unix)]

use std::cell::RefCell;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::LazyLock;

use omb_backend::skills::folder::{FolderFile, install};
use omb_backend::skills::library::{DepartmentSource, Install, Library};
use omb_backend::skills::migration::{
    SweepBot, boot_sweep, bot_ids_with_skill_state, migrate_bot, restore_bot,
    restore_manifest_entry, rollback_sweep,
};
use omb_backend::skills::own::OwnSkills;
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const GOLDEN: &str = include_str!(
    "../../../verification/baselines/2026-12-24-e4-skills-memory/skills-library-migration-node.json"
);

struct NoDepartments;

impl DepartmentSource for NoDepartments {
    fn department_keys(&self) -> Vec<(String, String)> {
        Vec::new()
    }
    fn sections(&self) -> Option<Vec<String>> {
        Some(Vec::new())
    }
    fn ensure_department_key(&self, _: &str) -> bool {
        false
    }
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
        } else {
            let text = String::from_utf8_lossy(&fs::read(&full).unwrap()).replace(&shown, "<DATA>");
            out.push(json!({ "path": path, "kind": "file", "mode": meta.permissions().mode() & 0o777, "text": text }));
        }
    }
}

fn masked(value: &Value) -> String {
    static ISO: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z").unwrap());
    ISO.replace_all(&serde_json::to_string(value).unwrap(), "<time>")
        .into_owned()
}

fn sweep_bots(value: &Value) -> Vec<SweepBot> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|bot| SweepBot {
            id: bot["id"].as_str().unwrap().to_owned(),
            section: None,
            assigned_skills: bot["assignedSkills"].as_array().map(|names| {
                names
                    .iter()
                    .map(|name| name.as_str().unwrap().to_owned())
                    .collect()
            }),
        })
        .collect()
}

fn without_time(mut report: Value) -> Value {
    report.as_object_mut().unwrap().shift_remove("ranAt");
    report
}

#[test]
fn the_library_moves_and_puts_back_skills_as_pinned_node_does() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().canonicalize().unwrap();
    let shown = data.to_string_lossy().into_owned();
    let own = OwnSkills::new(data.clone());
    let library = Library::new(data.clone());
    let departments = library.departments(&NoDepartments);
    let mut failures = Vec::new();
    let steps = golden["steps"].as_array().unwrap();
    for step in steps {
        let patches: RefCell<Vec<Value>> = RefCell::new(Vec::new());
        let answer = match step["op"].as_str().unwrap() {
            "install" => {
                let bot = step["bot"].as_str().unwrap();
                let files: Vec<FolderFile> = step["files"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|file| FolderFile {
                        path: file["path"].as_str().unwrap().to_owned(),
                        content: file["content"].as_str().unwrap().as_bytes().to_vec(),
                        executable: false,
                    })
                    .collect();
                install(&own, bot, step["source"].as_str().unwrap(), &files).unwrap();
                if step["enabled"] == true {
                    let skill_md = step["files"][0]["content"].as_str().unwrap();
                    let name = skill_md
                        .lines()
                        .nth(1)
                        .unwrap()
                        .trim_start_matches("name: ");
                    own.set_enabled(bot, name, true).unwrap();
                }
                Value::Null
            }
            "tamper" => {
                fs::write(
                    data.join(step["path"].as_str().unwrap()),
                    step["content"].as_str().unwrap(),
                )
                .unwrap();
                Value::Null
            }
            "library" => {
                library
                    .install(Install {
                        name: step["name"].as_str().unwrap().to_owned(),
                        instructions: step["instructions"].as_str().unwrap().to_owned(),
                        source: "Local folder".into(),
                        approved: step["approved"] == true,
                        ..Install::default()
                    })
                    .unwrap();
                Value::Null
            }
            "boot" => {
                let patch = |bot: &str, names: &[String]| {
                    patches
                        .borrow_mut()
                        .push(json!({ "botId": bot, "assignedSkills": names }));
                };
                without_time(
                    boot_sweep(&own, &library, &sweep_bots(&step["bots"]), Some(&patch)).unwrap(),
                )
            }
            "migrate" => {
                let bot = step["bot"].as_str().unwrap();
                let (outcomes, assigned) = migrate_bot(&own, &library, bot).unwrap();
                let assignments = if assigned.is_empty() {
                    json!({})
                } else {
                    json!({ bot: assigned })
                };
                json!({ "outcomes": outcomes, "assignments": assignments })
            }
            "manifest" => {
                let mut entry = step["entry"].clone();
                if entry["sha256"] == "$sha:iota" {
                    let skill_md = "---\nname: iota\ndescription: Iota notes.\n---\n\n# iota\n";
                    entry["sha256"] = json!(format!("{:x}", Sha256::digest(skill_md.as_bytes())));
                }
                match restore_manifest_entry(
                    &own,
                    step["bot"].as_str().unwrap(),
                    step["name"].as_str().unwrap(),
                    &entry,
                ) {
                    Ok(()) => json!({ "restored": true }),
                    Err(error) => json!({ "error": error }),
                }
            }
            "rollback" => without_time(rollback_sweep(
                &own,
                &library,
                &sweep_bots(&step["bots"]),
                &departments,
            )),
            "restore" => {
                let bot = &sweep_bots(&json!([step["bot"]]))[0];
                json!({ "outcomes": restore_bot(&own, &library, bot, &departments, false) })
            }
            _ => json!(bot_ids_with_skill_state(&data)),
        };
        let answer: Value =
            serde_json::from_str(&answer.to_string().replace(&shown, "<DATA>")).unwrap();
        let mut files = Vec::new();
        tree(&data, &data, &mut files);
        let label = step["label"]
            .as_str()
            .unwrap_or(step["op"].as_str().unwrap());
        for (key, want, got) in [
            ("answer", &step["answer"], &answer),
            (
                "patches",
                &step["patches"],
                &Value::Array(patches.into_inner()),
            ),
            ("tree", &step["tree"], &Value::Array(files)),
        ] {
            let (want, got) = (masked(want), masked(got));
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
    assert_eq!(steps.len(), 29);
}
