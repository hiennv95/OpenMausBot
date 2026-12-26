//! The Data MCP endpoint against pinned Node's executable fixture (`verification/data-read-oracle.mjs`, recorded in
//! `verification/baselines/2026-12-19-data-read/node.json`): same tool results, with only `elapsedMs` normalized.
#![cfg(feature = "data")]

use std::path::Path;
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::Request;
use omb_backend::data::engine::{BotDb, ReadRoot};
use omb_backend::data::tools::DataService;
use omb_backend::harness_mcp::{Harness, Kind, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const GOLDEN: &str = include_str!("../../../verification/baselines/2026-12-19-data-read/node.json");

/// DuckDB leaves the order of `list(DISTINCT …)` unspecified, and the same statement gives either order from run to run, so
/// a profile's sample values are compared as a set.
fn sorted_samples(value: &mut Value) {
    for column in value
        .get_mut("columns")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        if let Some(sample) = column.get_mut("sample").and_then(Value::as_array_mut) {
            sample.sort_by_key(|item| item.to_string());
        }
    }
}

fn normalized(result: &Value) -> Value {
    let mut result = result.clone();
    if let Some(structured) = result.get_mut("structuredContent") {
        sorted_samples(structured);
    }
    if let Some(structured) = result
        .get_mut("structuredContent")
        .and_then(Value::as_object_mut)
        && structured.contains_key("elapsedMs")
    {
        structured.insert("elapsedMs".into(), json!(0));
    }
    if let Some(text) = result["content"][0]["text"].as_str().map(str::to_owned)
        && let Ok(Value::Object(mut parsed)) = serde_json::from_str::<Value>(&text)
        && parsed.contains_key("elapsedMs")
    {
        parsed.insert("elapsedMs".into(), json!(0));
        let mut parsed = Value::Object(parsed);
        sorted_samples(&mut parsed);
        result["content"][0]["text"] = json!(serde_json::to_string(&parsed).unwrap());
    }
    result
}

fn seed(data_dir: &Path) {
    let folder = data_dir.join("bots").join("fixture-bot");
    std::fs::create_dir_all(&folder).unwrap();
    let conn = duckdb::Connection::open(folder.join("data.duckdb")).unwrap();
    conn.execute_batch("CREATE TABLE sales AS SELECT * FROM (VALUES ('north', 10), ('south', 20), ('north', NULL)) t(region, amount)")
        .unwrap();
}

async fn post(app: &axum::Router, token: &str, body: &Value) -> (u16, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::post("/api/internal/data/mcp")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), 16_000_000).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn data_reads_and_refusals_match_pinned_node() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    let dir = tempfile::tempdir().unwrap();
    seed(dir.path());
    let data = Arc::new(DataService::new(dir.path().to_owned(), |_| None));
    let harness = Arc::new(Harness::new(|id| id == "fixture-bot").with_data(data));
    let generation = harness.capabilities.begin_turn("fixture-thread");
    let token = harness
        .capabilities
        .mint("fixture-bot", "fixture-thread", &generation, Kind::Data)
        .unwrap();
    let wrong = harness
        .capabilities
        .mint("fixture-bot", "fixture-thread", &generation, Kind::Phone)
        .unwrap();
    let app = router(harness.clone());

    for case in golden["outcomes"].as_array().unwrap() {
        let (status, body) = post(&app, &token, &case["body"]).await;
        assert_eq!(status, 200, "{}: {body}", case["label"]);
        if case["label"] == "denied-external" {
            // Node looks for the file; here a statement opens only files in the conversation's folders.
            let refused = &body["result"];
            assert_eq!(refused["isError"], true, "{refused}");
            assert_eq!(refused["structuredContent"]["code"], "source_unsupported");
            continue;
        }
        // Serialized, so key order counts too, as it does in the text the engine hands the model.
        assert_eq!(
            serde_json::to_string(&normalized(&body["result"])).unwrap(),
            serde_json::to_string(&normalized(&case["result"])).unwrap(),
            "{}",
            case["label"]
        );
    }

    // The refused DELETE left the table as it was, and the kept read is a real table.
    let (_, after) = post(
        &app,
        &token,
        &json!({"method": "tools/call", "params": {"name": "data_describe", "arguments": {}}}),
    )
    .await;
    assert_eq!(
        after["result"]["structuredContent"]["tables"][0]["rowCount"],
        3
    );
    let (_, kept) = post(
        &app,
        &token,
        &json!({"method": "tools/call", "params": {"name": "data_sql", "arguments": {"sql": "SELECT count(*)::INTEGER AS n FROM omb_results.q_1"}}}),
    )
    .await;
    assert_eq!(kept["result"]["structuredContent"]["rows"], json!([[2]]));
    assert_eq!(
        kept["result"]["structuredContent"]["table"],
        "omb_results.q_3"
    );

    // Tools this port does not run are refused, and change nothing.
    let (status, load) = post(
        &app,
        &token,
        &json!({"method": "tools/call", "params": {"name": "data_load", "arguments": {"source": "x.csv"}}}),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(load["result"]["isError"], true);

    for (token, expected) in [(wrong.as_str(), 403), ("fixture-forged-token", 401)] {
        let (status, _) = post(
            &app,
            token,
            &json!({"method": "tools/call", "params": {"name": "data_describe", "arguments": {}}}),
        )
        .await;
        assert_eq!(status, expected);
    }
    harness.capabilities.end_turn("fixture-thread", &generation);
    let (status, _) = post(
        &app,
        &token,
        &json!({"method": "tools/call", "params": {"name": "data_describe", "arguments": {}}}),
    )
    .await;
    assert_eq!(status, 401);
}

