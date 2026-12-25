//! Each bot's memory files, journal, Undo and `memory_log` against pinned Node's recorded answers
//! (`verification/memory-oracle.mjs`).
#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, UNIX_EPOCH};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use omb_backend::harness_mcp::{Harness, Kind, MemorySource, router as harness_router};
use omb_backend::memory::routes::MemoryRoutes;
use omb_backend::memory::{MemoryFiles, MemoryJournal};
use regex::Regex;
use serde_json::{Value, json};
use tower::ServiceExt;

const GOLDEN: &str =
    include_str!("../../../verification/baselines/2026-12-24-e4-skills-memory/memory-node.json");

struct Memory(Arc<MemoryFiles>);

impl MemorySource for Memory {
    fn files(&self) -> &MemoryFiles {
        &self.0
    }
    fn memory_enabled(&self, bot_id: &str) -> bool {
        bot_id != "bot-off"
    }
    fn outside_driven(&self, _thread_id: &str) -> bool {
        false
    }
    fn room_can_feed(&self, _bot_id: &str, _thread_id: &str) -> bool {
        true
    }
    fn source_label(&self, _bot_id: &str, _thread_id: &str) -> String {
        "a test".into()
    }
    fn thread_scoped(&self, _bot_id: &str, _thread_id: &str) -> bool {
        false
    }
    fn owners_own_ask(&self, _bot_id: &str, _thread_id: &str) -> Option<bool> {
        Some(false)
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    app: Router,
    harness: Arc<Harness>,
    internal: Router,
    journal: Arc<MemoryJournal>,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let files = Arc::new(MemoryFiles::new(root.clone()));
    let journal = Arc::new(MemoryJournal::new(files.clone()));
    let bots = ["bot-a", "bot-b", "bot-c", "bot-off"];
    let app = MemoryRoutes::new(journal.clone(), move |id| bots.contains(&id))
        .with_task_titles(|_, thread| (thread == "t1").then(|| "Launch".to_owned()))
        .with_thread_notes(|bot, thread| bot == "bot-a" && thread == "t1", |_, _| false)
        .router();
    let harness = Arc::new(Harness::new(move |id| bots.contains(&id)).with_memory(Memory(files)));
    let internal = harness_router(harness.clone());
    Fixture {
        _dir: dir,
        root,
        app,
        harness,
        internal,
        journal,
    }
}

async fn send(
    app: &Router,
    method: &str,
    path: &str,
    body: Option<String>,
    token: Option<&str>,
) -> (u16, Value) {
    let mut request = Request::builder().method(method).uri(path);
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let request = request
        .body(body.map_or_else(Body::empty, Body::from))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

impl Fixture {
    async fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Value {
        let (status, answer) =
            send(&self.app, method, path, body.map(Value::to_string), None).await;
        json!({ "status": status, "answer": answer })
    }

    async fn pick(&self, bot: &str, which: &Value) -> Value {
        let journal = self
            .call(
                "GET",
                &format!("/api/bots/{bot}/memory/journal?limit=200"),
                None,
            )
            .await;
        let rows = journal["answer"]["entries"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if let Some(index) = which.as_u64() {
            return rows[index as usize].clone();
        }
        let again = which["again"] == true;
        rows.into_iter()
            .filter(|row| {
                row["path"] == which["path"]
                    && row["kind"] == which["kind"]
                    && (again || row["via"] != "revert")
            })
            .nth(which["nth"].as_u64().unwrap_or(0) as usize)
            .unwrap_or_default()
    }

    async fn log(&self, bot: &str, body: &Value) -> Value {
        let generation = self.harness.capabilities.begin_turn("t-log");
        let token = self
            .harness
            .capabilities
            .mint(bot, "t-log", &generation, Kind::Agents)
            .unwrap();
        let (status, answer) = send(
            &self.internal,
            "POST",
            "/api/internal/memory/log",
            Some(body.to_string()),
            Some(&token),
        )
        .await;
        let mut outcome = json!({ "status": status, "answer": answer });
        if answer["ok"] == true {
            let file = self
                .workspaces()
                .join(bot)
                .join(answer["file"].as_str().unwrap());
            outcome["file"] = json!(fs::read_to_string(file).unwrap());
        }
        outcome
    }

    fn workspaces(&self) -> PathBuf {
        self.root.join("workspaces")
    }

    fn mask(&self, value: &Value) -> Value {
        let root = self.root.to_string_lossy().into_owned();
        serde_json::from_str(&value.to_string().replace(&root, "<root>")).unwrap()
    }
}

/// Masks change ids, times and today's date: they differ on every run.
fn normalized(value: &Value) -> Value {
    static ID: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new("[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}").unwrap()
    });
    static DAY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d{4}-\d{2}-\d{2}").unwrap());
    static CLOCK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"- \d{2}:\d{2} · ").unwrap());
    match value {
        Value::Object(fields) => fields
            .iter()
            .map(|(key, value)| {
                let value = match key.as_str() {
                    "id" | "at" | "modifiedAt" => json!("<masked>"),
                    _ => normalized(value),
                };
                (key.clone(), value)
            })
            .collect(),
        Value::Array(items) => items.iter().map(normalized).collect(),
        Value::String(text) => {
            let text = ID.replace_all(text, "<id>");
            let text = DAY.replace_all(&text, "<day>");
            json!(CLOCK.replace_all(&text, "- <hh:mm> · "))
        }
        other => other.clone(),
    }
}

