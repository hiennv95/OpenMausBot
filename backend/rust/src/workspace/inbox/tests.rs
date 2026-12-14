use super::*;
use serde_json::{Value, json};
use std::{fs, os::unix::fs::symlink, process::Command};

const NOW: f64 = 1_800_000_000_000.0;
const DAY: f64 = 24.0 * 60.0 * 60_000.0;

const PINNED: &str = r#"
import { pathToFileURL } from "node:url";
import { join } from "node:path";
const [root, dataDir] = process.argv.slice(1);
const { createPlaceInbox } = await import(pathToFileURL(join(root, "server/host/place-inbox.ts")));
const inbox = createPlaceInbox({
  dataDir,
  store: {
    groupByThread: () => undefined, taskByThread: () => undefined, bot: () => undefined,
    messagesFor: () => [], newestMessageId: () => undefined, onChange: () => () => {},
  },
  openCards: () => [],
  viewer: () => ({ kind: "owner" }),
  sees: () => true,
});
console.log(JSON.stringify(inbox.view({}).rows));
"#;

fn pinned_rows(directory: &std::path::Path) -> Value {
    let output = Command::new("node")
        .arg("--input-type=module")
        .args(["--eval", PINNED])
        .arg(crate::test_upstream::root())
        .arg(directory)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[derive(Default)]
struct Fake {
    threads: Vec<(String, Vec<Value>)>,
}

impl Fake {
    fn with(mut self, thread: &str, rows: Vec<Value>) -> Self {
        self.threads.push((thread.to_owned(), rows));
        self
    }

    fn rows(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.threads
            .iter()
            .flat_map(|(thread, rows)| rows.iter().map(move |row| (thread.as_str(), row)))
    }
}

impl InboxMessages for Fake {
    fn open_cards(&mut self) -> io::Result<Vec<OpenCard>> {
        let mut cards: Vec<OpenCard> = self
            .rows()
            .filter(|(_, row)| {
                let card = &row["card"];
                row["kind"] == "options"
                    && !card["requestId"].is_null()
                    && card["answered"].is_null()
                    && !truthy(card.get("dismissed"))
                    && !truthy(card.get("expired"))
                    && row["inbox"].is_null()
            })
            .map(|(thread, row)| OpenCard {
                thread: thread.to_owned(),
                id: string(row.get("id")),
                at: row["at"].as_u64().map(Into::into),
                card: Some(row["card"].to_string()),
                from_bot: row["from"]["botId"].as_str().map(str::to_owned),
                copy_of: row["automation"]["copyOf"].as_str().map(str::to_owned),
            })
            .collect();
        cards.sort_by_key(|card| card.at.as_ref().and_then(Number::as_u64));
        Ok(cards)
    }

    fn threads_with_cards_since(&mut self, since: f64) -> io::Result<Vec<String>> {
        let mut threads: Vec<String> = self
            .rows()
            .filter(|(_, row)| number(row.get("at")) >= since)
            .filter(|(_, row)| {
                matches!(
                    row["kind"].as_str(),
                    Some("secret" | "signin" | "connector" | "options")
                ) || row["automation"].get("needsYou").is_some()
            })
            .map(|(thread, _)| thread.to_owned())
            .collect();
        threads.sort();
        threads.dedup();
        Ok(threads)
    }

    fn tool_cards(&mut self, tools: &[&str]) -> io::Result<Vec<ToolCard>> {
        Ok(self
            .rows()
            .filter_map(|(thread, row)| {
                let tool = row["card"]["tool"].as_str()?;
                tools.contains(&tool).then(|| ToolCard {
                    thread: thread.to_owned(),
                    id: string(row.get("id")),
                    tool: tool.to_owned(),
                })
            })
            .collect())
    }

    fn thread(&mut self, thread: &str) -> io::Result<Thread> {
        let rows = self
            .threads
            .iter()
            .find(|(id, _)| id == thread)
            .map(|(_, rows)| rows.clone())
            .unwrap_or_default();
        let leaf = rows.last().map(|row| string(row.get("id")));
        Ok(Thread::new(rows, leaf))
    }

    fn newest_message_id(&mut self, thread: &str) -> io::Result<Option<String>> {
        Ok(self
            .threads
            .iter()
            .find(|(id, _)| id == thread)
            .and_then(|(_, rows)| rows.last())
            .map(|row| string(row.get("id"))))
    }
}

fn line(id: &str, thread: &str, kind: &str, at: f64) -> Value {
    json!({ "id": id, "botId": "bot", "threadId": thread, "kind": kind, "from": "Bea", "text": id, "at": at as i64 })
}

fn inbox(lines: Vec<Value>, seen: &[&str]) -> Inbox {
    let bots = [
        json!({ "id": "bot", "name": "Bea", "threadId": "main", "tasks": [
            { "threadId": "main", "title": "Main" },
            { "threadId": "work", "title": "Work" },
            { "threadId": "untitled" },
            { "threadId": "closed", "title": "Closed", "closedBy": { "name": "Ann" } },
        ] }),
        json!({ "id": "other", "name": "Otto", "threadId": "other-main", "tasks": [] }),
    ];
    let groups = [
        json!({ "id": "room", "name": "Room", "threadId": "room-main", "tasks": [
        { "threadId": "room-main" }, { "threadId": "room-closed", "closedBy": { "name": "Ann" } },
    ] }),
    ];
    let durable = DurableInbox::decode(
        &serde_json::to_vec(&json!({ "version": 1, "lines": lines, "seenAsks": seen })).unwrap(),
    )
    .unwrap();
    Inbox {
        durable,
        roster: Roster::new(&bots, &groups),
    }
}

fn question(id: &str, at: f64, extra: Value) -> Value {
    let mut row = json!({ "id": id, "at": at as i64, "role": "bot", "kind": "options",
        "card": { "title": "Your bot has a question", "subtitle": format!("  {id}?  "), "options": [], "requestId": format!("request-{id}") } });
    if let (Some(row), Value::Object(extra)) = (row.as_object_mut(), extra) {
        row.extend(extra);
    }
    row
}

fn user(id: &str, at: f64, extra: Value) -> Value {
    let mut row = json!({ "id": id, "at": at as i64, "role": "user", "kind": "text", "text": id });
    if let (Some(row), Value::Object(extra)) = (row.as_object_mut(), extra) {
        row.extend(extra);
    }
    row
}

fn ids(rows: &[Map<String, Value>]) -> Vec<&str> {
    rows.iter().map(|row| row["id"].as_str().unwrap()).collect()
}

fn find<'a>(rows: &'a [Map<String, Value>], id: &str) -> &'a Map<String, Value> {
    rows.iter().find(|row| row["id"] == id).unwrap()
}

