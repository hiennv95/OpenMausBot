//! Chart cards, `data_show`, `data_export` and deleting a bot's data against pinned Node's recorded answers
//! (`verification/data-charts-oracle.mjs`), and the budget that closes idle databases.
#![cfg(all(unix, feature = "data"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use omb_backend::data::chart::compile_chart;
use omb_backend::data::engine::{BotDb, Column, ReadRoot};
use omb_backend::data::load::LoadScope;
use omb_backend::data::routes::router;
use omb_backend::data::tools::DataService;
use regex::Regex;
use serde_json::{Value, json};
use tower::ServiceExt;

const GOLDEN: &str = include_str!("../../../verification/baselines/2026-12-24-e9-charts/node.json");
const BOT: &str = "fixture-bot";

static NODE: LazyLock<Value> = LazyLock::new(|| serde_json::from_str(GOLDEN).unwrap());

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    data: Arc<DataService>,
    app: Router,
    frames: Arc<AtomicUsize>,
}

fn service(root: &Path) -> DataService {
    let work = root.join("work");
    let exports = root.join("exports");
    DataService::new(root.to_owned(), |_| None)
        .with_load_scope(move |_| {
            Some(LoadScope {
                cwd: work.clone(),
                roots: vec![work.clone()],
            })
        })
        .with_export_roots({
            let work = root.join("work");
            move |_| vec![exports.clone(), work.clone()]
        })
}

fn fixture(seed: &[&str], configure: impl FnOnce(DataService) -> DataService) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let folder = root.join("bots").join(BOT);
    for path in [&folder, &root.join("work"), &root.join("exports")] {
        fs::create_dir_all(path).unwrap();
    }
    let conn = duckdb::Connection::open(folder.join("data.duckdb")).unwrap();
    for sql in seed {
        conn.execute_batch(sql).unwrap();
    }
    drop(conn);
    let frames = Arc::new(AtomicUsize::new(0));
    let counted = frames.clone();
    let data = Arc::new(configure(service(&root)).with_broadcast(move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
    }));
    let app = router(data.clone(), |id| id == BOT);
    Fixture {
        _dir: dir,
        root,
        data,
        app,
        frames,
    }
}

fn seed() -> Vec<&'static str> {
    NODE["seed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|sql| sql.as_str().unwrap())
        .collect()
}

impl Fixture {
    async fn tool(&self, name: &str, args: Value) -> Value {
        let request = json!({"method": "tools/call", "params": {"name": name, "arguments": args}});
        self.data
            .call(BOT, &request, Arc::new(|| true))
            .await
            .unwrap()
    }

    async fn http(&self, method: &str, rest: &str, body: Option<&Value>) -> (u16, Value) {
        let request = Request::builder()
            .method(method)
            .uri(format!("/api/bots/{BOT}/data{rest}"))
            .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
            .unwrap();
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status().as_u16();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    fn mask(&self, value: &Value) -> Value {
        let root = self.root.to_string_lossy().into_owned();
        serde_json::from_str(&value.to_string().replace(&root, "<root>")).unwrap()
    }

    /// The exported file as the oracle records it: csv as text, parquet as rows.
    fn file(&self, answer: &Value) -> Value {
        let Some(path) = answer.get("path").and_then(Value::as_str) else {
            return Value::Null;
        };
        if path.ends_with(".csv") {
            return json!(fs::read_to_string(path).unwrap());
        }
        let reader = tempfile::tempdir().unwrap();
        let parent = Path::new(path).parent().unwrap().to_owned();
        let db = BotDb::open(reader.path(), &[], &[ReadRoot::Directory(parent)]).unwrap();
        let sql = format!("SELECT * FROM read_parquet('{path}')");
        json!(db.run(&sql, usize::MAX).unwrap().rows)
    }
}

/// Masks times, elapsed milliseconds and the random part of an edited card's result table.
fn normalized(value: &Value) -> Value {
    static RESULT: LazyLock<Regex> = LazyLock::new(|| Regex::new("_[0-9a-f]{32}").unwrap());
    static ELAPSED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""elapsedMs":\d+"#).unwrap());
    static TIME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#""(createdAt|updatedAt)":"[^"]*""#).unwrap());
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
        Value::String(text) => {
            let text = RESULT.replace_all(text, "_<id>");
            let text = ELAPSED.replace_all(&text, "\"elapsedMs\":0");
            json!(TIME.replace_all(&text, "\"$1\":\"<time>\""))
        }
        other => other.clone(),
    }
}

fn columns() -> Vec<Column> {
    NODE["columns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|column| Column {
            name: column["name"].as_str().unwrap().to_owned(),
            ty: column["type"].as_str().unwrap().to_owned(),
        })
        .collect()
}

