use super::*;
use rusqlite::Connection;
use std::fs;

const DAY: f64 = 86_400_000.0;
const T0: f64 = 1_766_000_000_000.0;

struct Place {
    _root: tempfile::TempDir,
    data: PathBuf,
    out: PathBuf,
}

fn place() -> Place {
    let root = tempfile::tempdir().expect("temp dir");
    let data = root.path().join("data");
    fs::create_dir_all(data.join("events")).expect("data dir");
    fs::write(
        data.join("bots.json"),
        r#"[{"id":"b1","name":"Editor","threadId":"t1","tasks":[{"threadId":"t2"}]}]"#,
    )
    .expect("bots");
    let db = Connection::open(data.join("messages.db")).expect("messages");
    db.execute_batch(
        "CREATE TABLE messages (thread_id TEXT, id TEXT, at INTEGER, kind TEXT, json TEXT)",
    )
    .expect("ddl");
    let runtime = Connection::open(data.join("runtime.db")).expect("runtime");
    runtime
        .execute_batch(
            "CREATE TABLE assignments (id TEXT, status TEXT, assignee_bot_id TEXT, assignee_thread_id TEXT);
             CREATE TABLE assignment_events (id INTEGER PRIMARY KEY, assignment_id TEXT, at INTEGER, kind TEXT);",
        )
        .expect("ddl");
    Place {
        out: root.path().join("out"),
        data,
        _root: root,
    }
}

fn failed_tool(place: &Place, id: &str, at: f64, turn: &str, name: &str, output: &str) {
    let json =
        serde_json::json!({"turnId": turn, "tool": {"name": name, "ok": false, "output": output}});
    Connection::open(place.data.join("messages.db"))
        .expect("messages")
        .execute(
            "INSERT INTO messages VALUES ('t1', ?1, ?2, 'activity', ?3)",
            rusqlite::params![id, at as i64, json.to_string()],
        )
        .expect("insert");
}

fn turn_event(place: &Place, id: &str, at: f64, stop: &str, ok: bool) {
    let created = jiff::Timestamp::from_millisecond(at as i64)
        .expect("time")
        .to_string();
    let line = serde_json::json!({"type": "turn.completed", "eventId": id, "turnId": id, "createdAt": created, "ok": ok, "stopReason": stop, "cost": 9.5});
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(place.data.join("events/t2.ndjson"))
        .expect("log");
    writeln!(file, "{line}").expect("append");
}

fn scan(place: &Place, now: f64) -> ScanSummary {
    run_scan(&ScanOptions {
        data_dir: &place.data,
        out: &place.out,
        now,
        queue_wait_ms: None,
        cost_usd: None,
    })
    .expect("scan")
}

fn issue_counts(place: &Place) -> Vec<(String, f64)> {
    let mut counts: Vec<(String, f64)> = store::read_issues(&place.out)
        .values()
        .map(|issue| {
            (
                issue["kind"].as_str().unwrap_or("").to_owned(),
                as_number(issue.get("count")),
            )
        })
        .collect();
    counts.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
    counts
}

#[test]
fn a_scan_counts_each_occurrence_once_across_rescans_and_restarts() {
    let place = place();
    for (n, id) in ["m1", "m2", "m3"].iter().enumerate() {
        failed_tool(
            &place,
            id,
            T0 + n as f64,
            "u1",
            "Bash",
            "Exit code 127\nx: command not found",
        );
    }
    turn_event(&place, "e1", T0 + 10.0, "error", false);
    let first = scan(&place, T0 + DAY);
    assert!(first.scanned);
    assert_eq!(first.records, [3, 1, 0]);
    assert_eq!(
        issue_counts(&place),
        [
            ("cost".into(), 1.0),
            ("retry_loop".into(), 1.0),
            ("tool_error".into(), 3.0),
            ("turn_stop".into(), 1.0)
        ]
    );
    assert!(
        !scan(&place, T0 + DAY + 1.0).scanned,
        "an unchanged data dir is not read again"
    );

    turn_event(&place, "e2", T0 + DAY + 5.0, "max_turns", true);
    let second = scan(&place, T0 + DAY + 10.0);
    assert_eq!(
        second.added, 2,
        "the new turn's stop and cost, nothing counted before"
    );
    assert_eq!(
        store::read_state(&place.out)["logs"]["t2.ndjson"]["hwm"],
        number(T0 + DAY + 5.0)
    );

    // a restart that lost state.json keeps the issues and counts nothing twice
    fs::remove_file(place.out.join(store::STATE_FILE)).expect("drop state");
    let restarted = scan(&place, T0 + DAY + 20.0);
    assert_eq!(restarted.added, 0);
    let before = fs::read_to_string(place.out.join(store::ISSUES_FILE)).expect("issues");
    assert!(before.lines().count() >= 5);
    assert!(
        !before.contains("command not found\\nx"),
        "no tool output is kept"
    );
}

