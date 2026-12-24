//! Memory search against pinned Node's recorded hits (`verification/memory-search-oracle.mjs`).
#![cfg(unix)]

use std::fs;
use std::time::{Duration, UNIX_EPOCH};

use omb_backend::harness_mcp::fts_query;
use omb_backend::memory::MemoryFiles;
use omb_backend::memory::search::{MemoryIndex, recall};
use rusqlite::Connection;
use serde_json::Value;

const GOLDEN: &str = include_str!(
    "../../../verification/baselines/2026-12-24-e4-skills-memory/memory-search-node.json"
);
const SCHEMA: &str = include_str!("../src/workspace/history/message_schema.sql");

fn put(files: &MemoryFiles, bot: &str, path: &str, text: &str, mtime: u64) {
    let file = files.workspace_dir(bot).join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, text).unwrap();
    fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_secs(mtime))
        .unwrap();
}

fn today() -> String {
    jiff::tz::TimeZone::system()
        .to_datetime(jiff::Timestamp::now())
        .date()
        .to_string()
}

#[test]
fn memory_search_finds_what_pinned_node_finds() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let files = MemoryFiles::new(dir.path().to_path_buf());
    let mut db = Connection::open(dir.path().join("messages.db")).unwrap();
    db.execute_batch(SCHEMA).unwrap();
    for bot in ["bot-a", "bot-b", "bot-c"] {
        files.ensure_workspace(bot).unwrap();
    }
    for file in golden["files"].as_array().unwrap() {
        let f = file.as_array().unwrap();
        put(
            &files,
            f[0].as_str().unwrap(),
            f[1].as_str().unwrap(),
            f[2].as_str().unwrap(),
            f[3].as_u64().unwrap(),
        );
    }
    let index = MemoryIndex::default();
    let today = today();
    let mut compared = 0;
    for step in golden["steps"].as_array().unwrap() {
        if let Some(action) = step["action"].as_array() {
            let bot = action[1].as_str().unwrap();
            let path = action[2].as_str().unwrap();
            match action[0].as_str().unwrap() {
                "PUT" => put(
                    &files,
                    bot,
                    path,
                    action[3].as_str().unwrap(),
                    action[4].as_u64().unwrap(),
                ),
                "RM" => fs::remove_file(files.workspace_dir(bot).join(path)).unwrap(),
                other => panic!("unknown action {other}"),
            }
            continue;
        }
        let bot = step["bot"].as_str().unwrap();
        let tx = db.transaction().unwrap();
        index.sync(&tx, &files, bot, &today).unwrap();
        tx.commit().unwrap();
        let hits = match fts_query(step["query"].as_str().unwrap()) {
            Some(fts) => recall(&db, &fts, bot, step["limit"].as_u64().unwrap() as usize).unwrap(),
            None => Vec::new(),
        };
        assert_eq!(Value::Array(hits), step["hits"], "{}", step["label"]);
        compared += 1;
    }
    assert_eq!(compared, 22);
}
