//! workflow_edit and its Undo against pinned Node (`verification/skill-burger-edit-oracle.mjs`): every answer and every
//! file of the skills library after each change.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};

use omb_backend::skill_burger::runner::{Exec, ShellInput, StepExecutors, Stop};
use omb_backend::skill_burger::runs::{BurgerTurn, SkillBurgerRuns};
use regex::Regex;
use serde_json::{Value, json};

const GOLDEN: &str = include_str!(
    "../../../verification/baselines/2026-12-24-e4-skills-memory/skill-burger-edit-node.json"
);

struct Nothing;

impl StepExecutors for Nothing {
    fn shell(&self, _: ShellInput, _: &Stop) -> Exec {
        Exec::failed("no shell")
    }
    fn app(&self, _: &str, _: &str, _: &Value, _: Option<&str>, _: &Stop, _: usize) -> Exec {
        Exec::failed("no apps")
    }
    fn browser(&self, _: &str, _: &str, _: &Stop) -> Exec {
        Exec::failed("no browser")
    }
    fn file(&self, _: &str, _: &str, _: &Stop) -> Exec {
        Exec::failed("no files")
    }
}

struct Turn(Arc<AtomicBool>);

impl BurgerTurn for Turn {
    fn bot_id(&self) -> String {
        "bot-a".into()
    }
    fn thread_id(&self) -> String {
        "t-a".into()
    }
    fn executors(&self) -> Arc<dyn StepExecutors> {
        Arc::new(Nothing)
    }
    fn publish(&self, _event: Value) {}
    fn may_edit_burgers(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

struct Masker {
    data: String,
    ids: Vec<String>,
}

impl Masker {
    fn text(&mut self, text: &str) -> String {
        static UUID: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}").unwrap()
        });
        static ISO: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z").unwrap());
        let text = text.replace(&self.data, "<DATA>");
        let text = ISO.replace_all(&text, "<ISO>").into_owned();
        UUID.replace_all(&text, |found: &regex::Captures| {
            let id = found[0].to_owned();
            let at = self
                .ids
                .iter()
                .position(|seen| *seen == id)
                .unwrap_or_else(|| {
                    self.ids.push(id);
                    self.ids.len() - 1
                });
            format!("<UUID{}>", at + 1)
        })
        .into_owned()
    }

    fn value(&mut self, value: &Value) -> Value {
        serde_json::from_str(&self.text(&value.to_string())).unwrap()
    }
}

fn tree(root: &Path) -> Vec<Value> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<Value>) {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        for name in names {
            let full = dir.join(&name);
            let path = full.to_string_lossy()[root.to_string_lossy().len()..].to_owned();
            let meta = fs::symlink_metadata(&full).unwrap();
            if meta.is_dir() {
                out.push(json!({ "path": path, "kind": "dir" }));
                walk(root, &full, out);
            } else {
                out.push(json!({ "path": path, "kind": "file", "mode": meta.permissions().mode() & 0o777, "text": String::from_utf8_lossy(&fs::read(&full).unwrap()) }));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out
}

#[test]
fn workflow_edit_and_its_undo_change_saved_burgers_as_pinned_node_does() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    let data = tempfile::tempdir().unwrap();
    let data: PathBuf = data.path().canonicalize().unwrap();
    let root = data.join("skills-library");
    for entry in golden["fixture"].as_array().unwrap() {
        let path = root.join(entry["path"].as_str().unwrap().trim_start_matches('/'));
        if entry["kind"] == "dir" {
            fs::create_dir_all(&path).unwrap();
        } else {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, entry["text"].as_str().unwrap()).unwrap();
            fs::set_permissions(
                &path,
                fs::Permissions::from_mode(entry["mode"].as_u64().unwrap() as u32),
            )
            .unwrap();
        }
    }
    let runs = SkillBurgerRuns::new(data.clone(), || 1_800_000_000_000);
    let may_edit = Arc::new(AtomicBool::new(true));
    let turn = Turn(may_edit.clone());
    let mut masker = Masker {
        data: data.to_string_lossy().into_owned(),
        ids: Vec::new(),
    };
    let mut undos: Vec<Option<String>> = Vec::new();
    let mut failures = Vec::new();
    for step in golden["steps"].as_array().unwrap() {
        let op = &step["op"];
        if let Some(flag) = op.get("mayEdit").and_then(Value::as_bool) {
            may_edit.store(flag, Ordering::SeqCst);
            undos.push(None);
            continue;
        }
        let undoing = op.get("undo").is_some();
        let body = if undoing {
            let id = match &op["undo"] {
                Value::Number(index) => undos
                    .get(index.as_u64().unwrap() as usize)
                    .cloned()
                    .flatten()
                    .unwrap_or_else(|| "missing".into()),
                other => other.as_str().unwrap().to_owned(),
            };
            json!({ "undo": id })
        } else {
            op.clone()
        };
        let (status, answer) = if undoing {
            runs.undo(&turn, &body)
        } else {
            runs.edit(&turn, &body)
        };
        undos.push(answer["undo"].as_str().map(str::to_owned));
        let label = format!("#{} {}", step["index"], op);
        let body = masker.value(&body);
        if body != step["body"] {
            failures.push(format!("{label}: request {body} vs {}", step["body"]));
        }
        let answer = masker.value(&json!({ "status": status, "body": answer }));
        let in_order = |value: &Value| serde_json::to_string_pretty(value).unwrap();
        if in_order(&answer) != in_order(&step["answer"]) {
            failures.push(format!(
                "{label}\n  node {}\n  rust {}",
                in_order(&step["answer"]),
                in_order(&answer)
            ));
        }
        let observed = masker.value(&json!(tree(&root)));
        if in_order(&observed) != in_order(&step["tree"]) {
            let expected = step["tree"].as_array().unwrap();
            let left: Vec<&Value> = expected
                .iter()
                .filter(|entry| !observed.as_array().unwrap().contains(entry))
                .collect();
            let right: Vec<&Value> = observed
                .as_array()
                .unwrap()
                .iter()
                .filter(|entry| !expected.contains(entry))
                .collect();
            failures.push(format!(
                "{label}: files differ\n  only node {left:#?}\n  only rust {right:#?}"
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} steps differ:\n{}",
        failures.len(),
        failures.join("\n\n")
    );
}
