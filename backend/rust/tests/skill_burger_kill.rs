//! A Skill Burger run survives its process being killed with SIGKILL: a pause written before the kill resumes once in a
//! new process, a run killed mid-step is never replayed (its pause was taken before the step ran), and saves cut off
//! at any moment leave only whole files.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use omb_backend::skill_burger::runner::{Exec, ShellInput, StepExecutors, Stop};
use omb_backend::skill_burger::runs::{BurgerTurn, SkillBurgerRuns};
use omb_backend::skill_burger::state::RunStates;
use serde_json::{Value, json};

struct Exec2 {
    /// Where a hanging step notes that it started; None answers it at once.
    hang_marker: Option<PathBuf>,
}

impl StepExecutors for Exec2 {
    fn shell(&self, input: ShellInput, _stop: &Stop) -> Exec {
        if input.command == "hang"
            && let Some(marker) = &self.hang_marker
        {
            fs::write(marker, "started").unwrap();
            loop {
                std::thread::sleep(Duration::from_secs(60));
            }
        }
        Exec::Ok(json!(format!("ran {}", input.command)))
    }

    fn app(&self, _: &str, _: &str, _: &Value, _: Option<&str>, _: &Stop, _: usize) -> Exec {
        Exec::failed("no apps here")
    }

    fn browser(&self, _: &str, _: &str, _: &Stop) -> Exec {
        Exec::failed("no browser here")
    }

    fn file(&self, _: &str, _: &str, _: &Stop) -> Exec {
        Exec::failed("no files here")
    }
}

struct Turn(Arc<Exec2>, Mutex<Vec<Value>>);

impl BurgerTurn for Turn {
    fn bot_id(&self) -> String {
        "bot-a".into()
    }

    fn thread_id(&self) -> String {
        "t-a".into()
    }

    fn executors(&self) -> Arc<dyn StepExecutors> {
        self.0.clone()
    }

