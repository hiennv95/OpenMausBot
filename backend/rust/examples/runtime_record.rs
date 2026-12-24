//! Plays a scenario of requests, hand-offs, turns and stops against `runtime.db` through the Rust record writer, for
//! the differential test that plays the same scenario through pinned Node's coordinator and compares the rows.
//! Usage: runtime_record <data dir> <scenario.json>
use omb_backend::runtime_record::{
    Address, BeginTurn, Enqueue, InboxRow, Limits, Opener, Runtime, Store, TurnEnd,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

const START: u64 = 1_700_000_000_000;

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

fn main() {
    let mut args = std::env::args().skip(1);
    let dir = args.next().expect("data dir");
    let scenario: Value = serde_json::from_slice(
        &std::fs::read(args.next().expect("scenario")).expect("scenario file"),
    )
    .expect("scenario JSON");
    let stop_after = args
        .next()
        .filter(|flag| flag == "--stop-after")
        .and_then(|_| args.next())
        .and_then(|count| count.parse::<usize>().ok());
    let store = Store::open(&std::path::Path::new(&dir).join("runtime.db")).expect("runtime.db");
    let clock = Arc::new(AtomicU64::new(START));
    let blocked: Arc<Mutex<HashMap<String, String>>> = Arc::default();
    let limits = &scenario["limits"];
    let cap = |key: &str, fallback: u64| limits[key].as_u64().unwrap_or(fallback);
    let fallback = Limits::default();
    let runtime = Runtime::new(
        store,
        Limits {
            depth: cap("depth", fallback.depth),
            requests: cap("requests", fallback.requests),
            executions: cap("executions", fallback.executions),
            wakes: cap("wakes", fallback.wakes),
            total_executions: cap("totalExecutions", fallback.total_executions),
            failed_in_a_row: cap("failedInARow", fallback.failed_in_a_row),
        },
        {
            let clock = clock.clone();
            move || clock.load(Ordering::SeqCst)
        },
    )
    .validating({
        let blocked = blocked.clone();
        move |node, _| {
            let bot = node["assignee"]["botId"].as_str().unwrap_or_default();
            blocked.lock().unwrap().get(bot).cloned()
        }
    });
    let holds: Arc<Mutex<HashMap<String, (usize, String)>>> = Arc::default();
    let runtime = runtime.limiting({
        let holds = holds.clone();
        move |bot, open, _| {
            let holds = holds.lock().unwrap();
            let (at_open, text) = holds.get(bot)?;
            (open() >= *at_open).then(|| text.clone())
        }
    });
    let mut results: Vec<Value> = Vec::new();
    let mut reads: Vec<Value> = Vec::new();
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
    for (done, step) in scenario["ops"].as_array().expect("ops").iter().enumerate() {
        if stop_after == Some(done) {
            println!("paused {}", json!(ids));
            std::io::stdout().flush().expect("flush");
            std::io::stdin()
                .read_line(&mut String::new())
                .expect("wait");
        }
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
                let id = step["id"].as_str().unwrap_or_default().to_owned();
                ids.entry(id.clone()).or_insert(id);
            }
            "enqueue" => {
                let made = runtime.enqueue(Enqueue {
                    source: address(&step["source"]),
                    generation: id_of(&ids, &step["generation"]),
                    target: address(&step["target"]),
                    text: step["text"].as_str().unwrap_or_default().to_owned(),
                    mode: step["mode"].as_str().unwrap_or("work").to_owned(),
                    reply: step["reply"].as_str().map(str::to_owned),
                    standing: step["standing"].as_bool().unwrap_or(false),
                    done_when: step["doneWhen"].as_str().map(str::to_owned),
                    own_level: step["level"].as_str().unwrap_or("ask").to_owned(),
                    rework: step["rework"].as_bool().unwrap_or(false),
                    fan_out: step["fanOut"].as_str().map(str::to_owned),
                    own_thread: step["ownThread"].as_bool().unwrap_or(false),
                });
                match made {
                    Ok(made) => {
                        let node = made.node["id"].as_str().unwrap_or_default().to_owned();
                        if let Some(alias) = step["as"].as_str()
                            && !made.duplicate
                        {
                            ids.insert(alias.to_owned(), node.clone());
                        }
                        results.push(json!({"as": step["as"], "ok": true, "duplicate": made.duplicate, "node": node}));
                    }
                    Err(refused) => {
                        results.push(json!({"as": step["as"], "ok": false, "error": refused.0}))
                    }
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
                // Pinned Node's turn awaits a check of its reply that a failed turn skips, so within one tick the
                // turns that failed settle before the ones that completed.
                let wakes = scenario["wakes"].as_bool().unwrap_or(false);
                let mut ran = Vec::new();
                let due = runtime
                    .tick_for(&|id| {
                        wakes
                            || !runtime
                                .store()
                                .get(id)
                                .ok()
                                .flatten()
                                .is_some_and(|row| row["status"] == "resume")
                    })
                    .expect("tick");
                for turn in due {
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
                        ran.push((turn.id, result));
                    }
                }
                ran.sort_by_key(|(_, result)| result["ok"].as_bool() != Some(false));
                for (id, result) in ran {
                    runtime.turn_ended(&id, &ending(&result)).expect("turn");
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
            "time" => {
                clock.fetch_add(step["ms"].as_u64().unwrap_or(0), Ordering::SeqCst);
            }
            "block" => {
                blocked.lock().unwrap().insert(
                    step["bot"].as_str().unwrap_or_default().to_owned(),
                    step["reason"]
                        .as_str()
                        .unwrap_or("the route is closed")
                        .to_owned(),
                );
            }
            "unblock" => {
                blocked
                    .lock()
                    .unwrap()
                    .remove(step["bot"].as_str().unwrap_or_default());
            }
            "stop_requester" => runtime
                .stop_requester(
                    step["thread"].as_str().unwrap_or_default(),
                    step["reason"].as_str(),
                )
                .expect("stop"),
            "hold" => {
                holds.lock().unwrap().insert(
                    step["bot"].as_str().unwrap_or_default().to_owned(),
                    (
                        step["atOpen"].as_u64().unwrap_or(0) as usize,
                        step["text"].as_str().unwrap_or_default().to_owned(),
                    ),
                );
            }
            "status" => {
                let found = id_of(&ids, &step["alias"]);
                let status = runtime.status(&found).expect("status").map(|read| {
                    json!({
                        "assignment": read.assignment,
                        "children": read.children,
                        "inbox": read.inbox.iter().map(InboxRow::json).collect::<Vec<_>>(),
                    })
                });
                reads.push(json!({"alias": step["alias"], "status": status}));
            }
            "restart" => runtime
                .restarted(step["reason"].as_str().unwrap_or("restarted"))
                .expect("restart"),
            other => panic!("unknown op {other}"),
        }
        println!("done {}", done + 1);
    }
    println!(
        "{}",
        json!({"aliases": ids, "results": results, "reads": reads})
    );
}
