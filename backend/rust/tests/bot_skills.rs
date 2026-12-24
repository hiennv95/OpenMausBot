//! A bot's skills in order and their switches against pinned Node's recorded answers
//! (`verification/bot-skills-oracle.mjs`): every answer, and every file under the data folder after each change.
#![cfg(unix)]

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use axum::body::{Body, to_bytes};
use axum::http::Request;
use omb_backend::skills::bot::{BotSkills, SkillBot, SkillsSource, TaskPlace};
use omb_backend::skills::native::Engine;
use serde_json::{Map, Value, json};
use tower::ServiceExt;

const GOLDEN: &str = include_str!(
    "../../../verification/baselines/2026-12-24-e4-skills-memory/bot-skills-node.json"
);

struct Roots {
    data: PathBuf,
    home: PathBuf,
    project: PathBuf,
}

impl Roots {
    fn unmask(&self, text: &str) -> String {
        text.replace("<DATA>", &self.data.to_string_lossy())
            .replace("<HOME>", &self.home.to_string_lossy())
            .replace("<PROJECT>", &self.project.to_string_lossy())
    }

    fn mask(&self, text: &str) -> String {
        text.replace(&*self.data.to_string_lossy(), "<DATA>")
            .replace(&*self.home.to_string_lossy(), "<HOME>")
            .replace(&*self.project.to_string_lossy(), "<PROJECT>")
    }
}

struct Source {
    home: PathBuf,
    project: PathBuf,
}

impl SkillsSource for Source {
    fn bot(&self, id: &str) -> Option<SkillBot> {
        let base = |id: &str, name: &str| SkillBot {
            id: id.into(),
            thread_id: format!("t-{id}"),
            name: name.into(),
            instance_id: format!("i-{id}"),
            ..SkillBot::default()
        };
        match id {
            "bot-a" => Some(SkillBot {
                section: Some("Sales".into()),
                cwd: Some(self.project.join("sub/work").to_string_lossy().into_owned()),
                description: Some("Sells things".into()),
                ..base(id, "Ada")
            }),
            "bot-b" => Some(SkillBot {
                description: Some("Weather and forecasts".into()),
                ..base(id, "Bob")
            }),
            "bot-c" => Some(SkillBot {
                soul: Some("Forecast the weather every morning".into()),
                instance_id: "i-none".into(),
                ..base(id, "Cleo")
            }),
            "bot-d" | "bot-e" => Some(SkillBot {
                description: Some("Spreadsheet cleanup".into()),
                instance_id: "i-none".into(),
                ..base(id, if id == "bot-d" { "Dee" } else { "Eve" })
            }),
            _ => None,
        }
    }

    fn task(&self, bot_id: &str, thread_id: &str) -> Option<TaskPlace> {
        match (bot_id, thread_id) {
            ("bot-a", "t-elsewhere") => Some(TaskPlace {
                cwd: Some(self.project.join("sub").to_string_lossy().into_owned()),
                resumed: false,
            }),
            ("bot-a", "t-resumed") => Some(TaskPlace {
                cwd: None,
                resumed: true,
            }),
            ("bot-a", "t-nested") => Some(TaskPlace {
                cwd: Some(
                    self.project
                        .join("nested/repo/work")
                        .to_string_lossy()
                        .into_owned(),
                ),
                resumed: false,
            }),
            _ => None,
        }
    }

    fn engine(&self, instance_id: &str) -> Option<Engine> {
        let driver = match instance_id {
            "i-bot-a" => "claudeAgent",
            "i-bot-b" => "codex",
            _ => return None,
        };
        Some(Engine {
            driver_kind: driver.into(),
            environment: Map::new(),
        })
    }

    fn claude_user_skills(&self) -> bool {
        true
    }

    fn skills_library(&self) -> bool {
        false
    }

    fn device_ids(&self, bot: &SkillBot) -> Vec<String> {
        if bot.id == "bot-b" {
            vec!["dev-1".into()]
        } else {
            Vec::new()
        }
    }

    fn section_context(&self, _section: &str) -> Option<String> {
        None
    }

    fn home(&self) -> PathBuf {
        self.home.clone()
    }

    fn env(&self, _key: &str) -> Option<String> {
        None
    }
}

