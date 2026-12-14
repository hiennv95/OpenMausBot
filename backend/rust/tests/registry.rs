#[path = "../src/test_upstream.rs"]
mod test_upstream;

use omb_backend::registry::{Part, ReadError, read_part};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};

fn persisted_files(path: &Path) -> BTreeMap<String, Vec<u8>> {
    fs::read_dir(path)
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter_map(|entry| {
            let name = entry.file_name().into_string().unwrap();
            // SQLite readers participate in WAL shared-memory locking.
            if name.ends_with("-shm") {
                return None;
            }
            Some((name, fs::read(entry.path()).unwrap()))
        })
        .collect()
}

#[test]
fn detached_registry_matches_the_node_reader_without_writing() {
    let fixtures = tempfile::tempdir().unwrap();
    let mut oracle = Command::new("node")
        .arg(test_upstream::root().join("backend/rust/tests/fixtures/registry-oracle.mjs"))
        .arg(fixtures.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("run the upstream registry fixture with Node 24 or newer");

    let mut expected = String::new();
    BufReader::new(oracle.stdout.take().unwrap())
        .read_line(&mut expected)
        .unwrap();

    let run = std::panic::catch_unwind(|| {
        let expected: Value = serde_json::from_str(&expected).expect("oracle fixture results");
        let cases = expected.as_object().unwrap();
        assert_eq!(cases.len(), 15);
        assert_eq!(
            cases["wal-uncheckpointed"]["bots"]["value"][0]["tasks"][0]["threadId"],
            "wal-only"
        );

        for (name, expected) in cases {
            let directory = fixtures.path().join(name);
            let before = persisted_files(&directory);
            for (key, part) in [("bots", Part::Bots), ("rooms", Part::Rooms)] {
                let observed = match read_part(&directory, part) {
                    Ok(value) => json!({ "value": value }),
                    Err(ReadError::File(error)) if error.kind() == io::ErrorKind::NotFound => {
                        json!({ "error": "missing" })
                    }
                    Err(ReadError::Json(_)) => json!({ "error": "json" }),
                    Err(ReadError::Database(_)) => json!({ "error": "database" }),
                    Err(error) => panic!("{name} {key}: {error:?}"),
                };
                assert_eq!(observed, expected[key], "{name} {key}");
            }
            #[cfg(unix)]
            if matches!(name.as_str(), "format-2-inline" | "format-2-shadow") {
                use omb_backend::registry::read_inline_workspace;
                use omb_backend::workspace_lease::WorkspaceLease;

                let lease = WorkspaceLease::acquire(&directory).unwrap();
                let roster =
                    read_inline_workspace(&lease).unwrap_or_else(|error| panic!("{name}: {error}"));
                assert_eq!(json!(roster.bots), expected["bots"]["value"], "{name} bots");
                if name == "format-2-inline" {
                    assert_eq!(expected["rooms"]["error"], "missing");
                    assert!(roster.rooms.is_empty());
                } else {
                    assert_eq!(
                        json!(roster.rooms),
                        expected["rooms"]["value"],
                        "{name} rooms"
                    );
                }
            }
            let mut after = persisted_files(&directory);
            if name == "format-2-shadow"
                && !before.contains_key("registry.db-wal")
                && let Some(wal) = after.remove("registry.db-wal")
            {
                assert!(wal.is_empty(), "layout inspection wrote WAL frames");
            }
            assert!(after == before, "{name} modified workspace files");
        }
    });
    drop(oracle.stdin.take());
    assert!(oracle.wait().unwrap().success());
    if let Err(error) = run {
        std::panic::resume_unwind(error);
    }
}

#[cfg(unix)]
#[test]
fn inline_workspace_refuses_ambiguous_or_incomplete_layouts() {
    use omb_backend::registry::read_inline_workspace;
    use omb_backend::workspace_lease::WorkspaceLease;
    use rusqlite::Connection;

    let workspace = tempfile::tempdir().unwrap();
    let directory = workspace.path();
    let lease = WorkspaceLease::acquire(directory).unwrap();
    let marker = directory.join("data-format.json");
    let bots = directory.join("bots.json");
    fs::write(&marker, r#"{"format":2}"#).unwrap();
    assert!(read_inline_workspace(&lease).is_err());

    fs::write(
        &bots,
        r#"[{"id":"one","threadsIn":{"generation":1},"tasks":[]}]"#,
    )
    .unwrap();
    assert!(read_inline_workspace(&lease).is_err());
    fs::write(&bots, "[]").unwrap();

    let stop = directory.join("registry-stop.json");
    fs::write(&stop, "{}").unwrap();
    assert!(read_inline_workspace(&lease).is_err());
    fs::remove_file(&stop).unwrap();

    fs::write(&marker, r#"{"format":3}"#).unwrap();
    assert!(read_inline_workspace(&lease).is_err());
    fs::write(&marker, r#"{"format":2}"#).unwrap();

    let database = directory.join("registry.db");
    {
        let db = Connection::open(&database).unwrap();
        db.execute_batch("PRAGMA user_version = 3").unwrap();
    }
    assert!(read_inline_workspace(&lease).is_err());
    {
        let db = Connection::open(&database).unwrap();
        db.execute_batch(
            "PRAGMA user_version = 2;
             CREATE TABLE registry_meta(key TEXT PRIMARY KEY, value TEXT);
             INSERT INTO registry_meta VALUES ('layout', 'flipping');",
        )
        .unwrap();
    }
    assert!(read_inline_workspace(&lease).is_err());
    fs::write(&database, "unreadable SQLite").unwrap();
    assert!(read_inline_workspace(&lease).is_err());
}
