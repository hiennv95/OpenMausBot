//! The Data tab's routes against pinned Node's recorded answers (`verification/data-routes-oracle.mjs`).
#![cfg(all(unix, feature = "data"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use omb_backend::data::load::LoadScope;
use omb_backend::data::routes::router;
use omb_backend::data::tools::DataService;
use regex::Regex;
use serde_json::{Value, json};
use tower::ServiceExt;

const GOLDEN: &str =
    include_str!("../../../verification/baselines/2026-12-24-e9-data-routes/node.json");
const BOT: &str = "fixture-bot";
const SLOW: &str = "SELECT count(*) AS n FROM range(100000000) x, range(100000000) y";

struct Fixture {
    dir: tempfile::TempDir,
    data: Arc<DataService>,
    app: Router,
    frames: Arc<Mutex<Vec<Value>>>,
}

fn fixture(seed: &[&str]) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("bots").join(BOT);
    fs::create_dir_all(&folder).unwrap();
    fs::create_dir(dir.path().join("work")).unwrap();
    let conn = duckdb::Connection::open(folder.join("data.duckdb")).unwrap();
    for sql in seed {
        conn.execute_batch(sql).unwrap();
    }
    drop(conn);
    open(dir)
}

fn open(dir: tempfile::TempDir) -> Fixture {
    let frames = Arc::<Mutex<Vec<Value>>>::default();
    let sent = frames.clone();
    let work = dir.path().join("work");
    let data = Arc::new(
        DataService::new(dir.path().to_owned(), |_| None)
            .with_load_scope(move |_| {
                Some(LoadScope {
                    cwd: work.clone(),
                    roots: vec![work.clone()],
                })
            })
            .with_broadcast(move |frame| sent.lock().unwrap().push(frame)),
    );
    let app = router(data.clone(), |id| id == BOT);
    Fixture {
        dir,
        data,
        app,
        frames,
    }
}

struct Answer {
    status: u16,
    headers: Value,
    body: Value,
}

async fn send(app: Router, method: &str, path: &str, body: String) -> Answer {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .body(Body::from(body))
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    let headers: Value = ["cache-control", "content-type", "x-content-type-options"]
        .into_iter()
        .map(|name| {
            let value = response.headers().get(name);
            (
                name.to_owned(),
                json!(value.map(|value| value.to_str().unwrap())),
            )
        })
        .collect();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    Answer {
        status,
        headers,
        body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    }
}

impl Fixture {
    async fn call(&self, method: &str, rest: &str, body: Value) -> Answer {
        let body = if body.is_null() {
            String::new()
        } else {
            body.to_string()
        };
        let path = format!("/api/bots/{BOT}/data{rest}");
        send(self.app.clone(), method, &path, body).await
    }

    async fn run(&self, body: Value) -> Answer {
        self.call("POST", "/run", body).await
    }

    async fn rows(&self, card: &str) -> Value {
        let page = json!({"cardId": card, "offset": 0, "limit": 10});
        self.call("POST", "/page", page).await.body["rows"].clone()
    }

    async fn card(&self, id: &str) -> Value {
        let sheet = self.call("GET", "", Value::Null).await.body["sheet"].clone();
        let cards = sheet["cards"].as_array().unwrap();
        cards
            .iter()
            .find(|card| card["id"] == id)
            .cloned()
            .unwrap_or_default()
    }

    async fn tool(&self, name: &str, args: Value) -> Value {
        let request = json!({"method": "tools/call", "params": {"name": name, "arguments": args}});
        let answer = self.data.call(BOT, &request, Arc::new(|| true)).await;
        answer.unwrap()["structuredContent"].clone()
    }

    async fn results(&self) -> Value {
        let sql = "SHOW TABLES FROM omb_results";
        self.tool("data_sql", json!({"sql": sql})).await["rows"].clone()
    }

    fn spawn_run(&self, body: Value) -> tokio::task::JoinHandle<Answer> {
        let app = self.app.clone();
        let path = format!("/api/bots/{BOT}/data/run");
        tokio::spawn(async move { send(app, "POST", &path, body.to_string()).await })
    }

    fn stored(&self) -> Value {
        let file = self.dir.path().join("bots").join(BOT).join("sheet.json");
        serde_json::from_slice(&fs::read(file).unwrap()).unwrap()
    }
}

