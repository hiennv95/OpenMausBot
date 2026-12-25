//! Plays one scenario (a JSON file, the same one `tests/differential/chat-api-driver-node.mjs` reads) through the Rust
//! API driver and prints what it emitted.
#[cfg(unix)]
mod play {
    use omb_backend::chat_api::{Config, Decision, Driver, Engine, Handle, Host, Turn};
    use omb_backend::engine::claude_invocation::Entries;
    use serde_json::{Value, json};
    use std::{
        path::PathBuf,
        sync::{Arc, Mutex, OnceLock},
    };
    use tokio::sync::mpsc;

    fn entries(map: Option<&Value>) -> Entries<String> {
        let mut entries = Entries::default();
        for (key, value) in map.and_then(Value::as_object).into_iter().flatten() {
            if let Some(value) = value.as_str() {
                entries.set(key, value.to_owned());
            }
        }
        entries
    }

    pub async fn play(path: &str) -> Result<Value, String> {
        let text = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
        let scenario: Value =
            omb_backend::json_input::from_str(&text).map_err(|error| error.to_string())?;
        let env: Entries<String> = std::env::vars().collect();
        let host = Host {
            instance_id: scenario["instanceId"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            home: PathBuf::from(env.get("HOME").cloned().unwrap_or_default()),
            instance_env: entries(scenario.get("environment")),
            augmented_path: env.get("PATH").cloned().unwrap_or_default(),
            max_turn_tool_calls: None,
            env,
        };
        let engine = Engine::from_kind(scenario["engine"].as_str().unwrap_or_default())
            .ok_or("unknown engine")?;
        let driver = Driver::new(
            host,
            engine,
            Config::parse(&scenario["config"].to_string())?,
        );
        let turn = Turn::parse(&scenario["turn"].to_string())?;
        let handle = Arc::new(OnceLock::<Arc<Handle>>::new());
        let events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let (done_tx, mut done_rx) = mpsc::unbounded_channel::<Option<Value>>();
        let sink = {
            let (handle, events) = (handle.clone(), events.clone());
            let reactions = Mutex::new(
                scenario["reactions"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default(),
            );
            Arc::new(move |event: Value| {
                let due = handle.get().and_then(|handle| {
                    let mut reactions = reactions.lock().ok()?;
                    let at = reactions.iter().position(|reaction| {
                        reaction["when"].as_object().is_some_and(|when| {
                            when.iter()
                                .all(|(key, value)| event.get(key) == Some(value))
                        })
                    })?;
                    Some((handle, reactions.remove(at)))
                });
                if let Some((handle, reaction)) = due {
                    if reaction["do"] == "interrupt" {
                        tokio::spawn(handle.interrupt());
                    } else {
                        let decision = match reaction["decision"]["behavior"].as_str() {
                            Some("allow") => Decision::Allow,
                            Some("answer") => Decision::Answer,
                            _ => Decision::Deny,
                        };
                        let id = event["requestId"].as_str().unwrap_or_default().to_owned();
                        let message = reaction["decision"]["message"].as_str();
                        let reply = handle.respond(&id, decision, message);
                        let answers = done_tx.clone();
                        tokio::spawn(async move {
                            let outcome = reply.await.as_str();
                            let _ =
                                answers.send(Some(json!({"requestId": id, "outcome": outcome})));
                        });
                    }
                }
                let finished = event["type"] == "turn.completed";
                if let Ok(mut events) = events.lock() {
                    events.push(event);
                }
                if finished {
                    let _ = done_tx.send(None);
                }
            })
        };
        // The handle is stored before the turn task first runs: the runtime has one thread.
        let started = Arc::new(driver.send_turn(turn, sink).await?);
        let _ = handle.set(started.clone());
        let mut responses = Vec::new();
        while let Some(Some(response)) = done_rx.recv().await {
            responses.push(response);
        }
        let events = events
            .lock()
            .map(|mut events| std::mem::take(&mut *events))
            .unwrap_or_default();
        Ok(json!({"turnId": started.turn_id, "events": events, "responses": responses}))
    }
}

#[cfg(unix)]
#[tokio::main(flavor = "current_thread")]
async fn main() {
    let path = std::env::args().nth(1).unwrap_or_default();
    match play::play(&path).await {
        Ok(output) => println!("{output}"),
        Err(error) => println!("{}", serde_json::json!({"error": error})),
    }
}

#[cfg(not(unix))]
fn main() {}
