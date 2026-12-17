#![cfg(unix)]
//! Reading a workspace must leave the committed frames a killed writer left in the WAL where
//! they are: the next Node or Rust writer owns the checkpoint.

use omb_backend::registry::{Part, read_leased_part};
use omb_backend::workspace_lease::WorkspaceLease;
use proptest::prelude::*;
use rusqlite::{Connection, config::DbConfig};
use serde_json::json;
use std::{fs, path::Path};

/// Commits the first `checkpointed` rows into the database and leaves the rest in the WAL.
fn write_registry(directory: &Path, deleted: &[bool], checkpointed: usize) {
    let db = Connection::open(directory.join("registry.db")).unwrap();
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
        .unwrap();
    db.pragma_update(None, "journal_mode", "wal").unwrap();
    db.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
    db.execute_batch(
        "CREATE TABLE threads (owner_kind TEXT, owner_id TEXT, seq INTEGER, record TEXT)",
    )
    .unwrap();
    for (seq, deleted) in deleted.iter().enumerate() {
        if seq == checkpointed {
            db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
                .unwrap();
        }
        let mut record = json!({ "threadId": format!("t{seq}") });
        if *deleted {
            record["deletedAt"] = json!(1);
        }
        db.execute(
            "INSERT INTO threads VALUES ('bot', 'b', ?1, ?2)",
            (seq as i64, record.to_string()),
        )
        .unwrap();
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 100,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn a_registry_read_sees_wal_rows_without_checkpointing_them(
        deleted in prop::collection::vec(any::<bool>(), 1..8),
        checkpointed in any::<prop::sample::Index>(),
    ) {
        let directory = tempfile::tempdir().unwrap();
        fs::write(
            directory.path().join("bots.json"),
            r#"[{"id":"b","threadsIn":"registry.db"}]"#,
        )
        .unwrap();
        write_registry(directory.path(), &deleted, checkpointed.index(deleted.len()));
        let bytes = || {
            ["registry.db", "registry.db-wal"]
                .map(|name| fs::read(directory.path().join(name)).unwrap())
        };
        let before = bytes();
        prop_assert!(!before[1].is_empty());

        let lease = WorkspaceLease::acquire(directory.path()).unwrap();
        let roster = read_leased_part(&lease, Part::Bots).unwrap();
        let threads: Vec<_> = roster[0]["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|task| task["threadId"].as_str().unwrap().to_owned())
            .collect();
        let live: Vec<_> = (0..deleted.len())
            .filter(|seq| !deleted[*seq])
            .map(|seq| format!("t{seq}"))
            .collect();
        prop_assert_eq!(threads, live);
        prop_assert!(bytes() == before, "the read rewrote the database or its WAL");
    }
}
