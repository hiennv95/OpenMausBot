//! The desktop launch record against pinned Node's recorded answers and files (`verification/launch-timings-oracle.mjs`).
#![cfg(unix)]

use omb_backend::launch_timings::{LaunchContext, LaunchTimings};
use serde_json::{Value, json};

const GOLDEN: &str =
    include_str!("../../../verification/baselines/2026-12-24-e1-e8/launch-timings.json");

#[test]
fn launch_records_match_pinned_node() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    let now = golden["now"].as_i64().unwrap();
    let booted = now - golden["uptimeS"].as_i64().unwrap() * 1000;
    let (bots, threads) = (
        golden["counts"]["bots"].as_i64().unwrap(),
        golden["counts"]["threads"].as_i64().unwrap(),
    );
    let launch_id = golden["launchId"].as_str().unwrap().to_owned();
    for (index, case) in golden["results"].as_array().unwrap().iter().enumerate() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(format!("launch-{index}.json"));
        let open = || {
            LaunchTimings::open(
                file.clone(),
                Some(launch_id.clone()),
                LaunchContext {
                    now: Box::new(move || now),
                    booted_at: Box::new(move || Some(booted)),
                    counts: Box::new(move || (bots, threads)),
                },
            )
        };
        let mut timings = open();
        let mut answers = Vec::new();
        for step in case["steps"].as_array().unwrap() {
            match step.as_str() {
                Some("flush") => {
                    timings.flush();
                    answers.push(json!("flushed"));
                }
                Some("reopen") => {
                    timings = open();
                    answers.push(json!("reopened"));
                }
                _ => {
                    let noted = timings.note(step);
                    answers.push(json!({ "ok": noted.ok, "complete": noted.complete }));
                }
            }
        }
        timings.flush();
        assert_eq!(Value::Array(answers), case["answers"], "{}", case["label"]);
        let saved = std::fs::read(&file)
            .ok()
            .map(|bytes| serde_json::from_slice::<Value>(&bytes).unwrap())
            .unwrap_or(Value::Null);
        assert_eq!(saved, case["saved"], "{}", case["label"]);
    }
}