#[tokio::test]
async fn a_turn_that_ends_mid_statement_interrupts_it_and_gets_no_result() {
    let dir = tempfile::tempdir().unwrap();
    seed(dir.path());
    let data = Arc::new(DataService::new(dir.path().to_owned(), |_| None));
    let harness = Arc::new(Harness::new(|id| id == "fixture-bot").with_data(data));
    let generation = harness.capabilities.begin_turn("fixture-thread");
    let token = harness
        .capabilities
        .mint("fixture-bot", "fixture-thread", &generation, Kind::Data)
        .unwrap();
    let app = router(harness.clone());
    let started = std::time::Instant::now();
    let call = {
        let (app, token) = (app.clone(), token.clone());
        tokio::spawn(async move {
            post(
                &app,
                &token,
                &json!({"method": "tools/call", "params": {"name": "data_sql", "arguments": {"sql": "SELECT count(*) FROM range(1000000000000) a"}}}),
            )
            .await
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    harness.capabilities.end_turn("fixture-thread", &generation);
    let (status, body) = tokio::time::timeout(std::time::Duration::from_secs(10), call)
        .await
        .expect("the statement was not interrupted")
        .unwrap();
    assert_eq!(status, 401, "{body}");
    assert!(started.elapsed() < std::time::Duration::from_secs(10));

    // The bot's database is free again for its next turn.
    let generation = harness.capabilities.begin_turn("fixture-thread");
    let token = harness
        .capabilities
        .mint("fixture-bot", "fixture-thread", &generation, Kind::Data)
        .unwrap();
    let (status, body) = post(&app, &token, &json!({"method": "tools/call", "params": {"name": "data_sql", "arguments": {"sql": "SELECT 1 AS one"}}})).await;
    assert_eq!(
        (status, body["result"]["structuredContent"]["rows"].clone()),
        (200, json!([[1]]))
    );
}

#[tokio::test]
async fn the_same_bots_next_thread_cannot_reuse_a_data_file_grant() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    let file = cwd.join("sales.csv");
    std::fs::write(&file, "id\n1\n").unwrap();
    let data = Arc::new(DataService::new(cwd.clone(), |_| None));
    let harness = Arc::new(
        Harness::new(|id| id == "bot")
            .with_data(data)
            .with_data_file(move |turn, source| {
                (turn.thread_id == "first" && source == "sales.csv").then(|| {
                    omb_backend::data::load::LoadScope {
                        cwd: cwd.clone(),
                        roots: vec![cwd.join(source)],
                    }
                })
            }),
    );
    let token = |thread| {
        let generation = harness.capabilities.begin_turn(thread);
        harness
            .capabilities
            .mint("bot", thread, &generation, Kind::Data)
            .unwrap()
    };
    let app = router(harness.clone());
    let load = json!({"method":"tools/call","params":{"name":"data_load","arguments":{"source":"sales.csv"}}});
    let (status, loaded) = post(&app, &token("first"), &load).await;
    assert_eq!(status, 200);
    assert_ne!(loaded["result"]["isError"], true, "{loaded}");
    let next = token("next");
    let sql = format!("SELECT * FROM '{}'", file.display());
    let read = json!({"method":"tools/call","params":{"name":"data_sql","arguments":{"sql":sql}}});
    for request in [read, load] {
        let (status, refused) = post(&app, &next, &request).await;
        assert_eq!(status, 200);
        assert_eq!(refused["result"]["isError"], true, "{refused}");
    }
}

#[test]
fn an_exact_file_grant_never_becomes_a_directory_grant() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let file = root.join("sales.csv");
    std::fs::write(&file, "id\n1\n").unwrap();
    let grant = ReadRoot::File(file.clone());
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    let other = file.join("other.csv");
    std::fs::write(&other, "id\n2\n").unwrap();
    let db = BotDb::open(&root.join("db"), &[], &[grant]).unwrap();
    let sql = format!("SELECT * FROM '{}'", other.display());
    assert!(db.run(&sql, 1).is_err());
}
