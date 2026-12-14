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
        assert_eq!(cases.len(), 13);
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
            assert_eq!(persisted_files(&directory), before, "{name} was modified");
        }
    });
    drop(oracle.stdin.take());
    assert!(oracle.wait().unwrap().success());
    if let Err(error) = run {
        std::panic::resume_unwind(error);
    }
}
