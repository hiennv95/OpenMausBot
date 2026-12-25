//! Schedules cleaned and their next times, from cases given on stdin, in the local time zone (`TZ`), for the
//! differential test that gives pinned Node the same cases.
//! Input: [{"kind":"clean"|"next"|"initial"|"latest","schedule":..,"after":n} | {"kind":"merge","current":..,"incoming":..}]
use omb_backend::routines::schedule::{
    Refused, clean_schedule, initial_occurrence, latest_interval_occurrence, merge_schedule_update,
    next_occurrence,
};
use serde_json::{Value, json};
use std::io::Read;

fn main() {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).expect("stdin");
    let cases: Vec<Value> = serde_json::from_str(&input).expect("cases");
    let zone = jiff::tz::TimeZone::system();
    let time = |at: Option<f64>| at.map_or(Value::Null, |at| json!(at as i64));
    let said: Vec<Value> = cases
        .iter()
        .map(|case| {
            let after = case["after"].as_f64().unwrap_or(0.0);
            let schedule = &case["schedule"];
            match case["kind"].as_str().unwrap_or_default() {
                "clean" => match clean_schedule(schedule, after) {
                    Ok(clean) => json!({ "ok": clean }),
                    Err(Refused::Status(status, error)) => {
                        json!({ "status": status, "error": error })
                    }
                    Err(Refused::Unsupported(what)) => json!({ "unsupported": what }),
                },
                "next" => time(next_occurrence(schedule, after, &zone)),
                "initial" => time(initial_occurrence(schedule, after, &zone)),
                "latest" => time(latest_interval_occurrence(schedule, after, &zone)),
                _ => merge_schedule_update(&case["current"], &case["incoming"]),
            }
        })
        .collect();
    println!("{}", json!(said));
}