#[test]
fn durable_lines_keep_guests_out_and_settle_by_tab() {
    let mut guest = line("guest", "work", "notice", NOW);
    guest["guest"] = json!("visitor");
    let mut handed = line("handed", "work", "result", NOW);
    handed["workingFor"] = json!({ "botId": "other", "name": "Otto" });
    handed["job"] = json!("asking-thread");
    let mut current = handed.clone();
    current["id"] = json!("current-result");
    current["job"] = json!("work");
    let mut read_work = line("read-work", "work", "result", NOW - 1.0);
    read_work["seen"] = json!(true);
    let mut read_notice = line("read-notice", "work", "notice", NOW - 2.0);
    read_notice["seen"] = json!(true);
    let mut done = line("done", "work", "message", NOW - 3.0);
    done["done"] = json!(true);
    let answered = line("answered", "work", "message", NOW - 4.0);
    let mut awaiting = line("awaiting", "room-main", "message", NOW - 5.0);
    awaiting["untilReply"] = json!(true);
    awaiting["groupId"] = json!("room");
    let mut replied = awaiting.clone();
    replied["id"] = json!("replied");
    let inbox = inbox(
        vec![
            guest,
            handed,
            current,
            read_work,
            read_notice,
            done,
            answered,
            awaiting,
            replied,
        ],
        &[],
    );
    let mut messages = Fake::default()
        .with(
            "work",
            vec![
                user("u1", NOW - 4.0, json!({ "peerAsk": true })),
                user("u2", NOW - 4.0, json!({})),
            ],
        )
        .with(
            "room-main",
            vec![user("r1", NOW, json!({ "replyToId": "replied" }))],
        );
    let rows = inbox.view(&mut messages, NOW).unwrap();
    let tabs: Vec<(&str, &Value)> = rows
        .iter()
        .map(|row| (row["id"].as_str().unwrap(), &row["tab"]))
        .collect();
    assert_eq!(
        tabs,
        [
            ("current-result", &json!("info")),
            ("read-notice", &json!("info")),
            ("awaiting", &json!("info")),
            ("read-work", &json!("done")),
            ("done", &json!("done")),
            ("answered", &json!("done")),
            ("replied", &json!("done")),
        ]
    );
    let result = find(&rows, "current-result");
    assert_eq!(
        result["workingFor"],
        json!({ "botId": "other", "name": "Otto" })
    );
    assert_eq!(result["origin"]["messageId"], "u2");
    assert!(result.get("replies").is_none());
    let awaiting = find(&rows, "awaiting");
    assert_eq!(
        awaiting["origin"],
        json!({ "botId": "bot", "threadId": "room-main", "title": "Room", "groupId": "room", "messageId": "awaiting" })
    );
    assert_eq!(awaiting["replies"], true);
    assert_eq!(rows.iter().filter(|row| counts_for_you(row)).count(), 1);
}

