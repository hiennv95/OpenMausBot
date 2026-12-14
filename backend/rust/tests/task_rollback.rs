#![cfg(unix)]

#[path = "../src/test_upstream.rs"]
mod test_upstream;

use omb_backend::registry::{
    Part, TaskSave, create_unselected_ask_task, read_leased_part, validate_task_workspace,
};
use omb_backend::workspace_lease::WorkspaceLease;
use rusqlite::Connection;
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

fn node(dir: &Path, operation: &str, title: &str) -> Value {
    let output = Command::new("node")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", dir)
        .env("OMB_DATA_DIR", dir)
        .env("OMB_THREAD_ROWS", "off")
        .arg(test_upstream::root().join("backend/rust/tests/fixtures/task-rollback.mjs"))
        .arg(dir)
        .args([operation, title])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "Node fixture {operation} failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    let text = String::from_utf8(output.stdout).unwrap();
    serde_json::from_str(text.lines().last().unwrap()).unwrap()
}

fn task_content(mut task: Value) -> Value {
    let fields = task.as_object_mut().unwrap();
    for key in ["threadId", "createdAt", "updatedAt"] {
        assert!(fields.remove(key).is_some(), "missing {key}");
    }
    task
}

#[test]
fn leased_registry_reads_preserve_a_committed_node_wal() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let seed = node(dir, "seed", "");
    let saved = node(dir, "write-uncheckpointed", "Node committed before exit");
    let files = [dir.join("registry.db"), dir.join("registry.db-wal")];
    let persisted_files = || files.each_ref().map(|file| fs::read(file).unwrap());
    let before = persisted_files();
    assert!(before[1].len() > 32, "Node must leave WAL frames");

    let lease = WorkspaceLease::acquire(dir).unwrap();
    validate_task_workspace(&lease).unwrap();
    assert!(
        persisted_files() == before,
        "validation changed registry files"
    );
    let bots = read_leased_part(&lease, Part::Bots).unwrap();
    assert_eq!(bots[0]["id"], seed["bot"]);
    assert!(
        bots[0]["tasks"]
            .as_array()
            .unwrap()
            .contains(&saved["task"])
    );
    assert!(
        persisted_files() == before,
        "roster read changed registry files"
    );
    drop(lease);

    let resumed = node(dir, "write", "Node after Rust reads");
    assert_eq!(resumed["active"], seed["active"]);
    assert_eq!(resumed["previous"][0], saved["task"]);
    let reopened = node(dir, "read", "");
    assert_eq!(reopened["previous"][0], resumed["task"]);
    assert_eq!(reopened["previous"][1], saved["task"]);
}

#[test]
fn node_reopens_the_rust_commit_and_continues_writing() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("data");
    fs::create_dir(&dir).unwrap();
    let seed = node(&dir, "seed", "");
    let before = node(&dir, "write", " Café 🧪 ");
    let bot_id = seed["bot"].as_str().unwrap();
    let roster = fs::read(dir.join("bots.json")).unwrap();

    let written_path = root.path().join("written.json");
    let outcome = Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "task_writer_before_abrupt_exit"])
        .env("OMB_TASK_WRITE_FIXTURE", &dir)
        .env("OMB_TASK_WRITE_RESULT", &written_path)
        .env("OMB_TASK_WRITE_BOT", bot_id)
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(outcome.success());
    assert!(dir.join("openmausbot-server.lease").is_file());
    let written: Value = serde_json::from_slice(&fs::read(written_path).unwrap()).unwrap();
    assert_eq!(
        task_content(written.clone()),
        task_content(before["task"].clone())
    );
    assert_eq!(fs::read(dir.join("bots.json")).unwrap(), roster);

    let reopened = node(&dir, "read", "");
    assert_eq!(reopened["active"], seed["active"]);
    assert_eq!(reopened["previous"][0], written);
    assert_eq!(reopened["previous"][1], before["task"]);
    assert!(
        !reopened["marker"].is_null(),
        "Node accepts the Rust checksum"
    );
    assert_eq!(
        reopened["marker"]["generation"],
        reopened["databaseGeneration"]
    );
    assert_eq!(
        reopened["databaseGeneration"].as_u64(),
        before["databaseGeneration"]
            .as_u64()
            .map(|generation| generation + 1)
    );

    let resumed = node(&dir, "write", "Node after rollback");
    let final_state = node(&dir, "read", "");
    assert_eq!(final_state["previous"][0], resumed["task"]);
    assert_eq!(final_state["previous"][1], written);
    assert_eq!(final_state["active"], seed["active"]);
}

