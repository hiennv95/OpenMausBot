//! `GET /api/internal/skills` (skills_list) against pinned Node's answers (`verification/skills-list-oracle.mjs`), and
//! who may call it.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use axum::body::{Body, to_bytes};
use axum::http::Request;
use omb_backend::harness_mcp::{Capability, Harness, Kind, SkillToolSource, router};
use omb_backend::skills::bot::{BotSkills, SkillBot, SkillsSource, TaskPlace};
use omb_backend::skills::native::Engine;
use serde_json::Value;
use tower::ServiceExt;

const GOLDEN: &str = include_str!(
    "../../../verification/baselines/2026-12-24-e4-skills-memory/skills-list-node.json"
);

struct Store;

impl SkillsSource for Store {
    fn bot(&self, id: &str) -> Option<SkillBot> {
        let name = match id {
            "bot-a" => "Ada",
            "bot-z" => "Zed",
            _ => return None,
        };
        Some(SkillBot {
            id: id.into(),
            thread_id: format!("t-{id}"),
            name: name.into(),
            instance_id: "none".into(),
            ..SkillBot::default()
        })
    }
    fn task(&self, _bot: &str, _thread: &str) -> Option<TaskPlace> {
        None
    }
    fn engine(&self, _instance: &str) -> Option<Engine> {
        None
    }
    fn claude_user_skills(&self) -> bool {
        false
    }
    fn skills_library(&self) -> bool {
        false
    }
    fn device_ids(&self, _bot: &SkillBot) -> Vec<String> {
        Vec::new()
    }
    fn section_context(&self, _section: &str) -> Option<String> {
        None
    }
    fn home(&self) -> PathBuf {
        PathBuf::from("/nonexistent-home")
    }
    fn env(&self, _key: &str) -> Option<String> {
        None
    }
}

/// 0: allowed; 1: Settings off; 2: turn without the right; 3: a room's follow-up; 4: a room's hand-off; 5: MCP servers.
struct Tools {
    skills: BotSkills,
    mode: Arc<AtomicU8>,
}

impl SkillToolSource for Tools {
    fn skills(&self) -> &BotSkills {
        &self.skills
    }
    fn authoring_enabled(&self) -> bool {
        self.mode.load(Ordering::SeqCst) != 1
    }
    fn turn_writes_skills(&self, _capability: &Capability) -> bool {
        !matches!(self.mode.load(Ordering::SeqCst), 2..=4)
    }
    fn room_turn(&self, _capability: &Capability) -> Option<bool> {
        match self.mode.load(Ordering::SeqCst) {
            3 => Some(false),
            4 => Some(true),
            _ => None,
        }
    }
    fn owns_thread(&self, bot_id: &str, thread_id: &str) -> bool {
        thread_id == format!("t-{bot_id}")
    }
    fn has_mcp_servers(&self, _bot_id: &str) -> bool {
        self.mode.load(Ordering::SeqCst) == 5
    }
}

#[tokio::test]
async fn skills_list_answers_and_refuses_as_pinned_node_does() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().canonicalize().unwrap();
    let mut modes = Vec::new();
    for entry in golden["fixture"].as_array().unwrap() {
        let path = PathBuf::from(
            entry["path"]
                .as_str()
                .unwrap()
                .replace("<DATA>", &data.to_string_lossy()),
        );
        match entry["kind"].as_str().unwrap() {
            "dir" => fs::create_dir_all(&path).unwrap(),
            "link" => std::os::unix::fs::symlink(
                entry["target"]
                    .as_str()
                    .unwrap()
                    .replace("<DATA>", &data.to_string_lossy()),
                &path,
            )
            .unwrap(),
            _ => {
                fs::write(
                    &path,
                    entry["text"]
                        .as_str()
                        .unwrap()
                        .replace("<DATA>", &data.to_string_lossy()),
                )
                .unwrap();
                modes.push((path, entry["mode"].as_u64().unwrap() as u32));
            }
        }
    }
    for (path, mode) in modes {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }
    let mode = Arc::new(AtomicU8::new(0));
    let harness = Arc::new(
        Harness::new(|bot| bot == "bot-a" || bot == "bot-z").with_skills(Tools {
            skills: BotSkills::new(data.clone(), Store),
            mode: mode.clone(),
        }),
    );
    let app = router(harness.clone());
    let shown = data.to_string_lossy().into_owned();
    let call = |bot: &'static str, thread: &'static str, query: &'static str| {
        let (app, harness, shown) = (app.clone(), harness.clone(), shown.clone());
        async move {
            let generation = harness.capabilities.begin_turn(thread);
            let token = harness
                .capabilities
                .mint(bot, thread, &generation, Kind::Agents)
                .unwrap();
            let uri = format!("/api/internal/skills?fromBotId={bot}&fromThreadId={thread}{query}");
            let request = Request::builder()
                .uri(uri)
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap();
            let response = app.oneshot(request).await.unwrap();
            let status = response.status().as_u16();
            let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
            (
                status,
                String::from_utf8_lossy(&bytes).replace(&shown, "<DATA>"),
            )
        }
    };
    let text = |value: &Value| serde_json::to_string(value).unwrap();
    for (bot, query, key) in [
        ("bot-a", "", "a"),
        ("bot-a", "&query=invoices", "aSearch"),
        ("bot-z", "", "z"),
    ] {
        let thread = if bot == "bot-a" { "t-bot-a" } else { "t-bot-z" };
        let (status, body) = call(bot, thread, query).await;
        assert_eq!(status, 200, "{key}: {body}");
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(text(&body), text(&golden["answers"][key]), "{key}");
    }
    let refusal = |key: &str| serde_json::json!({ "error": golden["refusals"][key] }).to_string();
    for (setting, key) in [(1, "off"), (2, "turn"), (3, "followUp"), (4, "handoff")] {
        mode.store(setting, Ordering::SeqCst);
        assert_eq!(
            call("bot-a", "t-bot-a", "").await,
            (403, refusal(key)),
            "{key}"
        );
    }
    mode.store(0, Ordering::SeqCst);
    assert_eq!(
        call("bot-a", "t-elsewhere", "").await,
        (403, refusal("foreign"))
    );
    mode.store(5, Ordering::SeqCst);
    assert_eq!(
        call("bot-a", "t-bot-a", "").await.0,
        200,
        "a plain listing asks no MCP server"
    );
    assert_eq!(call("bot-a", "t-bot-a", "&query=invoices").await.0, 501);
}