fn build(roots: &Roots, fixture: &[Value]) {
    let mut modes: Vec<(PathBuf, u32)> = Vec::new();
    for entry in fixture {
        let path = PathBuf::from(roots.unmask(entry["path"].as_str().unwrap()));
        match entry["kind"].as_str().unwrap() {
            "dir" => fs::create_dir_all(&path).unwrap(),
            "link" => {
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::os::unix::fs::symlink(roots.unmask(entry["target"].as_str().unwrap()), &path)
                    .unwrap();
            }
            _ => {
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(&path, roots.unmask(entry["text"].as_str().unwrap())).unwrap();
                let file = fs::File::options().write(true).open(&path).unwrap();
                file.set_modified(
                    UNIX_EPOCH + Duration::from_secs(entry["mtime"].as_u64().unwrap()),
                )
                .unwrap();
                modes.push((path, entry["mode"].as_u64().unwrap() as u32));
            }
        }
    }
    for (path, mode) in modes {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }
}

fn tree(roots: &Roots, dir: &Path, out: &mut Vec<Value>) {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    for name in names {
        let full = dir.join(&name);
        let meta = fs::symlink_metadata(&full).unwrap();
        let path = roots.mask(&full.to_string_lossy());
        if meta.file_type().is_symlink() {
            let target = roots.mask(&fs::read_link(&full).unwrap().to_string_lossy());
            out.push(json!({ "path": path, "kind": "link", "target": target }));
        } else if meta.is_dir() {
            out.push(json!({ "path": path, "kind": "dir" }));
            if !name.ends_with("link-removal") {
                tree(roots, &full, out);
            }
        } else {
            let text = roots.mask(&String::from_utf8_lossy(&fs::read(&full).unwrap()));
            out.push(json!({ "path": path, "kind": "file", "mode": meta.permissions().mode() & 0o777, "text": text }));
        }
    }
}

fn first_difference(node: &Value, rust: &Value) -> (String, String) {
    if let (Some(a), Some(b)) = (node["skills"].as_array(), rust["skills"].as_array()) {
        for i in 0..a.len().max(b.len()) {
            if a.get(i) != b.get(i) {
                return (
                    format!("#{i} {:?}", a.get(i)),
                    format!("#{i} {:?}", b.get(i)),
                );
            }
        }
    }
    (node.to_string(), rust.to_string())
}

#[tokio::test]
async fn a_bots_skills_list_switch_and_go_as_pinned_node_has_them() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    let (data, home, project) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let roots = Roots {
        data: data.path().canonicalize().unwrap(),
        home: home.path().canonicalize().unwrap(),
        project: project.path().canonicalize().unwrap(),
    };
    build(&roots, golden["fixture"].as_array().unwrap());
    let app = BotSkills::new(
        roots.data.clone(),
        Source {
            home: roots.home.clone(),
            project: roots.project.clone(),
        },
    )
    .router();
    let mut failures = Vec::new();
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for step in golden["steps"].as_array().unwrap() {
        let method = step["method"].as_str().unwrap();
        let path = step["path"].as_str().unwrap();
        let label = format!("{method} {path}");
        let body = match &step["body"] {
            Value::Null => Body::empty(),
            Value::String(raw) if raw.starts_with("RAW:") => Body::from(raw[4..].to_owned()),
            other => Body::from(other.to_string()),
        };
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .body(body)
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status().as_u16();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        *counts.entry(method).or_default() += 1;
        if step["answer"] == json!({ "error": "passed on" }) {
            if status != 404 || !bytes.is_empty() {
                failures.push(format!(
                    "{label}: Node passed it on, Rust answered {status}"
                ));
            }
            continue;
        }
        let answer: Value =
            serde_json::from_str(&roots.mask(&String::from_utf8_lossy(&bytes))).unwrap();
        let in_order = |value: &Value| serde_json::to_string(value).unwrap();
        if status != step["status"].as_u64().unwrap() as u16
            || in_order(&answer) != in_order(&step["answer"])
        {
            let (node, rust) = first_difference(&step["answer"], &answer);
            failures.push(format!(
                "{label}\n  node {} {node}\n  rust {status} {rust}",
                step["status"]
            ));
        }
        if let Some(expected) = step.get("tree").filter(|tree| !tree.is_null()) {
            let mut observed = Vec::new();
            tree(&roots, &roots.data, &mut observed);
            let observed = Value::Array(observed);
            if &observed != expected {
                let left: Vec<&Value> = expected
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|e| !observed.as_array().unwrap().contains(e))
                    .collect();
                let right: Vec<&Value> = observed
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|e| !expected.as_array().unwrap().contains(e))
                    .collect();
                failures.push(format!(
                    "{label}: files differ\n  only node {left:?}\n  only rust {right:?}"
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} steps differ:\n{}",
        failures.len(),
        golden["steps"].as_array().unwrap().len(),
        failures.join("\n")
    );
    assert_eq!(counts["PATCH"], 19);
}
