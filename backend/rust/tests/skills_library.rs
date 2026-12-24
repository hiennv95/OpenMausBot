//! The skills library, a skill from a folder or a template, and the saved burgers of a chat's `/` list, against pinned
//! Node's recorded answers (`verification/skills-library-oracle.mjs`): every answer, every file under the data folder
//! after each change, and each bot's assignments.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use axum::body::{Body, to_bytes};
use axum::http::Request;
use omb_backend::skills::bot::{BotSkills, SkillBot, SkillsSource, TaskPlace};
use omb_backend::skills::native::Engine;
use regex::Regex;
use serde_json::{Value, json};
use tower::ServiceExt;

const GOLDEN: &str = include_str!(
    "../../../verification/baselines/2026-12-24-e4-skills-memory/skills-library-node.json"
);

#[derive(Clone)]
struct Source {
    data: PathBuf,
    home: PathBuf,
    library: Arc<AtomicBool>,
    bots: Arc<Mutex<Vec<SkillBot>>>,
}

fn bot(id: &str, name: &str, section: Option<&str>, assigned: Option<&[&str]>) -> SkillBot {
    SkillBot {
        id: id.into(),
        thread_id: format!("t-{id}"),
        name: name.into(),
        instance_id: "i-none".into(),
        section: section.map(str::to_owned),
        assigned_skills: assigned.map(|names| names.iter().map(|name| name.to_string()).collect()),
        created_at: Some(1000.0 + f64::from(id.as_bytes()[4])),
        ..SkillBot::default()
    }
}

impl Source {
    fn departments_file(&self) -> Value {
        fs::read(self.data.join("section-contexts.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or(json!({}))
    }

    fn sections_of(file: &Value) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let names = file["sections"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned);
        let contexts = file["contexts"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(name, _)| name.clone());
        for name in names.chain(contexts) {
            let name = name.trim().to_owned();
            if !name.is_empty() && !out.contains(&name) {
                out.push(name);
            }
        }
        out
    }
}

impl SkillsSource for Source {
    fn bot(&self, id: &str) -> Option<SkillBot> {
        self.bots
            .lock()
            .unwrap()
            .iter()
            .find(|bot| bot.id == id)
            .cloned()
    }

    fn task(&self, bot_id: &str, thread_id: &str) -> Option<TaskPlace> {
        (bot_id == "bot-a" && thread_id == "t-chat").then_some(TaskPlace {
            cwd: None,
            resumed: false,
        })
    }

    fn engine(&self, _instance_id: &str) -> Option<Engine> {
        None
    }

    fn claude_user_skills(&self) -> bool {
        false
    }

    fn skills_library(&self) -> bool {
        self.library.load(Ordering::SeqCst)
    }

    fn device_ids(&self, _bot: &SkillBot) -> Vec<String> {
        Vec::new()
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

    fn bots(&self) -> Option<Vec<SkillBot>> {
        Some(self.bots.lock().unwrap().clone())
    }

    fn patch_assigned(&self, bot_id: &str, assigned: Vec<String>) {
        if let Some(bot) = self
            .bots
            .lock()
            .unwrap()
            .iter_mut()
            .find(|bot| bot.id == bot_id)
        {
            bot.assigned_skills = Some(assigned);
        }
    }

    fn department_keys(&self) -> Vec<(String, String)> {
        let file = self.departments_file();
        Self::sections_of(&file)
            .into_iter()
            .filter_map(|name| Some((name.clone(), file["memoryKeys"][&name].as_str()?.to_owned())))
            .collect()
    }

    fn sections(&self) -> Option<Vec<String>> {
        Some(Self::sections_of(&self.departments_file()))
    }

    /// `ensureSectionMemoryKey` and `saveFile` of pinned Node, for a file with no members, coordination, defaults or colours.
    fn ensure_department_key(&self, name: &str) -> bool {
        let file = self.departments_file();
        let sections = Self::sections_of(&file);
        if name.is_empty()
            || !sections.iter().any(|one| one == name)
            || file["memoryKeys"].get(name).is_some()
        {
            return true;
        }
        let mut keys = file["memoryKeys"].as_object().cloned().unwrap_or_default();
        keys.insert(name.into(), json!(name));
        let saved = json!({ "version": 1, "memoryKeys": keys, "sections": sections, "contexts": file["contexts"] });
        let path = self.data.join("section-contexts.json");
        fs::write(&path, serde_json::to_string_pretty(&saved).unwrap()).is_ok()
            && fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).is_ok()
    }
}

fn mask(data: &Path, home: &Path, text: &str) -> String {
    static UUID: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}").unwrap()
    });
    static ISO: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z").unwrap());
    let text = text
        .replace(&*data.to_string_lossy(), "<DATA>")
        .replace(&*home.to_string_lossy(), "<HOME>");
    let text = UUID.replace_all(&text, "<UUID>");
    ISO.replace_all(&text, "<ISO>").into_owned()
}