#[test]
fn titles_fall_back_from_room_to_task_to_bot_and_text_is_clipped() {
    let mut long = line("long", "untitled", "notice", NOW);
    long["text"] = json!(format!(" {} ", "x".repeat(1_998)));
    let inbox = inbox(
        vec![
            long,
            line("task", "work", "notice", NOW - 1.0),
            line("gone", "nowhere", "notice", NOW - 2.0),
            json!({ "id": "stranger", "botId": "nobody", "threadId": "nowhere", "kind": "notice", "from": "", "text": "", "at": (NOW - 3.0) as i64 }),
        ],
        &[],
    );
    let rows = inbox.view(&mut Fake::default(), NOW).unwrap();
    let titles: Vec<&Value> = rows.iter().map(|row| &row["origin"]["title"]).collect();
    assert_eq!(
        titles,
        [&json!("Bea"), &json!("Work"), &json!("Bea"), &json!("")]
    );
    assert_eq!(find(&rows, "long")["text"], "x".repeat(1_998));
    assert!(find(&rows, "gone")["origin"].get("messageId").is_none());
}

#[test]
fn open_questions_follow_the_conversation_and_its_owner() {
    let inbox = inbox(vec![], &["q-work"]);
    let mut messages = Fake::default()
        .with("work", vec![question("q-work", NOW - 10.0, json!({ "from": { "botId": "other" } }))])
        .with("main", vec![question("q-main", NOW - 9.0, json!({})), user("later", NOW - 8.0, json!({}))])
        .with("room-main", vec![
            question("q-room", NOW - 7.0, json!({ "from": { "botId": "bot", "name": "Bea" } })),
            user("chat", NOW - 6.0, json!({ "text": "@Beatrice?" })),
        ])
        .with("closed", vec![question("q-closed", NOW - 5.0, json!({}))])
        .with("room-closed", vec![question("q-room-closed", NOW - 5.0, json!({}))])
        .with("orphan", vec![question("q-orphan", NOW - 5.0, json!({}))])
        .with("untitled", vec![
            question("q-peer", NOW - 4.0, json!({ "card": { "requestId": "peer", "tool": "ask_bot" } })),
            question("q-computer", NOW - 4.0, json!({ "card": { "requestId": "pc", "tool": "use_your_computer" } })),
            question("q-quota", NOW - 4.0, json!({ "card": { "requestId": "quota", "quotaSwitch": true } })),
        ])
        .with("unowned", vec![question("q-unowned-peer", NOW - 3.0, json!({ "from": { "botId": "bot" }, "card": { "requestId": "x", "tool": "post_to_room" } }))]);
    let rows = inbox.view(&mut messages, NOW).unwrap();
    assert_eq!(ids(&rows), ["q-unowned-peer", "q-room", "q-work"]);
    let work = find(&rows, "q-work");
    assert_eq!(work["from"], json!({ "name": "Otto", "botId": "other" }));
    assert_eq!(
        work["origin"],
        json!({ "botId": "other", "threadId": "work", "title": "Otto", "messageId": "q-work" })
    );
    assert_eq!(
        (&work["text"], &work["unread"], &work["tab"]),
        (&json!("q-work?"), &json!(false), &json!("needs-you"))
    );
    assert_eq!(find(&rows, "q-room")["origin"]["groupId"], "room");
    assert_eq!(rows.iter().filter(|row| counts_for_you(row)).count(), 3);
}

#[test]
fn cards_left_open_rest_on_the_person_within_the_window() {
    let inbox = inbox(vec![], &[]);
    let secret = json!({ "id": "secret", "at": (NOW - DAY) as i64, "role": "bot", "kind": "secret", "secret": { "label": "API key" } });
    let stale = json!({ "id": "stale", "at": (NOW - 8.0 * DAY) as i64, "role": "bot", "kind": "connector", "connector": { "label": "Gmail", "resumeKey": "k" } });
    let routine = json!({ "id": "routine", "at": (NOW - 2.0) as i64, "role": "bot", "kind": "text", "text": "Done.\n\nShip it?",
        "automation": { "routineId": "r", "needsYou": true } });
    let mut messages = Fake::default()
        .with("main", vec![secret])
        .with("work", vec![stale])
        .with(
            "untitled",
            vec![question("asked", NOW - 3.0, json!({})), routine],
        )
        .with(
            "room-main",
            vec![question(
                "copy",
                NOW - 1.0,
                json!({ "from": { "botId": "bot" }, "automation": { "copyOf": "asked" } }),
            )],
        );
    let rows = inbox.view(&mut messages, NOW).unwrap();
    assert_eq!(ids(&rows), ["routine", "asked", "secret"]);
    assert_eq!(
        find(&rows, "secret")["secret"],
        json!({ "label": "API key" })
    );
    assert_eq!(find(&rows, "routine")["text"], "Ship it?");
    assert!(find(&rows, "routine").get("card").is_none());
}