/// Masks times and the random part of an edited card's result table.
fn normalized(value: &Value) -> Value {
    static RESULT: LazyLock<Regex> = LazyLock::new(|| Regex::new("_[0-9a-f]{32}").unwrap());
    match value {
        Value::Object(fields) => fields
            .iter()
            .map(|(key, value)| {
                let value = match key.as_str() {
                    "elapsedMs" => json!(0),
                    "createdAt" | "updatedAt" => json!("<time>"),
                    _ => normalized(value),
                };
                (key.clone(), value)
            })
            .collect(),
        Value::Array(items) => items.iter().map(normalized).collect(),
        Value::String(text) => json!(RESULT.replace_all(text, "_<id>")),
        other => other.clone(),
    }
}

#[tokio::test]
async fn every_answer_matches_pinned_node() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    let seed: Vec<&str> = golden["seed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|sql| sql.as_str().unwrap())
        .collect();
    let at = fixture(&seed);
    let mut different = Vec::new();
    for case in golden["outcomes"].as_array().unwrap() {
        let sent = match &case["sent"] {
            Value::Null => String::new(),
            Value::String(text) => text.clone(),
            long => {
                let part = |index: usize| long["around"][index].as_str().unwrap();
                let count = long["repeat"].as_u64().unwrap() as usize;
                format!("{}{}{}", part(0), "x".repeat(count), part(1))
            }
        };
        at.frames.lock().unwrap().clear();
        let path = format!("/api/bots/{BOT}/data{}", case["path"].as_str().unwrap());
        let method = case["method"].as_str().unwrap();
        let answer = send(at.app.clone(), method, &path, sent).await;
        let observed = json!({
            "status": answer.status, "headers": answer.headers, "answer": normalized(&answer.body),
            "frames": at.frames.lock().unwrap().len(),
        });
        let expected = json!({
            "status": case["status"], "headers": case["headers"], "answer": normalized(&case["answer"]),
            "frames": case["frames"],
        });
        if observed != expected {
            different.push(format!(
                "{}\n  rust {observed}\n  node {expected}",
                case["label"]
            ));
        }
    }
    assert!(different.is_empty(), "{}", different.join("\n"));
    assert_eq!(normalized(&at.stored()), normalized(&golden["stored"]));
    let results = at.results().await;
    assert_eq!(
        json!(results.as_array().unwrap().len()),
        golden["resultTables"],
        "{results}"
    );
}

#[tokio::test]
async fn reading_the_sheet_writes_nothing_and_other_bots_are_not_found() {
    let at = fixture(&[]);
    let sheet = at.call("GET", "", Value::Null).await;
    assert_eq!((sheet.status, &sheet.body["tables"]), (200, &json!([])));
    assert!(at.frames.lock().unwrap().is_empty());
    let folder = at.dir.path().join("bots").join(BOT);
    assert!(!folder.join("sheet.json").exists());
    let other = send(
        at.app.clone(),
        "GET",
        "/api/bots/nobody/data",
        String::new(),
    )
    .await;
    assert_eq!(
        (other.status, other.body),
        (
            404,
            json!({"error": {"code": "source_not_found", "message": "no such bot"}})
        )
    );
    assert!(!at.dir.path().join("bots/nobody").exists());
    for path in ["/api/bots/..%2Fx/data", "/api/bots/a.b/data/page"] {
        let passed = send(at.app.clone(), "GET", path, String::new()).await;
        assert_eq!((passed.status, passed.body), (404, Value::Null), "{path}");
    }
}

#[tokio::test]
async fn a_persons_sql_reads_no_file_outside_the_bots_folders() {
    let at = fixture(&[]);
    let secret = at.dir.path().join("secret.csv");
    fs::write(&secret, "key\nhidden\n").unwrap();
    fs::write(at.dir.path().join("work/ok.csv"), "id\n1\n").unwrap();
    let inside = format!("SELECT * FROM '{}/work/ok.csv'", at.dir.path().display());
    assert_eq!(at.run(json!({"sql": inside})).await.status, 200);
    let outside = format!("SELECT * FROM '{}'", secret.display());
    let refused = at.run(json!({"sql": outside})).await;
    assert_eq!(refused.status, 422);
    assert_eq!(refused.body["error"]["code"], "source_unsupported");
    assert!(!refused.body.to_string().contains("hidden"));
}

