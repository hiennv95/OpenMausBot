//! Reads cases on stdin (JSON array) and prints what the Rust `coordinate_bots` input code makes of each.
use omb_backend::harness_mcp::{Json, coordinate};
use serde_json::{Value, json};
use std::io::Read;

fn main() {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).expect("stdin");
    let cases: Vec<Value> = serde_json::from_str(&input).expect("cases");
    let out: Vec<Value> = cases
        .iter()
        .map(|case| match case["kind"].as_str().unwrap_or_default() {
            "bridge" => {
                let args: Json = serde_json::from_value(case["args"].clone()).expect("arguments");
                match coordinate::bridge_body(&args) {
                    Ok(body) => json!({"body": body}),
                    Err(text) => json!({"text": text}),
                }
            }
            "route" => match coordinate::route_call(&case["body"]) {
                Ok(call) => json!({"call": {
                    "groupId": call.group_id, "botIds": call.bot_ids, "message": call.message, "reason": call.reason,
                    "rework": call.rework, "thread": call.thread, "title": call.title,
                    "reply": if call.resume { "resume" } else { "none" }, "consult": call.consult,
                    "inMyFolder": call.in_my_folder, "doneWhen": call.done_when, "answers": call.answers, "files": call.files,
                }}),
                Err(error) => json!({"error": error}),
            },
            "answer" => {
                let (text, error) = coordinate::api_answer(
                    case["ok"].as_bool().unwrap_or(false),
                    case["status"].as_u64().unwrap_or(0) as u16,
                    &case["body"],
                );
                json!({"text": text, "isError": error})
            }
            _ => {
                let outcomes: Vec<&str> = case["outcomes"]
                    .as_array()
                    .map(|list| list.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                json!(coordinate::result_message(
                    case["reply"].as_str().unwrap_or("resume"),
                    case["answeredOnly"].as_bool().unwrap_or(false),
                    &outcomes
                ))
            }
        })
        .collect();
    println!("{}", Value::Array(out));
}
