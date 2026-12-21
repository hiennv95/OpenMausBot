#![no_main]

use libfuzzer_sys::fuzz_target;
use omb_backend::registry::{Part, read_part};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{path::PathBuf, sync::LazyLock};

const OWNERS: [(&str, &str); 3] = [("bot", "a"), ("bot", ""), ("group", "a")];

static DIRECTORY: LazyLock<(tempfile::TempDir, PathBuf)> = LazyLock::new(|| {
    let directory = tempfile::tempdir().unwrap();
    let db = Connection::open(directory.path().join("registry.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE threads (owner_kind TEXT, owner_id TEXT, seq INTEGER, record TEXT);
         PRAGMA user_version = 3;",
    )
    .unwrap();
    for (seq, (kind, id)) in OWNERS.iter().enumerate() {
        for (offset, record) in [
            json!({"id": format!("t{seq}")}),
            json!({"id": "gone", "deletedAt": 1}),
        ]
        .iter()
        .enumerate()
        {
            db.execute(
                "INSERT INTO threads VALUES (?1, ?2, ?3, ?4)",
                (kind, id, (seq * 2 + offset) as i64, record.to_string()),
            )
            .unwrap();
        }
    }
    let path = directory.path().to_owned();
    (directory, path)
});

fn rows(kind: &str, id: &str) -> Value {
    Value::Array(
        OWNERS
            .iter()
            .enumerate()
            .filter(|(_, owner)| **owner == (kind, id))
            .map(|(seq, _)| json!({"id": format!("t{seq}")}))
            .collect(),
    )
}

fn expected(mut roster: Value, part: Part, kind: &str) -> Value {
    if let Some(records) = roster.as_array_mut() {
        for record in records.iter_mut() {
            let Some(fields) = record.as_object() else {
                continue;
            };
            let needs = fields.contains_key("threadsIn")
                || !(record["tasks"].is_array()
                    || matches!(part, Part::Rooms) && record["dm"] == true);
            if !needs {
                continue;
            }
            let owner = record["id"].as_str().unwrap_or("").to_owned();
            let fields = record.as_object_mut().unwrap();
            fields.remove("threadsIn");
            fields.insert("tasks".into(), rows(kind, &owner));
        }
    }
    roster
}

fuzz_target!(|data: &[u8]| {
    let directory = &DIRECTORY.1;
    for (part, file, kind) in [
        (Part::Bots, "bots.json", "bot"),
        (Part::Rooms, "groups.json", "group"),
    ] {
        std::fs::write(directory.join(file), data).unwrap();
        let read = read_part(directory, part);
        match serde_json::from_slice::<Value>(data) {
            Ok(roster) => assert_eq!(
                read.expect("a JSON roster reads"),
                expected(roster, part, kind)
            ),
            Err(_) => assert!(read.is_err()),
        }
    }
});