#[test]
#[ignore = "fixture subprocess"]
fn task_writer_before_abrupt_exit() {
    let path = std::env::var_os("OMB_TASK_WRITE_FIXTURE").expect("isolated fixture");
    let mut lease = WorkspaceLease::acquire(Path::new(&path)).unwrap();
    let TaskSave::Created(task) = create_unselected_ask_task(
        &mut lease,
        &std::env::var("OMB_TASK_WRITE_BOT").unwrap(),
        " Café 🧪 ",
        None,
    )
    .unwrap() else {
        panic!("task without sendId must be created")
    };
    fs::write(
        std::env::var_os("OMB_TASK_WRITE_RESULT").unwrap(),
        serde_json::to_vec(&task).unwrap(),
    )
    .unwrap();
    std::process::exit(0);
}

#[test]
fn refuses_unfinished_recovery_and_rolls_back_a_failed_transaction() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let seed = node(dir, "seed", "");
    let mut lease = WorkspaceLease::acquire(dir).unwrap();
    let database = Connection::open(dir.join("registry.db")).unwrap();
    let bot = seed["bot"].as_str().unwrap();
    let row_count = || {
        database
            .query_row("SELECT COUNT(*) FROM threads", [], |r| r.get::<_, u64>(0))
            .unwrap()
    };
    let generation = || {
        database
            .query_row(
                "SELECT value FROM registry_meta WHERE key = 'generation'",
                [],
                |r| r.get::<_, String>(0),
            )
            .unwrap()
    };
    let before = (row_count(), generation());
    let marker_path = dir.join("registry.generation");
    let marker = fs::read(&marker_path).unwrap();
    database
        .execute(
            "INSERT INTO registry_meta(key,value) VALUES ('undo','{}')",
            [],
        )
        .unwrap();
    assert_eq!(
        create_unselected_ask_task(&mut lease, bot, "blocked", None)
            .err()
            .unwrap()
            .kind(),
        std::io::ErrorKind::InvalidData,
    );
    database
        .execute("DELETE FROM registry_meta WHERE key = 'undo'", [])
        .unwrap();
    assert_eq!((row_count(), generation()), before);
    assert_eq!(fs::read(&marker_path).unwrap(), marker);

    fs::write(&marker_path, seed["aheadMarker"].as_str().unwrap()).unwrap();
    assert_eq!(
        create_unselected_ask_task(&mut lease, bot, "blocked", None)
            .err()
            .unwrap()
            .kind(),
        std::io::ErrorKind::InvalidData,
    );
    assert_eq!((row_count(), generation()), before);
    fs::write(&marker_path, &marker).unwrap();

    database.execute_batch(
        "CREATE TRIGGER fixture_abort_generation BEFORE UPDATE ON registry_meta
         WHEN NEW.key = 'generation' BEGIN SELECT RAISE(ABORT, 'fixture generation write failed'); END;",
    ).unwrap();
    let error = create_unselected_ask_task(&mut lease, bot, "rolled back", None)
        .err()
        .unwrap();
    assert!(
        error
            .to_string()
            .contains("fixture generation write failed"),
        "{error}"
    );
    assert_eq!((row_count(), generation()), before);
    assert_eq!(fs::read(marker_path).unwrap(), marker);
}