#[test]
fn compiled_charts_match_pinned_node() {
    let columns = columns();
    let mut different = Vec::new();
    for case in NODE["compiled"].as_array().unwrap() {
        let from = case["from"].as_str().unwrap();
        let observed = match compile_chart(&case["spec"], &columns, from) {
            Ok(compiled) => {
                json!({"compiled": {"sql": compiled.sql, "vegaLite": compiled.vega_lite, "reduction": compiled.reduction}})
            }
            Err(error) => json!({"error": error.to_value()}),
        };
        let expected = match case.get("compiled") {
            Some(compiled) => json!({"compiled": compiled}),
            None => json!({"error": case["error"]}),
        };
        if observed != expected {
            different.push(format!(
                "{}\n  rust {observed}\n  node {expected}",
                case["label"]
            ));
        }
    }
    assert!(different.is_empty(), "{}", different.join("\n"));
}

#[tokio::test]
async fn shows_exports_and_routes_match_pinned_node() {
    let at = fixture(&seed(), |data| data);
    let root = at.root.to_string_lossy().into_owned();
    let work = at.root.join("work").to_string_lossy().into_owned();
    let mut different = Vec::new();
    for case in NODE["tools"].as_array().unwrap() {
        let args: Value = serde_json::from_str(
            &case["args"]
                .to_string()
                .replace("<work>", &work)
                .replace("<root>", &root),
        )
        .unwrap();
        let before = at.frames.load(Ordering::SeqCst);
        let result = at.tool(case["name"].as_str().unwrap(), args).await;
        let observed = json!({
            "result": normalized(&at.mask(&result)),
            "file": at.mask(&at.file(&result["structuredContent"])),
            "frames": at.frames.load(Ordering::SeqCst) - before,
        });
        let expected = json!({
            "result": normalized(&case["result"]), "file": case["file"], "frames": case["frames"],
        });
        if observed != expected {
            different.push(format!(
                "{}\n  rust {observed}\n  node {expected}",
                case["label"]
            ));
        }
    }
    for case in NODE["outcomes"].as_array().unwrap() {
        let before = at.frames.load(Ordering::SeqCst);
        let (status, answer) = at
            .http(
                case["method"].as_str().unwrap(),
                case["path"].as_str().unwrap(),
                case.get("body"),
            )
            .await;
        let observed = json!({
            "status": status,
            "answer": normalized(&at.mask(&answer)),
            "file": at.mask(&at.file(&answer)),
            "frames": at.frames.load(Ordering::SeqCst) - before,
        });
        let expected = json!({
            "status": case["status"], "answer": normalized(&case["answer"]), "file": case["file"], "frames": case["frames"],
        });
        if observed != expected {
            different.push(format!(
                "{}\n  rust {observed}\n  node {expected}",
                case["label"]
            ));
        }
    }
    assert!(different.is_empty(), "{}", different.join("\n"));

    let sql = "SHOW TABLES FROM omb_results";
    let tables =
        at.tool("data_sql", json!({"sql": sql})).await["structuredContent"]["rows"].clone();
    let names: Vec<Value> = tables
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row[0].clone())
        .collect();
    assert_eq!(normalized(&json!(names)), normalized(&NODE["resultTables"]));
    let listed = |dir: &str| {
        let mut names: Vec<String> = walk(&at.root.join(dir), &at.root.join(dir));
        names.sort();
        names
    };
    assert_eq!(
        json!({"exports": listed("exports"), "work": listed("work")}),
        NODE["exported"]
    );

    at.data.delete_bot(BOT).unwrap();
    let folder = at.root.join("bots").join(BOT);
    let left: Vec<String> = fs::read_dir(&folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(json!(left), NODE["leftAfterDelete"]);
    let sheet = at.http("GET", "", None).await.1;
    assert_eq!(sheet["sheet"]["cards"], json!([]));
    assert_eq!(sheet["tables"], json!([]));
}

fn walk(dir: &Path, base: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        out.push(
            path.strip_prefix(base)
                .unwrap()
                .to_string_lossy()
                .into_owned(),
        );
        if path.is_dir() {
            out.extend(walk(&path, base));
        }
    }
    out
}