#[test]
fn a_waiting_assignment_rescans_once_it_crosses_the_threshold_without_a_file_change() {
    let place = place();
    let runtime = Connection::open(place.data.join("runtime.db")).expect("runtime");
    runtime
        .execute_batch(&format!(
            "INSERT INTO assignments VALUES ('a1', 'queued', '', 't1');
             INSERT INTO assignment_events (assignment_id, at, kind) VALUES ('a1', {}, 'enqueued');",
            T0 as i64
        ))
        .expect("seed");
    let early = scan(&place, T0 + 60_000.0);
    assert_eq!(early.records, [0, 0, 1]);
    assert_eq!(early.added, 0);
    assert_eq!(
        store::read_state(&place.out)["queueDueAt"],
        number(T0 + DEFAULT_QUEUE_WAIT_MS)
    );
    assert!(!scan(&place, T0 + DEFAULT_QUEUE_WAIT_MS).scanned);
    let late = scan(&place, T0 + DEFAULT_QUEUE_WAIT_MS + 1.0);
    assert!(late.scanned);
    assert_eq!(late.added, 1);
    let issue = &late.touched[0];
    assert_eq!(issue["kind"], "queue_wait");
    assert_eq!(issue["botId"], "b1", "the owner of the assignee thread");
    assert_eq!(issue["title"], "delegated work queued over 300 s");
}

#[test]
fn a_damaged_state_or_issue_line_starts_over_without_failing() {
    let place = place();
    failed_tool(
        &place,
        "m1",
        T0,
        "",
        "mcp__computer__click",
        "Element 0f3a9c2e11 at /tmp/x not found",
    );
    fs::create_dir_all(&place.out).expect("out");
    fs::write(
        place.out.join(store::STATE_FILE),
        r#"{"version":2,"logs":[],"seen":{}}"#,
    )
    .expect("state");
    fs::write(place.out.join(store::ISSUES_FILE), "not json\n").expect("issues");
    let summary = scan(&place, T0 + 1_000.0);
    assert_eq!(summary.added, 1);
    let issue = &summary.touched[0];
    assert_eq!(issue["origin"], "harness");
    assert_eq!(issue["severity"], "high");
    assert_eq!(issue["title"], "Element <id> at <path> not found");
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(place.out.join(store::ISSUES_FILE))
        .expect("issues")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn the_command_line_refuses_like_node() {
    let home = Path::new("/home/someone");
    let env = |_: &str| None;
    let refused = |argv: &[&str]| {
        let argv: Vec<String> = argv.iter().map(|arg| (*arg).to_owned()).collect();
        parse_args(&argv, &env, home)
            .err()
            .map(|(message, _)| message)
    };
    assert_eq!(refused(&["--out"]).as_deref(), Some("--out needs a value"));
    assert_eq!(
        refused(&["--cost", ""]).as_deref(),
        Some("--cost takes a number of 0 or more")
    );
    assert_eq!(
        refused(&["--queue-wait", "-1"]).as_deref(),
        Some("--queue-wait takes a number of 0 or more")
    );
    assert_eq!(
        refused(&["--bogus"]).as_deref(),
        Some("unknown argument \"--bogus\"; see openmausbot sentinel --help")
    );
    assert_eq!(refused(&["--cost", "0x10", "--queue-wait", " 1e1 "]), None);
    assert!(
        js_number_of("1.").eq(&1.0) && js_number_of(".").is_nan() && js_number_of("inf").is_nan()
    );
    assert!(out_refusal(Path::new("/tmp/omb-data/x"), Path::new("/tmp/omb-data")).is_some());
}
