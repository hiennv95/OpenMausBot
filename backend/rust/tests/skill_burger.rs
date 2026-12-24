//! Skill Burger runs against pinned Node: `verification/skill-burger-oracle.mjs` drove POST
//! /api/internal/skill-burgers/run and /resume through Node's own route handler with the same burgers and fake
//! executors. Each step's answer, step rows, executor calls and run folder must match it exactly.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use omb_backend::data::js_len;
use omb_backend::skill_burger::runner::{Exec, ShellInput, StepExecutors, Stop};
use omb_backend::skill_burger::runs::{BurgerTurn, SkillBurgerRuns};
use regex::Regex;
use serde_json::{Map, Value, json};

const GOLDEN: &str = include_str!(
    "../../../verification/baselines/2026-12-24-e4-skills-memory/skill-burger-node.json"
);

#[derive(Default)]
struct Fake {
    calls: Mutex<Vec<Value>>,
    flaky: AtomicUsize,
}

impl Fake {
    fn log(&self, call: Value) {
        self.calls.lock().unwrap().push(call);
    }
}

impl StepExecutors for Fake {
    fn shell(&self, input: ShellInput, stop: &Stop) -> Exec {
        self.log(json!({ "kind": "shell", "command": input.command, "cwd": input.cwd, "env": input.env, "stdin": input.stdin, "where": input.place, "tool": input.tool, "maxBytes": input.max_bytes }));
        match input.command.as_str() {
            "json" => Exec::Ok(json!(" {\"n\":5,\"items\":[{\"id\":\"a1\"}]} ")),
            "env" => Exec::Ok(json!(Value::Object(input.env).to_string())),
            "stdin" => Exec::Ok(json!(input.stdin.unwrap_or_default())),
            "big" => Exec::Failed {
                error: "the output passed 512 KB".into(),
                too_large: true,
            },
            "flaky" if self.flaky.fetch_add(1, Ordering::SeqCst) == 0 => {
                Exec::failed("the disk was busy")
            }
            "hang" => {
                while !stop.stopped() {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Exec::failed("stopped")
            }
            command => Exec::Ok(json!(format!("ran {command}"))),
        }
    }

    fn app(
        &self,
        app: &str,
        tool: &str,
        args: &Value,
        account: Option<&str>,
        _stop: &Stop,
        max_bytes: usize,
    ) -> Exec {
        self.log(json!({ "kind": "app", "app": app, "tool": tool, "args": args, "account": account, "maxBytes": max_bytes }));
        Exec::Ok(json!({ "app": app, "tool": tool, "args": args }))
    }

    fn browser(&self, url: &str, place: &str, _stop: &Stop) -> Exec {
        self.log(json!({ "kind": "browser", "url": url, "where": place }));
        Exec::Ok(json!({ "url": url, "where": place }))
    }

    fn file(&self, path: &str, content: &str, _stop: &Stop) -> Exec {
        self.log(json!({ "kind": "file", "path": path, "content": content }));
        Exec::Ok(json!({ "path": path, "bytes": js_len(content) }))
    }

    fn connected(&self) -> Option<Vec<String>> {
        Some(vec!["gmail".into(), "My-CRM_tool".into()])
    }
}

struct Turn {
    bot: String,
    thread: String,
    exec: Arc<Fake>,
    events: Arc<Mutex<Vec<Value>>>,
}

impl BurgerTurn for Turn {
    fn bot_id(&self) -> String {
        self.bot.clone()
    }

    fn thread_id(&self) -> String {
        self.thread.clone()
    }

    fn executors(&self) -> Arc<dyn StepExecutors> {
        self.exec.clone()
    }

    fn publish(&self, event: Value) {
        self.events.lock().unwrap().push(event);
    }

