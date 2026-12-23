#![no_main]

use libfuzzer_sys::fuzz_target;
use omb_backend::cloud_send::copied::copy;
use omb_backend::cloud_send::chats::{Person, stamped};
use omb_backend::cloud_send::sends::{carried_task, sent};
use omb_backend::cloud_send::settings::{owner_ids, settings};
use omb_backend::cloud_send::bodies::{VERIFY_IDS, names, put, verify};
use omb_backend::cloud_send::transcript::{attached_paths, row_names, stored_name};
use omb_backend::json_input;

fuzz_target!(|data: &[u8]| {
    if let Ok(value) = json_input::from_slice::<serde_json::Value>(data) {
        if let Some(asked) = verify(&value) {
            assert!(asked.len() <= 200);
            let held: usize = asked.iter().map(|one| one.ids.len() + one.path.as_ref().map_or(0, |path| path.ids.len())).sum();
            assert!(held <= 2 * VERIFY_IDS);
        }
        if let Some(asked) = settings(&value) {
            assert!(asked.len() <= 500);
        }
        if let Some(lines) = owner_ids(&value) {
            assert!(lines.len() <= 200 && lines.iter().map(|(_, ids)| ids.len()).sum::<usize>() <= 10_000);
        }
        if let Some(sends) = sent(&value) {
            assert!(sends.conversations.len() <= 200 && sends.conversations.iter().all(|one| one.row_ids.len() <= 1200 && one.rows.len() == one.row_ids.len() && one.bot.is_some() != one.room.is_some()));
            let owner = Person {
                person: "p_owner".into(),
                name: "Owner".into(),
            };
            for row in sends.conversations.iter().flat_map(|one| &one.rows) {
                if let Some(own) = stamped(row, &owner) {
                    assert!(stamped(&own, &owner).is_none());
                }
            }
            for task in sends.conversations.iter().filter_map(|one| one.task.as_ref()) {
                if let Some(kept) = carried_task(task, &[], 0, None) {
                    assert!(["busy", "activity", "turnStartedAt"].iter().all(|key| kept.get(*key).is_none()) && kept["unread"] == false && kept["resumeCursors"] == serde_json::json!({}));
                }
            }
        }
        if let Some(copied) = copy(&value) {
            assert!(copied.bots.len() <= 10_000 && copied.seen.len() <= 10_000);
            assert!(copied.from.label.chars().count() <= 120 && !copied.from.environment_id.is_empty());
        }
        if let Some(listed) = names(&value) {
            assert!(listed.len() <= 2000);
        }
        for name in row_names(&value, "/data") {
            assert!(stored_name(&name));
        }
    }
    if let Ok(text) = std::str::from_utf8(data) {
        let query: std::collections::HashMap<String, String> = text
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect();
        if let Some(part) = put(&query) {
            assert!(part.size <= (1 << 53) - 1 && part.offset <= (1 << 53) - 1);
            assert!(part.sha256.len() == 64 && part.path.chars().count() <= 4096);
        }
        let _ = attached_paths(text);
    }
});