#[test]
fn the_view_keeps_active_rows_first_and_stops_at_its_limit() {
    let mut lines: Vec<Value> = (0..VIEW_ROWS)
        .map(|at| {
            let mut settled = line(&format!("done-{at}"), "work", "notice", NOW + at as f64);
            settled["done"] = json!(true);
            settled
        })
        .collect();
    lines.push(line("oldest-active", "work", "notice", NOW - 1.0));
    let rows = inbox(lines, &[]).view(&mut Fake::default(), NOW).unwrap();
    assert_eq!(rows.len(), VIEW_ROWS);
    assert_eq!(rows[0]["id"], "oldest-active");
    assert_eq!(rows[1]["id"], format!("done-{}", VIEW_ROWS - 1));
}

#[test]
fn pinned_node_reads_the_same_durable_lines() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let lease = WorkspaceLease::acquire(dir.path())?;
    let mut owned = line("owner", "former-thread", "message", 1_765_000_000_000.0);
    owned["from"] = json!("🐭".repeat(NAME_CHARS));
    owned["untilReply"] = json!(true);
    owned["groupId"] = json!("room");
    owned["ignored"] = json!({ "private": "not part of the line" });
    let mut guest = line("guest", "former-thread", "notice", 1_765_000_000_001.0);
    guest["guest"] = json!("a");
    let mut seen = line("seen", "former-thread", "result", 1_765_000_000_002.0);
    seen["seen"] = json!(true);
    let mut legacy = line("legacy-handoff-result", "former-thread", "result", 1.0);
    legacy["workingFor"] = json!({ "botId": "parent", "name": "Parent" });
    legacy["job"] = json!("asking-thread");
    let source = serde_json::to_vec(&json!({
        "version": 1.0, "seenAsks": ["seen", "seen"], "lines": [owned, guest, seen, legacy],
    }))?;
    fs::write(dir.path().join(FILE), &source)?;
    let roster = Roster::new(&[], &[]);
    let inbox = Inbox::load(&lease, roster);
    let rows = inbox.view(&mut Fake::default(), NOW)?;
    assert_eq!(json!(rows), pinned_rows(dir.path()));
    assert_eq!(ids(&rows), ["owner", "seen"]);
    assert_eq!(fs::read(dir.path().join(FILE))?, source);
    Ok(())
}

#[test]
fn malformed_excessive_and_non_regular_files_list_no_lines() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let lease = WorkspaceLease::acquire(dir.path())?;
    let path = dir.path().join(FILE);
    assert!(DurableInbox::read(&lease)?.is_none());
    let mut attendee = line("owner", "t", "notice", 1.0);
    attendee["guest"] = Value::Null;
    let mut too_long = line("owner", "t", "notice", 1.0);
    too_long["id"] = json!("🐭".repeat(ID_CHARS + 1));
    for input in [
        json!({"version": 2, "lines": [], "seenAsks": []}),
        json!({"version": 1, "lines": [attendee], "seenAsks": []}),
        json!({"version": 1, "lines": [too_long], "seenAsks": []}),
        json!({"version": 1, "lines": [], "seenAsks": vec!["dup"; MAX_ROWS + 1]}),
        json!({"version": 1, "lines": vec![line("many", "t", "notice", 1.0); MAX_ROWS + 1], "seenAsks": []}),
    ] {
        fs::write(&path, input.to_string())?;
        assert_eq!(
            DurableInbox::read(&lease).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(pinned_rows(dir.path()), json!([]));
        assert!(
            Inbox::load(&lease, Roster::new(&[], &[]))
                .view(&mut Fake::default(), NOW)?
                .is_empty()
        );
    }
    fs::write(&path, b"{")?;
    assert_eq!(
        DurableInbox::read(&lease).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    fs::File::options()
        .write(true)
        .open(&path)?
        .set_len(MAX_BYTES as u64 + 1)?;
    assert_eq!(
        DurableInbox::read(&lease).unwrap_err().kind(),
        io::ErrorKind::FileTooLarge
    );
    fs::remove_file(&path)?;
    fs::create_dir(&path)?;
    assert_eq!(
        DurableInbox::read(&lease).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    fs::remove_dir(&path)?;
    symlink("elsewhere", &path)?;
    assert!(DurableInbox::read(&lease).is_err());
    Ok(())
}