#[tokio::test]
async fn raw_vega_lite_and_exports_without_folders_are_refused_and_change_nothing() {
    let at = fixture(&["CREATE TABLE orders AS SELECT 1 AS id"]);
    at.run(json!({"sql": "SELECT * FROM orders"})).await;
    let before = at.stored();
    for (rest, body, status, code) in [
        (
            "/run",
            json!({"cardId": "c_1", "sql": "SELECT 1", "vegaLite": {"mark": "bar"}}),
            503,
            "engine_unavailable",
        ),
        (
            "/export",
            json!({"cardId": "c_1", "format": "csv"}),
            400,
            "invalid_input",
        ),
    ] {
        let refused = at.call("POST", rest, body.clone()).await;
        assert_eq!(refused.status, status, "{body}");
        assert_eq!(refused.body["error"]["code"], code);
    }
    assert_eq!(at.stored(), before);
    assert_eq!(fs::read_dir(at.dir.path().join("work")).unwrap().count(), 0);
}

#[tokio::test]
async fn a_newer_live_edit_and_a_closed_request_end_the_older_statement() {
    let at = fixture(&[]);
    at.run(json!({"sql": "SELECT 1 AS n"})).await;
    let older = at.spawn_run(json!({"cardId": "c_1", "sql": SLOW, "live": true}));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let started = Instant::now();
    let newer = json!({"cardId": "c_1", "sql": "SELECT 9 AS n", "live": true});
    assert_eq!(at.run(newer).await.status, 200);
    let older = older.await.unwrap();
    assert_eq!(
        (older.status, &older.body["error"]["code"]),
        (409, &json!("cancelled"))
    );
    assert_eq!(at.rows("c_1").await, json!([[9]]));
    let good = at.card("c_1").await;

    let closed = at.spawn_run(json!({"cardId": "c_1", "sql": SLOW, "live": true}));
    tokio::time::sleep(Duration::from_millis(300)).await;
    closed.abort();
    // The page waits for the abandoned statement's turn to end.
    assert_eq!(at.rows("c_1").await, json!([[9]]));
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(at.card("c_1").await, good);
    let only = json!([[good["result"]]]);
    let until = Instant::now() + Duration::from_secs(5);
    while at.results().await != only && Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(at.results().await, only);
}

#[tokio::test]
async fn cancelling_and_deleting_end_a_cards_run() {
    let at = fixture(&[]);
    let running = at.spawn_run(json!({"sql": SLOW, "title": "Slow"}));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let cancelled = at
        .call("POST", "/cancel", json!({"cardId": "c_1"}))
        .await
        .body;
    assert_eq!(cancelled["card"]["error"]["code"], "cancelled");
    let ended = running.await.unwrap();
    assert_eq!(
        (ended.status, &ended.body["error"]["code"]),
        (409, &json!("cancelled"))
    );
    let card = at.card("c_1").await;
    assert_eq!(
        (&card["status"], &card["error"]["code"]),
        (&json!("failed"), &json!("cancelled"))
    );

    let running = at.spawn_run(json!({"cardId": "c_1", "sql": SLOW}));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(at.card_status_while_running("c_1"), "running");
    let deleted = at.call("DELETE", "/cards/c_1", Value::Null).await;
    assert_eq!((deleted.status, deleted.body), (200, json!({"ok": true})));
    assert_eq!(running.await.unwrap().status, 409);
    assert_eq!(at.stored()["cards"], json!([]));
    assert_eq!(at.results().await, json!([]));
}

impl Fixture {
    fn card_status_while_running(&self, id: &str) -> String {
        let stored = self.stored();
        let cards = stored["cards"].as_array().unwrap();
        let card = cards.iter().find(|card| card["id"] == id).unwrap();
        card["status"].as_str().unwrap().to_owned()
    }
}