    fn may_edit_burgers(&self) -> bool {
        true
    }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

fn tree(dir: &Path) -> Value {
    let Ok(entries) = fs::read_dir(dir) else {
        return json!({});
    };
    let mut names: Vec<String> = entries
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    Value::Object(
        names
            .into_iter()
            .map(|name| {
                (
                    name.clone(),
                    serde_json::from_slice(&fs::read(dir.join(&name)).unwrap()).unwrap(),
                )
            })
            .collect(),
    )
}

struct Masker(Vec<String>);

impl Masker {
    fn text(&mut self, text: &str) -> String {
        static UUID: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}").unwrap()
        });
        UUID.replace_all(text, |found: &regex::Captures| {
            let id = found[0].to_owned();
            let at = self
                .0
                .iter()
                .position(|seen| *seen == id)
                .unwrap_or_else(|| {
                    self.0.push(id);
                    self.0.len() - 1
                });
            format!("<RUN{}>", at + 1)
        })
        .into_owned()
    }

    fn value(&mut self, value: &Value, key: Option<&str>) -> Value {
        match value {
            Value::Number(_) if matches!(key, Some("createdAt" | "at" | "startedAt")) => json!(0),
            Value::String(text) => json!(self.text(text)),
            Value::Array(items) => {
                Value::Array(items.iter().map(|item| self.value(item, None)).collect())
            }
            Value::Object(object) => Value::Object(
                object
                    .iter()
                    .map(|(name, item)| {
                        let name_masked = self.text(name);
                        (name_masked, self.value(item, Some(name)))
                    })
                    .collect(),
            ),
            other => other.clone(),
        }
    }
}

/// A run folder by file name: the files of random run ids sort by their masked names.
fn by_name(tree: &Value) -> Value {
    let mut entries: Vec<(String, Value)> = tree.as_object().unwrap().clone().into_iter().collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    Value::Object(entries.into_iter().collect())
}

fn write_index(root: &Path, index: &Map<String, Value>) {
    fs::write(
        root.join("index.json"),
        format!("{}\n", serde_json::to_string_pretty(index).unwrap()),
    )
    .unwrap();
}