#[tokio::test]
async fn raw_specs_pictures_and_xlsx_are_refused_and_change_nothing() {
    let at = fixture(&seed(), |data| data);
    let chart = json!({"kind": "chart", "table": "sales", "chart": {"type": "bar", "x": "region"}});
    assert!(at.tool("data_show", chart).await.get("isError").is_none());
    let sheet = |at: &Fixture| {
        let file = at.root.join("bots").join(BOT).join("sheet.json");
        normalized(&serde_json::from_slice::<Value>(&fs::read(file).unwrap()).unwrap())
    };
    let before = (sheet(&at), at.frames.load(Ordering::SeqCst));
    let raw = json!({"mark": "bar", "encoding": {"x": {"field": "region"}}});
    let shown = at
        .tool(
            "data_show",
            json!({"kind": "chart", "table": "sales", "vegaLite": raw}),
        )
        .await;
    assert_eq!(shown["structuredContent"]["code"], "engine_unavailable");
    let edited = at
        .tool(
            "data_show",
            json!({"id": "c_1", "table": "sales", "vegaLite": raw}),
        )
        .await;
    assert_eq!(edited["structuredContent"]["code"], "engine_unavailable");
    let (status, answer) = at
        .http(
            "POST",
            "/run",
            Some(&json!({"sql": "SELECT 1", "vegaLite": raw})),
        )
        .await;
    assert_eq!(
        (status, answer["error"]["code"].clone()),
        (503, json!("engine_unavailable"))
    );
    for format in ["png", "svg"] {
        let picture = at
            .tool("data_export", json!({"id": "c_1", "format": format}))
            .await;
        assert_eq!(picture["structuredContent"]["code"], "engine_unavailable");
    }
    let (status, _) = at.http("GET", "/cards/c_1/image", None).await;
    assert_eq!(status, 503);
    let xlsx = at
        .tool("data_export", json!({"table": "sales", "format": "xlsx"}))
        .await;
    assert_eq!(xlsx["structuredContent"]["code"], "engine_unavailable");
    let (status, _) = at
        .http(
            "POST",
            "/export",
            Some(&json!({"table": "sales", "format": "xlsx"})),
        )
        .await;
    assert_eq!(status, 503);
    assert_eq!((sheet(&at), at.frames.load(Ordering::SeqCst)), before);
    assert_eq!(
        walk(&at.root.join("exports"), &at.root),
        Vec::<String>::new()
    );
}

#[tokio::test]
async fn an_export_never_writes_outside_its_folders_even_through_a_link() {
    let at = fixture(&seed(), |data| data);
    let outside = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(outside.path(), at.root.join("exports").join("link")).unwrap();
    let refused = at
        .tool(
            "data_export",
            json!({"table": "sales", "format": "csv", "path": "link/out.csv"}),
        )
        .await;
    assert_eq!(refused["structuredContent"]["code"], "invalid_input");
    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
    let staged = at.root.join("bots").join(BOT).join("data-tmp");
    let left = fs::read_dir(&staged).map_or(0, |entries| {
        entries
            .filter(|entry| {
                entry
                    .as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("omb-export-")
            })
            .count()
    });
    assert_eq!(left, 0);
}

#[tokio::test]
async fn an_idle_database_is_closed_and_opens_again_on_its_next_statement() {
    let at = fixture(&[], |data| data);
    let wal = at.root.join("bots").join(BOT).join("data.duckdb.wal");
    at.tool(
        "data_sql",
        json!({"sql": "CREATE TABLE kept AS SELECT 42 AS n"}),
    )
    .await;
    assert!(wal.exists());
    assert!(at.data.close_idle(Duration::from_secs(3600)).is_empty());
    assert_eq!(at.data.close_idle(Duration::ZERO), vec![BOT.to_owned()]);
    assert!(!wal.exists());
    let read = at
        .tool("data_sql", json!({"sql": "SELECT n FROM kept"}))
        .await;
    assert_eq!(read["structuredContent"]["rows"], json!([[42]]));
}

#[tokio::test]
async fn a_full_budget_closes_the_least_recently_used_idle_database_or_waits_then_refuses() {
    let at = fixture(&[], |data| {
        data.with_instance_slots(1, Duration::from_millis(300))
    });
    let request = |bot: &str, sql: &str| {
        let request = json!({"method": "tools/call", "params": {"name": "data_sql", "arguments": {"sql": sql}}});
        let data = at.data.clone();
        let bot = bot.to_owned();
        async move { data.call(&bot, &request, Arc::new(|| true)).await }
    };
    let first_wal = at.root.join("bots").join(BOT).join("data.duckdb.wal");
    request(BOT, "CREATE TABLE a AS SELECT 1 AS n")
        .await
        .unwrap();
    assert!(first_wal.exists());
    request("other-bot", "CREATE TABLE b AS SELECT 2 AS n")
        .await
        .unwrap();
    assert!(!first_wal.exists(), "the idle database made room");

    let slow = "SELECT count(*) FROM range(100000000) x, range(100000000) y";
    let running = tokio::spawn(request("other-bot", slow));
    tokio::time::sleep(Duration::from_millis(200)).await;
    let refused = request(BOT, "SELECT 1").await;
    let refused = match refused {
        Ok(result) => result["structuredContent"].clone(),
        Err(error) => json!(format!("{error:?}")),
    };
    assert!(
        refused.to_string().contains("This computer has memory for 1 open bot database, and each one is still running a query."),
        "{refused}"
    );
    running.abort();
}
