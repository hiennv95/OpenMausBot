//! Plays one scenario (a JSON file, the same one `tests/differential/acp-driver-node.mjs` reads) through the Rust ACP
//! driver and prints what it emitted.
use omb_backend::acp::{Config, Decision, Driver, Engine, Handle, Host, Turn};
use omb_backend::engine::claude_invocation::Entries;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
};
use tokio::sync::mpsc;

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
    let host = Host {
        instance_id: scenario["instanceId"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        data_dir: PathBuf::from(env.get("OMB_DATA_DIR").cloned().unwrap_or_default()),
        home: PathBuf::from(env.get("HOME").cloned().unwrap_or_default()),
        instance_env: entries(scenario.get("environment")),
        augmented_path: scenario["augmentedPath"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| env.get("PATH").cloned())
            .unwrap_or_default(),
        engine_tag: scenario["engineTag"].as_str().map(str::to_owned),
        version: env.get("OMB_APP_VERSION").cloned().unwrap_or_default(),
        usage_data: true,
        pi_extension: scenario["piExtension"].as_str().map(PathBuf::from),
        unasked_commands: true,
        env,
    };
    let engine =
        Engine::from_kind(scenario["engine"].as_str().unwrap_or_default()).expect("engine");
    let config = Config {
        cli: scenario["cli"].as_str().map(str::to_owned),
        workspace: None,
    };
    let driver = Driver::new(host, engine, config);
    let turn = match Turn::parse(&scenario["turn"].to_string()) {
        Ok(turn) => turn,
        Err(error) => return println!("{}", json!({"error": error})),
    };
    let handle = Arc::new(OnceLock::<Arc<Handle>>::new());
    let events = Arc::new(Mutex::new(Vec::<Value>::new()));
    let (done_tx, mut done_rx) = mpsc::unbounded_channel::<Option<Value>>();
    let sink = {
        let (handle, events, done_tx) = (handle.clone(), events.clone(), done_tx.clone());
        let reactions = Mutex::new(
            scenario["reactions"]
                .as_array()
                .cloned()
                .unwrap_or_default(),
        );
        Arc::new(move |event: Value| {
            let mut due = Vec::new();
            if let Some(handle) = handle.get() {
                reactions.lock().expect("reactions").retain(|reaction| {
                    let matches = reaction["when"].as_object().is_some_and(|when| {
                        when.iter()
                            .all(|(key, value)| event.get(key) == Some(value))
                    });
                    if matches {
                        due.push(reaction.clone());
                    }
                    !matches
                });
                for reaction in due {
                    match reaction["do"].as_str() {
                        Some("respond") => {
                            let decision = match reaction["decision"]["behavior"].as_str() {
                                Some("allow") => Decision::Allow,
                                Some("answer") => Decision::Answer,
                                _ => Decision::Deny,
                            };
                            let id = event["requestId"].as_str().unwrap_or_default().to_owned();
                            let reply = handle.respond(
                                &id,
                                decision,
                                reaction["decision"]["message"].as_str(),
                            );
                            let answers = done_tx.clone();
                            tokio::spawn(async move {
                                let outcome = reply.await.as_str();
                                let _ = answers
                                    .send(Some(json!({"requestId": id, "outcome": outcome})));
                            });
                        }
                        Some("interrupt") => {
                            tokio::spawn(handle.interrupt());
                        }
                        _ => {}
                    }
                }
            }
            let finished = event["type"] == "turn.completed";
            events.lock().expect("events").push(event);
            if finished {
                let _ = done_tx.send(None);
            }
        })
    };
    let started = match driver.send_turn(turn, sink).await {
        Ok(started) => Arc::new(started),
        Err(error) => return println!("{}", json!({"error": error})),
    };
    let _ = handle.set(started.clone());
    let mut responses = Vec::new();
    while let Some(Some(response)) = done_rx.recv().await {
        responses.push(response);
    }
    let turn_id = started.turn_id.clone();
    let events = std::mem::take(&mut *events.lock().expect("events"));
    println!(
        "{}",
        json!({"turnId": turn_id, "events": events, "responses": responses})
    );
}
