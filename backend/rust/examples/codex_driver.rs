//! Plays one scenario (a JSON file, the same one `tests/differential/codex-driver-node.mjs` reads) through the Rust Codex
//! driver and prints what it emitted.
use omb_backend::codex::{Config, Decision, Driver, Handle, Host, Timing, Turn};
use omb_backend::engine::claude_invocation::Entries;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tokio::sync::mpsc;

struct Seen {
    events: Vec<Value>,
    reactions: Vec<(Value, bool)>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

fn milliseconds(name: &str, default: f64) -> f64 {
    let value = std::env::var(name)
        .ok()
        .and_then(|text| text.parse::<f64>().ok())
        .filter(|n| *n != 0.0 && !n.is_nan());
    value.unwrap_or(default).max(1.0)
}

fn entries(map: Option<&Value>) -> Entries<String> {
    map.and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned())))
        .collect()
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let path = std::env::args().nth(1).expect("scenario file");
    let scenario: Value =
        omb_backend::json_input::from_str(&std::fs::read_to_string(path).expect("read scenario"))
            .expect("scenario");
    let env: Entries<String> = std::env::vars().collect();
    let home = PathBuf::from(env.get("HOME").cloned().unwrap_or_default());
    let host = Host {
        instance_id: scenario["instanceId"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        data_dir: PathBuf::from(env.get("OMB_DATA_DIR").cloned().unwrap_or_default()),
        home,
        instance_env: entries(scenario.get("environment")),
        augmented_path: scenario["augmentedPath"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| env.get("PATH").cloned())
            .unwrap_or_default(),
        engine_tag: scenario["engineTag"].as_str().map(str::to_owned),
        version: env.get("OMB_APP_VERSION").cloned().unwrap_or_default(),
        notice_plan: true,
        team_cloud: false,
        timing: Timing {
            retry_scale: std::env::var("FAKE_CODEX_RETRY_SCALE")
                .ok()
                .and_then(|text| text.parse().ok())
                .unwrap_or(1.0),
            interrupt_grace: Duration::from_millis(milliseconds(
                "FAKE_CODEX_INTERRUPT_GRACE_MS",
                750.0,
            ) as u64),
            steer_timeout: Duration::from_millis(milliseconds(
                "FAKE_CODEX_STEER_TIMEOUT_MS",
                10_000.0,
            ) as u64),
        },
        env,
    };
    let config = Config {
        cli: scenario["cli"].as_str().unwrap_or("codex").to_owned(),
        full_auto: scenario["fullAuto"] == true,
    };
    let driver = Driver::new(host, config);
    let turn = match Turn::parse(&scenario["turn"].to_string()) {
        Ok(turn) => turn,
        Err(error) => return println!("{}", json!({"error": error})),
    };
    let handle = Arc::new(OnceLock::<Arc<Handle>>::new());
    let seen = Arc::new(Mutex::new(Seen {
        events: Vec::new(),
        tasks: Vec::new(),
        reactions: scenario["reactions"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .map(|r| (r, false))
            .collect(),
    }));
    let (done_tx, mut done_rx) = mpsc::unbounded_channel::<Value>();
    let sink = {
        let (handle, seen, done_tx, scenario) = (
            handle.clone(),
            seen.clone(),
            done_tx.clone(),
            scenario.clone(),
        );
        Arc::new(move |event: Value| {
            let mut seen = seen.lock().expect("events");
            let mut due = Vec::new();
            if let Some(handle) = handle.get() {
                for (reaction, done) in seen.reactions.iter_mut().filter(|(_, done)| !*done) {
                    if reaction["when"].as_object().is_some_and(|when| {
                        when.iter()
                            .all(|(key, value)| event.get(key) == Some(value))
                    }) {
                        *done = true;
                        due.push(reaction.clone());
                    }
                }
                for reaction in due {
                    let request_id = event["requestId"].as_str().unwrap_or_default().to_owned();
                    let answers = done_tx.clone();
                    match reaction["do"].as_str() {
                        Some("respond") => {
                            let decision = match reaction["decision"]["behavior"].as_str() {
                                Some("allow") => Decision::Allow,
                                Some("answer") => Decision::Answer,
                                _ => Decision::Deny,
                            };
                            let reply = handle.respond(
                                &request_id,
                                decision,
                                reaction["decision"]["message"].as_str(),
                            );
                            seen.tasks.push(tokio::spawn(async move {
                                let _ = answers.send(json!({"requestId": request_id, "outcome": reply.await.as_str()}));
                            }));
                        }
                        Some("interrupt") => {
                            let stop = handle.interrupt();
                            seen.tasks.push(tokio::spawn(stop));
                        }
                        Some("steer") => {
                            let reply = handle.steer(reaction["text"].as_str().unwrap_or_default());
                            let release = (reaction["release"] == true)
                                .then(|| scenario["gate"].as_str().unwrap_or_default().to_owned());
                            seen.tasks.push(tokio::spawn(async move {
                                let _ = answers.send(json!({"steer": reply.await.as_str()}));
                                if let Some(gate) = release {
                                    let _ = std::fs::write(gate, "");
                                }
                            }));
                        }
                        _ => {}
                    }
                }
            }
            let finished = event["type"] == "turn.completed";
            seen.events.push(event);
            if finished {
                let _ = done_tx.send(json!({"finished": true}));
            }
        })
    };
    let started = match driver.send_turn(turn, sink).await {
        Ok(started) => Arc::new(started),
        Err(error) => return println!("{}", json!({"error": error})),
    };
    let _ = handle.set(started.clone());
    let mut responses = Vec::new();
    while let Some(message) = done_rx.recv().await {
        if message["finished"] == true {
            break;
        }
        responses.push(message);
    }
    let tasks = std::mem::take(&mut seen.lock().expect("events").tasks);
    for task in tasks {
        let _ = task.await;
    }
    while let Ok(message) = done_rx.try_recv() {
        if message["finished"] != true {
            responses.push(message);
        }
    }
    let events = std::mem::take(&mut seen.lock().expect("events").events);
    let handle = started;
    println!(
        "{}",
        json!({"turnId": handle.turn_id, "events": events, "responses": responses, "pid": null})
    );
}