fn build(data: &Path, fixture: &[Value]) {
    let mut modes: Vec<(PathBuf, u32)> = Vec::new();
    let unmask = |text: &str| text.replace("<DATA>", &data.to_string_lossy());
    for entry in fixture {
        let path = PathBuf::from(unmask(entry["path"].as_str().unwrap()));
        match entry["kind"].as_str().unwrap() {
            "dir" => fs::create_dir_all(&path).unwrap(),
            "link" => {
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::os::unix::fs::symlink(unmask(entry["target"].as_str().unwrap()), &path)
                    .unwrap();
            }
            _ => {
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(&path, unmask(entry["text"].as_str().unwrap())).unwrap();
                modes.push((path, entry["mode"].as_u64().unwrap() as u32));
            }
        }
    }
    for (path, mode) in modes {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }
}

fn tree(data: &Path, home: &Path) -> Vec<Value> {
    fn walk(data: &Path, home: &Path, dir: &Path, out: &mut Vec<Value>) {
        for entry in fs::read_dir(dir).unwrap().flatten() {
            let full = entry.path();
            let meta = fs::symlink_metadata(&full).unwrap();
            let path = mask(data, home, &full.to_string_lossy());
            if meta.file_type().is_symlink() {
                let target = mask(data, home, &fs::read_link(&full).unwrap().to_string_lossy());
                out.push(json!({ "path": path, "kind": "link", "target": target }));
            } else if meta.is_dir() {
                out.push(json!({ "path": path, "kind": "dir" }));
                walk(data, home, &full, out);
            } else {
                let text = mask(
                    data,
                    home,
                    &String::from_utf8_lossy(&fs::read(&full).unwrap()),
                );
                out.push(json!({ "path": path, "kind": "file", "mode": meta.permissions().mode() & 0o777, "text": text }));
            }
        }
    }
    let mut out = Vec::new();
    walk(data, home, data, &mut out);
    out.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
    out
}

#[tokio::test]
async fn the_skills_library_folders_and_templates_answer_as_pinned_node_does() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    let (data, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let data = data.path().canonicalize().unwrap();
    let home = home.path().canonicalize().unwrap();
    build(&data, golden["fixture"].as_array().unwrap());
    let source = Source {
        data: data.clone(),
        home: home.clone(),
        library: Arc::new(AtomicBool::new(true)),
        bots: Arc::new(Mutex::new(vec![
            bot(
                "bot-a",
                "Ada",
                Some("Sales"),
                Some(&["lib-assigned", "own-a"]),
            ),
            bot("bot-b", "Bob", Some(" Ops "), None),
            bot(
                "bot-c",
                "Cleo",
                None,
                Some(&["lib-every", "lib-renamed-src"]),
            ),
            bot("bot-d", "Dee", Some("Design"), None),
            bot("bot-e", "Eve", None, Some(&[])),
        ])),
    };
    let app = BotSkills::new(data.clone(), source.clone()).router();
    let mut failures = Vec::new();
    for (index, step) in golden["steps"].as_array().unwrap().iter().enumerate() {
        let method = step["method"].as_str().unwrap();
        if method == "OFF" {
            source.library.store(false, Ordering::SeqCst);
            continue;
        }
        let path = step["path"].as_str().unwrap();
        if method == "UNLINK" {
            fs::remove_file(data.join(path)).unwrap();
            continue;
        }
        let label = format!("#{index} {method} {path}");
        let body = match &step["body"] {
            Value::Null => Body::empty(),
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
        if step["answer"] == json!({ "error": "passed on" }) {
            if status != 404 || !bytes.is_empty() {
                failures.push(format!(
                    "{label}: Node passed it on, Rust answered {status}"
                ));
            }
            continue;
        }
        let answer: Value =
            serde_json::from_str(&mask(&data, &home, &String::from_utf8_lossy(&bytes))).unwrap();
        let in_order = |value: &Value| serde_json::to_string_pretty(value).unwrap();
        if status != step["status"].as_u64().unwrap() as u16
            || in_order(&answer) != in_order(&step["answer"])
        {
            failures.push(format!(
                "{label}\n  node {} {}\n  rust {status} {}",
                step["status"],
                in_order(&step["answer"]),
                in_order(&answer)
            ));
        }
        if let Some(expected) = step.get("tree").filter(|tree| !tree.is_null()) {
            let observed = tree(&data, &home);
            if in_order(&json!(observed)) != in_order(expected) {
                let left: Vec<&Value> = expected
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|entry| !observed.contains(entry))
                    .collect();
                let right: Vec<&Value> = observed
                    .iter()
                    .filter(|entry| !expected.as_array().unwrap().contains(entry))
                    .collect();
                failures.push(format!(
                    "{label}: files differ\n  only node {left:#?}\n  only rust {right:#?}"
                ));
            }
        }
        if let Some(expected) = step.get("bots").filter(|bots| !bots.is_null()) {
            let observed: Vec<Value> = source
                .bots
                .lock()
                .unwrap()
                .iter()
                .map(|bot| json!({ "id": bot.id, "assignedSkills": bot.assigned_skills }))
                .collect();
            if &json!(observed) != expected {
                failures.push(format!(
                    "{label}: assignments differ\n  node {expected}\n  rust {}",
                    json!(observed)
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} steps differ:\n{}",
        failures.len(),
        golden["steps"].as_array().unwrap().len(),
        failures.join("\n\n")
    );
}
