//! memory_update from a bot's turn against pinned Node's recorded answers (`verification/memory-update-oracle.mjs`).
#![cfg(unix)]

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use omb_backend::harness_mcp::{Harness, Kind, MemorySource, router};
use omb_backend::memory::MemoryFiles;
use serde_json::{Value, json};
use tower::ServiceExt;

const GOLDEN: &str = include_str!(
    "../../../verification/baselines/2026-12-24-e4-skills-memory/memory-update-node.json"
);
const BOT: &str = "bot-u";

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
    fn thread_scoped(&self, _bot_id: &str, thread_id: &str) -> bool {
        thread_id == "t-side"
    }
    fn owners_own_ask(&self, _bot_id: &str, _thread_id: &str) -> Option<bool> {
        Some(false)
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    harness: Arc<Harness>,
    app: Router,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let files = Arc::new(MemoryFiles::new(root.clone()));
    let harness =
        Arc::new(Harness::new(|id| id == BOT || id == "bot-off").with_memory(Memory(files)));
    let app = router(harness.clone());
    Fixture {
        _dir: dir,
        root,
        harness,
        app,
    }
}

impl Fixture {
    async fn update(&self, bot: &str, thread: &str, body: &Value) -> (u16, Value) {
        let generation = self.harness.capabilities.begin_turn(thread);
        let token = self
            .harness
            .capabilities
            .mint(bot, thread, &generation, Kind::Agents)
            .unwrap();
        let request = Request::builder()
            .method("POST")
            .uri("/api/internal/memory")
            .header("authorization", format!("Bearer {token}"))
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status().as_u16();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    fn read(&self, path: &str) -> Value {
        json!(fs::read_to_string(self.root.join("workspaces").join(BOT).join(path)).ok())
    }
}

/// The day of the save, which differs between the recording and this run.
fn dated(value: &Value, today: &str) -> Value {
    serde_json::from_str(&value.to_string().replace(today, "<today>")).unwrap()
}

#[tokio::test]
async fn every_memory_update_matches_pinned_node() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    let node_today = golden["today"].as_str().unwrap();
    let today = jiff::tz::TimeZone::system()
        .to_datetime(jiff::Timestamp::now())
        .strftime("%Y-%m-%d")
        .to_string();
    let at = fixture();
    let mut different = Vec::new();
    for case in golden["outcomes"].as_array().unwrap() {
        let step = case["step"].as_array().unwrap();
        let thread = step[0].as_str().unwrap();
        if thread == "RAW" {
            let path = at
                .root
                .join("workspaces")
                .join(BOT)
                .join(step[1].as_str().unwrap());
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, step[2].as_str().unwrap()).unwrap();
            continue;
        }
        let bot = if thread == "t-off" { "bot-off" } else { BOT };
        let (status, answer) = at.update(bot, thread, &step[1]).await;
        let observed = json!({
            "status": status, "answer": answer,
            "files": {
                "index": at.read("MEMORY.md"), "archive": at.read("memory/archive.md"),
                "thread": at.read("memory/threads/t-side.md"), "people": at.read("memory/people.md"),
            },
        });
        let expected =
            json!({ "status": case["status"], "answer": case["answer"], "files": case["files"] });
        let (observed, expected) = (dated(&observed, &today), dated(&expected, node_today));
        if observed != expected {
            different.push(format!(
                "{}\n  rust {observed}\n  node {expected}",
                case["label"]
            ));
        }
    }
    assert!(different.is_empty(), "{}", different.join("\n"));
    let learned = fs::read_to_string(at.root.join("profile-learned.json")).unwrap();
    assert_eq!(learned, golden["learned"].as_str().unwrap());
}
