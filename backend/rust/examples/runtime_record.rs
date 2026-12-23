//! Plays a scenario of requests, hand-offs, turns and stops against `runtime.db` through the Rust record writer, for
//! the differential test that plays the same scenario through pinned Node's coordinator and compares the rows.
//! Usage: runtime_record <data dir> <scenario.json>
use omb_backend::runtime_record::{Address, BeginTurn, Enqueue, Opener, Runtime, Store, TurnEnd};
use serde_json::Value;
use std::collections::HashMap;

fn address(value: &Value) -> Address {
    Address {
        bot_id: value["botId"].as_str().unwrap_or_default().to_owned(),
        thread_id: value["threadId"].as_str().unwrap_or_default().to_owned(),
        group_id: value["groupId"].as_str().map(str::to_owned),
    }
}

fn ending(value: &Value) -> TurnEnd {
    TurnEnd {
        ok: value["ok"].as_bool().unwrap_or(false),
        text: value["text"].as_str().unwrap_or_default().to_owned(),
        stalled: value["stalled"].as_bool().unwrap_or(false),
        evidence: None,
    }
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

fn main() {
    let mut args = std::env::args().skip(1);
    let dir = args.next().expect("data dir");
    let scenario: Value = serde_json::from_slice(
        &std::fs::read(args.next().expect("scenario")).expect("scenario file"),
    )
    .expect("scenario JSON");
    let store = Store::open(&std::path::Path::new(&dir).join("runtime.db")).expect("runtime.db");
    let runtime = Runtime::new(store, Default::default(), now);
    let mut ids: HashMap<String, String> = scenario["aliases"]
        .as_object()
        .map(|known| {
            known
                .iter()
                .map(|(alias, id)| (alias.clone(), id.as_str().unwrap_or_default().to_owned()))
                .collect()
        })
        .unwrap_or_default();
    let mut engine: HashMap<String, Value> = HashMap::new();
    let mut held: Vec<String> = Vec::new();
    let id_of = |ids: &HashMap<String, String>, alias: &Value| {
        let alias = alias.as_str().unwrap_or_default();
        ids.get(alias).cloned().unwrap_or_else(|| alias.to_owned())
    };
    for step in scenario["ops"].as_array().expect("ops") {
        match step["op"].as_str().unwrap_or_default() {
            "begin" => {
                runtime
                    .begin_turn(BeginTurn {
                        id: step["id"].as_str().unwrap_or_default().to_owned(),
                        address: address(&step["address"]),
                        brief: step["brief"].as_str().unwrap_or_default().to_owned(),
                        level: step["level"].as_str().unwrap_or("ask").to_owned(),
                        opener: Opener {
                            origin: step["opener"]["origin"].clone(),
                            requester: step["opener"]["requester"].clone(),
                        },
                        goal_run_id: None,
                    })
                    .expect("begin");
            }
            "enqueue" => {
                let made = runtime.enqueue(Enqueue {
                    source: address(&step["source"]),
                    generation: step["generation"].as_str().unwrap_or_default().to_owned(),
                    target: address(&step["target"]),
                    text: step["text"].as_str().unwrap_or_default().to_owned(),
                    mode: step["mode"].as_str().unwrap_or("work").to_owned(),
                    reply: step["reply"].as_str().map(str::to_owned),
                    standing: step["standing"].as_bool().unwrap_or(false),
                    done_when: step["doneWhen"].as_str().map(str::to_owned),
                    own_level: step["level"].as_str().unwrap_or("ask").to_owned(),
                });
                if let Ok(made) = made
                    && let Some(alias) = step["as"].as_str()
                {
                    ids.insert(
                        alias.to_owned(),
                        made.node["id"].as_str().unwrap_or_default().to_owned(),
                    );
                }
            }
            "end" => runtime
                .end_turn(&id_of(&ids, &step["id"]), &ending(step))
                .expect("end"),
            "engine" => {
                engine.insert(
                    step["alias"].as_str().unwrap_or_default().to_owned(),
                    step["result"].clone(),
                );
            }
            "tick" => {
                for turn in runtime.tick().expect("tick") {
                    let alias = ids
                        .iter()
                        .find(|(_, id)| **id == turn.id)
                        .map(|(alias, _)| alias.clone())
                        .unwrap_or_default();
                    let result = engine
                        .get(&alias)
                        .cloned()
                        .unwrap_or_else(|| serde_json::json!({"ok": true, "text": "done"}));
                    if result["hold"].as_bool() == Some(true) {
                        held.push(turn.id);
                    } else {
                        runtime
                            .turn_ended(&turn.id, &ending(&result))
                            .expect("turn");
                    }
                }
            }
            "release" => {
                let id = id_of(&ids, &step["alias"]);
                held.retain(|held| *held != id);
                runtime
                    .turn_ended(&id, &ending(&step["result"]))
                    .expect("release");
            }
            "cancel_direct" => runtime
                .cancel_direct(
                    step["thread"].as_str().unwrap_or_default(),
                    step["reason"].as_str().unwrap_or_default(),
                )
                .expect("cancel"),
            "stop_handoff" => {
                runtime
                    .stop_handoff(&id_of(&ids, &step["alias"]))
                    .expect("stop");
            }
            other => panic!("unknown op {other}"),
        }
    }
    println!("{}", serde_json::to_string(&ids).expect("aliases"));
}