#[tokio::test]
async fn the_tab_answers_while_the_bot_runs_a_long_statement() {
    let at = fixture(&["CREATE TABLE orders AS SELECT 1 AS id"]);
    at.call("GET", "", Value::Null).await;
    let stop = Arc::new(AtomicUsize::new(0));
    let bot = {
        let (data, stop) = (at.data.clone(), stop.clone());
        tokio::spawn(async move {
            let args = json!({"sql": SLOW});
            let request =
                json!({"method": "tools/call", "params": {"name": "data_sql", "arguments": args}});
            let active = Arc::new(move || stop.load(Ordering::SeqCst) == 0);
            data.call(BOT, &request, active).await
        })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    let page = json!({"table": "orders", "offset": 0, "limit": 10});
    let waited = tokio::time::timeout(Duration::from_secs(5), at.call("POST", "/page", page)).await;
    assert!(!bot.is_finished(), "the bot's statement ended early");
    stop.store(1, Ordering::SeqCst);
    assert_eq!(waited.expect("the page waited").body["rows"], json!([[1]]));
    assert!(bot.await.unwrap().is_err());
}

#[tokio::test]
async fn a_call_that_gives_up_waiting_leaves_the_running_statement_alone() {
    let at = fixture(&[]);
    at.call("GET", "", Value::Null).await;
    let running = {
        let data = at.data.clone();
        tokio::spawn(async move {
            let sql = "SELECT count(*)::VARCHAR AS n FROM range(8000) x, range(8000) y WHERE x.range + y.range >= 0";
            let request = json!({"method": "tools/call", "params": {"name": "data_sql", "arguments": {"sql": sql}}});
            data.call(BOT, &request, Arc::new(|| true)).await
        })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    let waiting = {
        let data = at.data.clone();
        tokio::spawn(async move {
            let request = json!({"method": "tools/call", "params": {"name": "data_describe", "arguments": {}}});
            data.call(BOT, &request, Arc::new(|| false)).await
        })
    };
    let dropped = {
        let data = at.data.clone();
        tokio::spawn(async move {
            let request = json!({"method": "tools/call", "params": {"name": "data_describe", "arguments": {}}});
            data.call(BOT, &request, Arc::new(|| true)).await
        })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !running.is_finished(),
        "the statement was too short to test"
    );
    dropped.abort();
    assert!(waiting.await.unwrap().is_err());
    let answer = running.await.unwrap().unwrap();
    assert_eq!(
        answer["structuredContent"]["rows"],
        json!([["64000000"]]),
        "{answer}"
    );
}

#[tokio::test]
async fn cards_survive_a_restart_and_a_cut_run_is_failed() {
    let at = fixture(&[]);
    at.run(json!({"sql": "SELECT 5 AS n", "title": "Five"}))
        .await;
    let Fixture { dir, data, app, .. } = at;
    drop((data, app));
    let file: PathBuf = Path::new(dir.path())
        .join("bots")
        .join(BOT)
        .join("sheet.json");
    let mut stored: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    let mut cut = stored["cards"][0].clone();
    cut["id"] = json!("c_2");
    cut["status"] = json!("running");
    cut["result"] = Value::Null;
    stored["cards"].as_array_mut().unwrap().push(cut);
    fs::write(&file, stored.to_string()).unwrap();
    let at = open(dir);
    assert_eq!(at.rows("c_1").await, json!([[5]]));
    let card = at.card("c_2").await;
    assert_eq!(
        (&card["status"], &card["error"]["code"]),
        (&json!("failed"), &json!("cancelled"))
    );
    let next = at.run(json!({"sql": "SELECT 6 AS n"})).await;
    assert_eq!(next.body["card"]["id"], "c_3");
}

#[tokio::test]
async fn the_oldest_card_that_is_not_pinned_makes_room() {
    let at = fixture(&[]);
    for _ in 0..200 {
        at.run(json!({"sql": "SELECT 1 AS n"})).await;
    }
    at.call("PATCH", "/cards/c_1", json!({"pinned": true}))
        .await;
    at.run(json!({"sql": "SELECT 2 AS n"})).await;
    let stored = at.stored();
    let cards = stored["cards"].as_array().unwrap();
    let ids: Vec<&str> = cards
        .iter()
        .filter_map(|card| card["id"].as_str())
        .collect();
    assert_eq!(
        (ids.len(), &ids[..2], ids[199]),
        (200, &["c_1", "c_3"][..], "c_201")
    );
    let gone = at
        .tool("data_describe", json!({"target": "omb_results.c_2"}))
        .await;
    assert_eq!(gone["code"], "table_not_found");
}