#[test]
fn skill_burger_runs_match_pinned_node() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    let data = tempfile::tempdir().unwrap();
    let data_dir: PathBuf = data.path().to_path_buf();
    let root = data_dir.join("skills-library");
    let index_text = golden["library"]["index"].as_str().unwrap();
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("index.json"), index_text).unwrap();
    let mut index: Map<String, Value> = serde_json::from_str(index_text).unwrap();
    let files = golden["library"]["files"].as_object().unwrap();
    for (name, text) in files {
        fs::create_dir_all(root.join("skills").join(name)).unwrap();
        fs::write(
            root.join("skills").join(name).join("workflow.json"),
            text.as_str().unwrap(),
        )
        .unwrap();
    }
    let runs = SkillBurgerRuns::new(data_dir.clone(), now);
    let exec = Arc::new(Fake::default());
    let events = Arc::new(Mutex::new(Vec::new()));
    let run_dir = data_dir.join("skill-burger-runs");
    let mut answers: Vec<Value> = Vec::new();
    let mut steps: Vec<Value> = Vec::new();
    let expected_steps = golden["steps"].as_array().unwrap();
    for expected in expected_steps {
        let op = &expected["op"];
        exec.calls.lock().unwrap().clear();
        events.lock().unwrap().clear();
        let run_of = |from: &Value| -> String {
            answers[from.as_u64().unwrap() as usize]["body"]["run"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let mut answer = Value::Null;
        match op["op"].as_str().unwrap() {
            kind @ ("run" | "resume") => {
                let turn = Turn {
                    bot: op["bot"].as_str().unwrap().into(),
                    thread: op["thread"].as_str().unwrap().into(),
                    exec: exec.clone(),
                    events: events.clone(),
                };
                let mut body = op["body"].clone();
                if let Some(from) = op.get("from") {
                    body["run"] = json!(run_of(from));
                }
                let (status, out) = if kind == "run" {
                    runs.run(&turn, &body, Stop::default())
                } else {
                    runs.resume(&turn, &body, Stop::default())
                };
                answer = json!({ "status": status, "body": out });
            }
            "age" => {
                let file = run_dir.join(format!("{}.json", run_of(&op["from"])));
                let mut state: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
                state["createdAt"] = json!(now() - op["ms"].as_i64().unwrap());
                fs::write(&file, state.to_string()).unwrap();
            }
            "break" => fs::write(
                root.join("skills")
                    .join(op["name"].as_str().unwrap())
                    .join("workflow.json"),
                "{ not json",
            )
            .unwrap(),
            "fix" => {
                let name = op["name"].as_str().unwrap();
                fs::write(
                    root.join("skills").join(name).join("workflow.json"),
                    files[name].as_str().unwrap(),
                )
                .unwrap();
            }
            "unlist" => {
                index.shift_remove(op["name"].as_str().unwrap());
                write_index(&root, &index);
            }
            "history" => {
                let bots: Option<Vec<String>> = op.get("bots").map(|bots| {
                    bots.as_array()
                        .unwrap()
                        .iter()
                        .map(|bot| bot.as_str().unwrap().to_owned())
                        .collect()
                });
                answer = json!({ "status": 200, "body": runs.history().list(op["name"].as_str().unwrap(), bots.as_deref()) });
            }
            "age-history" => {
                let file = run_dir.join("history.json");
                let mut ledger: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
                let run = run_of(&op["from"]);
                for one in ledger[op["name"].as_str().unwrap()].as_array_mut().unwrap() {
                    if one["run"] == run.as_str() {
                        one["at"] = json!(now() - op["ms"].as_i64().unwrap());
                    }
                }
                fs::write(&file, ledger.to_string()).unwrap();
            }
            other => panic!("unknown op {other}"),
        }
        answers.push(if answer.is_null() {
            json!({ "status": 0, "body": {} })
        } else {
            answer.clone()
        });
        let mut step = Map::new();
        step.insert("op".into(), op.clone());
        step.insert("answer".into(), answer);
        step.insert(
            "events".into(),
            Value::Array(events.lock().unwrap().clone()),
        );
        step.insert(
            "calls".into(),
            Value::Array(exec.calls.lock().unwrap().clone()),
        );
        step.insert("tree".into(), tree(&run_dir));
        steps.push(Value::Object(step));
    }
    let mut masker = Masker(Vec::new());
    let ours = json!({ "steps": steps.iter().map(|step| {
        let mut rest = step.as_object().unwrap().clone();
        let op = rest.shift_remove("op").unwrap();
        let mut masked = Map::from_iter([("op".to_owned(), op)]);
        masked.extend(masker.value(&Value::Object(rest), None).as_object().unwrap().clone());
        Value::Object(masked)
    }).collect::<Vec<_>>() });
    for (index, (ours, theirs)) in ours["steps"]
        .as_array()
        .unwrap()
        .iter()
        .zip(expected_steps)
        .enumerate()
    {
        for part in ["answer", "events", "calls", "tree"] {
            let (ours, theirs) = if part == "tree" {
                (by_name(&ours[part]), by_name(&theirs[part]))
            } else {
                (ours[part].clone(), theirs[part].clone())
            };
            let (ours, theirs) = (
                serde_json::to_string_pretty(&ours).unwrap(),
                serde_json::to_string_pretty(&theirs).unwrap(),
            );
            if ours != theirs
                && let Ok(dump) = std::env::var("BURGER_DUMP")
            {
                fs::write(format!("{dump}/ours.json"), &ours).unwrap();
                fs::write(format!("{dump}/theirs.json"), &theirs).unwrap();
            }
            assert_eq!(
                ours, theirs,
                "step {index} ({}) {part}",
                expected_steps[index]["op"]
            );
        }
    }
    assert_eq!(
        ours["steps"].as_array().unwrap().len(),
        expected_steps.len()
    );
}
