//! The words an asker reads, from rows given on stdin, for the differential test that gives pinned Node the same rows.
//! Input: [{"kind":"envelope","row":{..},"names":{..},"parent":{..}} | {"kind":"report","row":{..},"name":".."} | {"kind":"resume","row":{..},"person":"..","reports":[".."]}]
use omb_backend::runtime_record::envelope::{
    EnvelopeNames, compose_envelope, compose_report, compose_resume, escape_notes,
};
use serde_json::{Value, json};
use std::io::Read;

fn main() {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).expect("stdin");
    let cases: Vec<Value> = serde_json::from_str(&input).expect("cases");
    let said: Vec<Value> = cases
        .iter()
        .map(|case| {
            let row = case["row"].as_object().cloned().unwrap_or_default();
            match case["kind"].as_str().unwrap_or_default() {
                "report" => json!(compose_report(
                    &row,
                    case["name"].as_str().unwrap_or_default()
                )),
                "envelope" => {
                    let names = &case["names"];
                    let parent = case["parent"].as_object();
                    json!(compose_envelope(
                        &row,
                        &EnvelopeNames {
                            requester: names["requester"].as_str(),
                            answerer: names["answerer"].as_str(),
                            person: names["person"].as_str(),
                            thread: names["thread"].as_str(),
                            ask_tool: names["askTool"].as_str(),
                        },
                        parent,
                    ))
                }
                "resume" => {
                    let reports: Vec<String> = case["reports"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|report| report.as_str().map(str::to_owned))
                        .collect();
                    json!(compose_resume(&row, case["person"].as_str(), &reports))
                }
                _ => json!(escape_notes(case["text"].as_str().unwrap_or_default())),
            }
        })
        .collect();
    println!("{}", json!(said));
}