fn set_modified(path: &Path, ms: u64) {
    let file = fs::OpenOptions::new().append(true).open(path).unwrap();
    file.set_modified(UNIX_EPOCH + Duration::from_millis(ms))
        .unwrap();
}

#[tokio::test]
async fn every_memory_answer_matches_pinned_node() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    let at = fixture();
    let mut different = Vec::new();
    for case in golden["outcomes"].as_array().unwrap() {
        let step = case["step"].as_array().unwrap();
        let kind = step[0].as_str().unwrap();
        let text = |index: usize| step[index].as_str().unwrap().to_owned();
        let observed = match kind {
            "REVERT" => {
                let row = at.pick(&text(1), &step[2]).await;
                let mut outcome = at
                    .call(
                        "POST",
                        &format!(
                            "/api/bots/{}/memory/journal/{}/revert",
                            text(1),
                            row["id"].as_str().unwrap()
                        ),
                        None,
                    )
                    .await;
                outcome["picked"] =
                    json!({ "path": row["path"], "kind": row["kind"], "via": row["via"] });
                outcome
            }
            "LINK" => {
                fs::create_dir_all(at.workspaces().join(text(1)).join("memory")).unwrap();
                std::os::unix::fs::symlink(
                    at.workspaces().join(text(3)).join(text(4)),
                    at.workspaces().join(text(1)).join(text(2)),
                )
                .unwrap();
                json!({ "done": true })
            }
            "LINKDIR" => {
                fs::create_dir_all(at.workspaces().join(text(1))).unwrap();
                std::os::unix::fs::symlink(
                    at.workspaces().join(text(2)).join("memory"),
                    at.workspaces().join(text(1)).join("memory"),
                )
                .unwrap();
                json!({ "done": true })
            }
            "LOG" => at.log(&text(1), &step[2]).await,
            "RAW" => {
                fs::write(at.workspaces().join(text(1)).join(text(2)), text(3)).unwrap();
                json!({ "done": true })
            }
            "TOUCH" => {
                for pair in step[2].as_array().unwrap() {
                    set_modified(
                        &at.workspaces()
                            .join(text(1))
                            .join(pair[0].as_str().unwrap()),
                        pair[1].as_u64().unwrap(),
                    );
                }
                json!({ "done": true })
            }
            method => {
                let path = text(1);
                if case["answer"] == json!({ "error": "passed on" }) {
                    let (status, _) = send(&at.app, method, &path, None, None).await;
                    assert_eq!(status, 404, "{} is not a memory route", case["label"]);
                    continue;
                }
                at.call(method, &path, step.get(2)).await
            }
        };
        let mut expected = json!({});
        for key in ["status", "answer", "picked", "file", "done"] {
            if let Some(value) = case.get(key) {
                expected[key] = value.clone();
            }
        }
        let observed = normalized(&at.mask(&observed));
        let expected = normalized(&expected);
        if observed != expected {
            different.push(format!(
                "{}\n  rust {observed}\n  node {expected}",
                case["label"]
            ));
        }
    }
    assert!(different.is_empty(), "{}", different.join("\n"));

    for bot in ["bot-a", "bot-b"] {
        let rows: Vec<Value> = fs::read_to_string(at.journal.file(bot))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(
            normalized(&at.mask(&json!(rows))),
            normalized(&golden["journal"][bot]),
            "{bot}'s journal"
        );
    }
    for (path, text) in golden["files"].as_object().unwrap() {
        let on_disk = fs::read_to_string(at.workspaces().join("bot-a").join(path)).ok();
        assert_eq!(json!(on_disk), *text, "{path}");
    }
}

#[tokio::test]
async fn one_bot_never_reads_or_undoes_another_bots_memory() {
    let at = fixture();
    let put = json!({ "path": "memory/secret.md", "text": "- only for bot-a\n" });
    at.call("PUT", "/api/bots/bot-a/memory/file", Some(&put))
        .await;
    let other = at
        .call(
            "GET",
            "/api/bots/bot-b/memory/file?path=memory/secret.md",
            None,
        )
        .await;
    assert_eq!(other["answer"]["exists"], false);
    let row = at.pick("bot-a", &json!(0)).await;
    let undone = at
        .call(
            "POST",
            &format!(
                "/api/bots/bot-b/memory/journal/{}/revert",
                row["id"].as_str().unwrap()
            ),
            None,
        )
        .await;
    assert_eq!(undone["status"], 404);
    let mine = at
        .call(
            "GET",
            "/api/bots/bot-a/memory/file?path=memory/secret.md",
            None,
        )
        .await;
    assert_eq!(mine["answer"]["text"], "- only for bot-a\n");
}