    fn publish(&self, event: Value) {
        self.1.lock().unwrap().push(event);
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

fn library(data: &Path) {
    let root = data.join("skills-library");
    let workflow = json!({
        "version": 1, "summary": "Pauses, then waits a long time", "args": {},
        "steps": [
            { "id": "a", "label": "First", "kind": "shell", "run": "plain" },
            { "id": "b", "label": "Ask", "kind": "ai", "deterministic": false, "prompt": "Say hi." },
            { "id": "c", "label": "Long", "kind": "shell", "run": "hang", "timeoutMs": 600000 },
            { "id": "d", "label": "Last", "kind": "shell", "run": "plain" },
        ],
    });
    fs::create_dir_all(root.join("skills/kill-burger")).unwrap();
    fs::write(
        root.join("skills/kill-burger/workflow.json"),
        workflow.to_string(),
    )
    .unwrap();
    let entry = json!({ "name": "kill-burger", "description": "d", "source": "skill-burger:bot-a", "sha256": "a".repeat(64), "importedAt": "2026-12-01T00:00:00.000Z", "reviewState": "approved", "everyBot": true, "tags": ["workflow"], "warnings": [], "skippedFiles": [] });
    fs::write(
        root.join("index.json"),
        json!({ "kill-burger": entry }).to_string(),
    )
    .unwrap();
}

fn turn(hang_marker: Option<PathBuf>) -> Turn {
    Turn(Arc::new(Exec2 { hang_marker }), Mutex::new(Vec::new()))
}

/// The child side: runs only when the parent test starts this binary with BURGER_CHILD set.
#[test]
fn child_process() {
    let Ok(phase) = std::env::var("BURGER_CHILD") else {
        return;
    };
    let data = PathBuf::from(std::env::var("BURGER_DATA").unwrap());
    let runs = SkillBurgerRuns::new(data.clone(), now);
    match phase.as_str() {
        "pause" => {
            let (status, answer) = runs.run(
                &turn(None),
                &json!({ "name": "kill-burger" }),
                Stop::default(),
            );
            assert_eq!(status, 200);
            fs::write(data.join("run-id"), answer["run"].as_str().unwrap()).unwrap();
        }
        "resume" => {
            let run = fs::read_to_string(data.join("run-id")).unwrap();
            runs.resume(
                &turn(Some(data.join("hang-started"))),
                &json!({ "run": run, "response": "hi" }),
                Stop::default(),
            );
        }
        "hammer" => {
            let states = RunStates::new(data.join("skill-burger-runs"), now);
            for round in 0..u64::MAX {
                let state = json!({ "id": "11111111-1111-1111-1111-111111111111", "botId": "bot-a", "createdAt": now(), "round": round, "pad": "x".repeat(64 * 1024) });
                states.save(&state).unwrap();
                if round == 3 {
                    fs::write(data.join("hammering"), "yes").unwrap();
                }
            }
        }
        _ => unreachable!(),
    }
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

fn spawn(phase: &str, data: &Path) -> Child {
    Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "child_process",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("BURGER_CHILD", phase)
        .env("BURGER_DATA", data)
        .spawn()
        .unwrap()
}

fn wait_for(path: &Path) {
    let start = Instant::now();
    while !path.exists() {
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "{} never appeared",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// SIGKILL: no handler runs.
fn kill_9(mut child: Child) {
    child.kill().unwrap();
    let status = child.wait().unwrap();
    use std::os::unix::process::ExitStatusExt;
    assert_eq!(status.signal(), Some(9));
}

fn files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn a_run_killed_with_sigkill_resumes_once_and_never_replays_a_step() {
    let data = tempfile::tempdir().unwrap();
    let data = data.path().to_path_buf();
    library(&data);
    let runs_dir = data.join("skill-burger-runs");

    let child = spawn("pause", &data);
    wait_for(&data.join("run-id"));
    std::thread::sleep(Duration::from_millis(50));
    kill_9(child);
    let run = fs::read_to_string(data.join("run-id")).unwrap();
    assert_eq!(
        files(&runs_dir),
        vec![format!("{run}.json"), "history.json".into()]
    );
    let paused: Value =
        serde_json::from_slice(&fs::read(runs_dir.join(format!("{run}.json"))).unwrap()).unwrap();
    assert_eq!(paused["waiting"], json!({ "step": "b", "type": "ai_step" }));
    assert_eq!(
        paused["results"],
        json!({ "a": { "state": "done", "output": "ran plain" }, "b": { "state": "handed" } })
    );

    let child = spawn("resume", &data);
    wait_for(&data.join("hang-started"));
    kill_9(child);
    assert_eq!(
        files(&runs_dir),
        vec!["history.json".to_owned()],
        "the pause was taken before step c ran"
    );

    let runs = SkillBurgerRuns::new(data.clone(), now);
    let (status, answer) = runs.resume(
        &turn(None),
        &json!({ "run": run, "response": "hi" }),
        Stop::default(),
    );
    assert_eq!(
        status, 404,
        "a run killed mid-step is not replayed: {answer}"
    );
    let history = runs.history().list("kill-burger", None);
    assert_eq!(history.len(), 1);
    assert_eq!(history[0]["status"], "waiting");
    assert_eq!(
        history[0]["steps"],
        json!([{ "id": "a", "label": "First", "state": "done" }, { "id": "b", "label": "Ask", "state": "handed" }])
    );

    let (status, started) = runs.run(
        &turn(None),
        &json!({ "name": "kill-burger" }),
        Stop::default(),
    );
    assert_eq!(
        (status, started["status"].as_str()),
        (200, Some("needs_input"))
    );
    let (status, done) = runs.resume(
        &turn(None),
        &json!({ "run": started["run"], "response": "hi" }),
        Stop::default(),
    );
    assert_eq!(
        (status, done["status"].as_str(), done["output"].as_str()),
        (200, Some("ok"), Some("ran plain"))
    );
    let (status, _) = runs.resume(
        &turn(None),
        &json!({ "run": started["run"], "response": "again" }),
        Stop::default(),
    );
    assert_eq!(status, 404, "a pause resumes once");
}

#[test]
fn saves_cut_off_by_sigkill_leave_only_whole_files() {
    for _ in 0..5 {
        let data = tempfile::tempdir().unwrap();
        let data = data.path().to_path_buf();
        let child = spawn("hammer", &data);
        wait_for(&data.join("hammering"));
        std::thread::sleep(Duration::from_millis(37));
        kill_9(child);
        let runs_dir = data.join("skill-burger-runs");
        let saved: Value = serde_json::from_slice(
            &fs::read(runs_dir.join("11111111-1111-1111-1111-111111111111.json")).unwrap(),
        )
        .expect("the last whole save");
        assert!(saved["round"].as_u64().unwrap() >= 3);
        let states = RunStates::new(runs_dir, now);
        let taken = states
            .take("11111111-1111-1111-1111-111111111111", "bot-a")
            .expect("the save resumes");
        assert_eq!(taken["round"], saved["round"]);
        assert!(
            states
                .take("11111111-1111-1111-1111-111111111111", "bot-a")
                .is_none()
        );
    }
}

struct Burgers(SkillBurgerRuns);

impl omb_backend::harness_mcp::BurgerSource for Burgers {
    fn runs(&self) -> &SkillBurgerRuns {
        &self.0
    }

    fn turn(&self, capability: &omb_backend::harness_mcp::Capability) -> Arc<dyn BurgerTurn> {
        assert_eq!(
            (capability.bot_id.as_str(), capability.thread_id.as_str()),
            ("bot-a", "t-a")
        );
        Arc::new(turn(None))
    }
}

async fn post(
    app: &axum::Router,
    harness: &omb_backend::harness_mcp::Harness,
    path: &str,
    body: Value,
) -> (u16, Value) {
    use tower::ServiceExt;
    let generation = harness.capabilities.begin_turn("t-a");
    let token = harness
        .capabilities
        .mint(
            "bot-a",
            "t-a",
            &generation,
            omb_backend::harness_mcp::Kind::Agents,
        )
        .unwrap();
    let request = axum::http::Request::builder()
        .method("POST")
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn run_workflow_routes_run_and_resume_a_burger() {
    let data = tempfile::tempdir().unwrap();
    let data = data.path().to_path_buf();
    library(&data);
    let bare = Arc::new(omb_backend::harness_mcp::Harness::new(|bot| bot == "bot-a"));
    let (status, said) = post(
        &omb_backend::harness_mcp::router(bare.clone()),
        &bare,
        "/api/internal/skill-burgers/run",
        json!({ "name": "kill-burger" }),
    )
    .await;
    assert_eq!(
        (status, said["error"].as_str()),
        (
            501,
            Some("not ported to the Rust backend: POST /api/internal/skill-burgers/run")
        )
    );

    let harness = Arc::new(
        omb_backend::harness_mcp::Harness::new(|bot| bot == "bot-a")
            .with_burgers(Burgers(SkillBurgerRuns::new(data.clone(), now))),
    );
    let app = omb_backend::harness_mcp::router(harness.clone());
    let (status, started) = post(
        &app,
        &harness,
        "/api/internal/skill-burgers/run",
        json!({ "name": "kill-burger" }),
    )
    .await;
    assert_eq!(
        (status, started["requiresInput"]["step"].as_str()),
        (200, Some("b"))
    );
    let (status, done) = post(
        &app,
        &harness,
        "/api/internal/skill-burgers/resume",
        json!({ "run": started["run"], "response": "hi" }),
    )
    .await;
    assert_eq!((status, done["status"].as_str()), (200, Some("ok")));
    let (status, said) = post(
        &app,
        &harness,
        "/api/internal/skill-burgers/resume",
        json!({ "run": started["run"], "response": "hi" }),
    )
    .await;
    assert_eq!(status, 404, "{said}");
    let (status, _) = post(&app, &harness, "/api/internal/skill-burgers/run", json!({})).await;
    assert_eq!(status, 400);
}
