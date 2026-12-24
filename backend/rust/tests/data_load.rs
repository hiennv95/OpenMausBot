//! `data_load` for local files against pinned Node's recorded answers (`verification/data-load-oracle.mjs`).
#![cfg(all(unix, feature = "data"))]

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::{Engine, engine::general_purpose::STANDARD};
use omb_backend::data::load::LoadScope;
use omb_backend::data::tools::DataService;
use serde_json::{Value, json};

const GOLDEN: &str =
    include_str!("../../../verification/baselines/2026-12-24-e9-data-load/node.json");
const BOT: &str = "fixture-bot";

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    work: PathBuf,
    data: DataService,
}

fn service(root: &Path, work: &Path) -> DataService {
    let work = work.to_owned();
    DataService::new(root.to_owned(), |_| None).with_load_scope(move |bot| {
        (bot == BOT).then(|| LoadScope {
            cwd: work.clone(),
            roots: vec![work.clone()],
        })
    })
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let work = root.join("work");
    fs::create_dir(&work).unwrap();
    let data = service(&root, &work);
    Fixture {
        _dir: dir,
        root,
        work,
        data,
    }
}

impl Fixture {
    fn write(&self, name: &str, content: impl AsRef<[u8]>) {
        let path = self.work.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    async fn tool(&self, name: &str, args: Value) -> Value {
        call(&self.data, name, args).await
    }

    async fn load(&self, args: Value) -> Value {
        self.tool("data_load", args).await
    }

    async fn tables(&self) -> Value {
        self.tool("data_describe", json!({})).await["structuredContent"]["tables"].clone()
    }

    fn sheet(&self) -> Option<Value> {
        let text = fs::read(self.root.join("bots").join(BOT).join("sheet.json")).ok()?;
        Some(serde_json::from_slice(&text).unwrap())
    }
}

async fn call(data: &DataService, name: &str, args: Value) -> Value {
    let request = json!({"method": "tools/call", "params": {"name": name, "arguments": args}});
    data.call(BOT, &request, Arc::new(|| true)).await.unwrap()
}

/// Samples are cut to a fixed length, so how much of a path is left depends on the machine's folder.
fn sampled(item: &Value, work: &str) -> Value {
    match item.as_str() {
        Some(text) if text.starts_with(['/', '<']) => json!("<path>"),
        _ => normalized(item, work),
    }
}

fn holds_paths(column: &serde_json::Map<String, Value>) -> bool {
    column
        .get("min")
        .and_then(Value::as_str)
        .is_some_and(|text| text.starts_with(['/', '<']))
}

/// Masks what differs from run to run: the folder, times, cut paths, DuckDB's estimate over paths and the order of `list(DISTINCT …)` samples.
fn normalized(value: &Value, work: &str) -> Value {
    match value {
        Value::Object(fields) => fields
            .iter()
            .map(|(key, value)| {
                let value = match (key.as_str(), value) {
                    ("elapsedMs", _) => json!(0),
                    ("approxUnique", _) if holds_paths(fields) => json!("<estimate>"),
                    ("loadedAt", _) => json!("<time>"),
                    ("sample", Value::Array(sample)) => {
                        let mut sample: Vec<Value> =
                            sample.iter().map(|item| sampled(item, work)).collect();
                        sample.sort_by_key(Value::to_string);
                        sample.dedup();
                        Value::Array(sample)
                    }
                    (_, value) => normalized(value, work),
                };
                (key.clone(), value)
            })
            .collect(),
        Value::Array(items) => items.iter().map(|item| normalized(item, work)).collect(),
        Value::String(text) => {
            let text = text.replace(work, "<work>");
            if let Ok(parsed @ Value::Object(_)) = serde_json::from_str::<Value>(&text) {
                return json!(normalized(&parsed, work).to_string());
            }
            let line = text.lines().next().unwrap_or_default();
            if line.contains("IO Error") {
                return json!(line);
            }
            json!(text)
        }
        other => other.clone(),
    }
}

#[tokio::test]
async fn local_loads_and_refusals_match_pinned_node() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    let at = fixture();
    for (name, content) in golden["files"].as_object().unwrap() {
        at.write(name, content.as_str().unwrap());
    }
    for entry in golden["gzipped"].as_array().unwrap() {
        at.write(
            entry[0].as_str().unwrap(),
            STANDARD.decode(entry[1].as_str().unwrap()).unwrap(),
        );
    }
    let work = at.work.to_str().unwrap();
    for case in golden["outcomes"].as_array().unwrap() {
        let label = &case["label"];
        let mut observed = normalized(&at.load(case["args"].clone()).await, work);
        let mut expected = normalized(&case["result"], work);
        for result in [&mut observed, &mut expected] {
            // The statement a DuckDB failure quotes holds the folder's path.
            if let Some(fields) = result["structuredContent"].as_object_mut()
                && fields.get("code") == Some(&json!("sql_error"))
            {
                fields.retain(|key, _| matches!(key.as_str(), "code" | "message"));
            }
        }
        assert_eq!(observed.to_string(), expected.to_string(), "{label}");
        for (table, rows) in case["rows"].as_object().unwrap() {
            let read = at
                .tool(
                    "data_sql",
                    json!({"sql": format!("SELECT * FROM \"{table}\" ORDER BY ALL")}),
                )
                .await;
            assert_eq!(
                normalized(&read["structuredContent"]["rows"], work),
                normalized(rows, work),
                "{label}: {table}"
            );
        }
    }
    assert_eq!(
        normalized(&at.sheet().unwrap()["sources"], work).to_string(),
        normalized(&golden["sources"], work).to_string()
    );
}

#[tokio::test]
async fn sources_outside_the_conversation_are_refused_and_write_nothing() {
    let at = fixture();
    let outside = at.root.join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("secret.csv"), "key\nhidden\n").unwrap();
    at.write("inside/ok.csv", "id\n1\n");
    symlink(outside.join("secret.csv"), at.work.join("link.csv")).unwrap();
    symlink(&outside, at.work.join("linked")).unwrap();
    symlink(outside.join("gone.csv"), at.work.join("dangling.csv")).unwrap();
    symlink(outside.join("secret.csv"), at.work.join("inside/also.csv")).unwrap();
    let absolute = outside.join("secret.csv");
    let glob = format!("{}/*.csv", outside.display());
    for source in [
        absolute.to_str().unwrap(),
        "../outside/secret.csv",
        "../outside/no-such-file.csv",
        "inside/../../outside/secret.csv",
        "link.csv",
        "linked/secret.csv",
        "linked",
        "linked/*.csv",
        "dangling.csv",
        "../outside",
        "../outside/*.csv",
        "../*/secret.csv",
        "inside",
        "inside/*.csv",
        glob.as_str(),
        "~/.ssh/id_rsa",
        "/etc/passwd",
        "https://example.com/a.csv",
        "s3://bucket/a.parquet",
        "file:///etc/passwd",
        "postgres://user:secret@host/db",
    ] {
        for kind in ["auto", "csv"] {
            let refused = at.load(json!({"source": source, "kind": kind})).await;
            assert_eq!(refused["isError"], true, "{source}: {refused}");
            assert_eq!(
                refused["structuredContent"]["code"], "source_unsupported",
                "{source}: {refused}"
            );
            let text = refused.to_string();
            assert!(
                !text.contains("hidden") && !text.contains("user:secret"),
                "{text}"
            );
        }
    }
    assert_eq!(at.tables().await, json!([]));
    assert!(at.sheet().is_none(), "a refused load wrote the Data sheet");
}

#[tokio::test]
async fn names_with_glob_characters_load_only_themselves() {
    let at = fixture();
    at.write("a[1].csv", "id\n1\n");
    at.write("a1.csv", "id\n2\n");
    at.write("x*.csv", "id\n3\n");
    at.write("xy.csv", "id\n4\n");
    for (source, expected) in [("a[1].csv", "1"), ("x*.csv", "3")] {
        at.load(json!({"source": source, "name": "one"})).await;
        let read = at
            .tool("data_sql", json!({"sql": "SELECT id FROM one"}))
            .await;
        assert_eq!(
            read["structuredContent"]["rows"],
            json!([[expected]]),
            "{source}"
        );
    }
}

#[tokio::test]
async fn a_loaded_table_and_its_source_are_there_after_a_restart() {
    let mut at = fixture();
    at.write("sales.csv", "id\n1\n2\n");
    at.load(json!({"source": "sales.csv"})).await;
    drop(std::mem::replace(&mut at.data, service(&at.root, &at.work)));
    assert_eq!(at.tables().await[0]["rowCount"], 2);
    let sheet = at.sheet().unwrap();
    assert_eq!(sheet["sources"][0]["name"], "sales");
    at.write("sales.csv", "id\n1\n");
    at.load(json!({"source": "sales.csv"})).await;
    let sources = at.sheet().unwrap()["sources"].clone();
    assert_eq!(sources.as_array().unwrap().len(), 1);
    assert_eq!(sources[0]["rowCount"], 1);
}

#[tokio::test]
async fn without_known_folders_nothing_is_loaded() {
    let at = fixture();
    at.write("sales.csv", "id\n1\n");
    let data = DataService::new(at.root.join("other"), |_| None);
    let refused = call(&data, "data_load", json!({"source": "sales.csv"})).await;
    assert_eq!(refused["structuredContent"]["code"], "engine_unavailable");
}

async fn sql(data: &DataService, sql: String) -> Value {
    call(data, "data_sql", json!({"sql": sql})).await["structuredContent"].clone()
}

#[tokio::test]
async fn statements_read_files_only_inside_the_conversation() {
    let at = fixture();
    let outside = at.root.join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("secret.csv"), "key\nhidden\n").unwrap();
    fs::write(outside.join("secret.json"), "[{\"key\":\"hidden\"}]").unwrap();
    at.write("ok.csv", "id\n1\n");
    symlink(outside.join("secret.csv"), at.work.join("link.csv")).unwrap();
    symlink(&outside, at.work.join("linked")).unwrap();
    let work = at.work.to_str().unwrap();
    let out = outside.to_str().unwrap();

    let read = sql(&at.data, format!("SELECT * FROM '{work}/ok.csv'")).await;
    assert_eq!(read["rows"], json!([["1"]]), "{read}");
    for from in [
        format!("'{out}/secret.csv'"),
        format!("read_csv('{out}/secret.csv')"),
        format!("read_csv('{out}/*.csv')"),
        format!("read_csv(['{work}/ok.csv', '{out}/secret.csv'], union_by_name=true)"),
        format!("read_text('{out}/secret.csv')"),
        format!("read_blob('{out}/secret.csv')"),
        format!("read_json('{out}/secret.json')"),
        format!("sniff_csv('{out}/secret.csv')"),
        format!("read_text('{work}/../outside/secret.csv')"),
        format!("read_text('{work}/link.csv')"),
        format!("read_text('{work}/linked/secret.csv')"),
        format!("read_text('{out}/no-such-file')"),
        format!("read_text('{out}-beside')"),
        format!("read_text('file://{out}/secret.csv')"),
        "read_text('/etc/passwd')".to_owned(),
        "read_text('Cargo.toml')".to_owned(),
    ] {
        for statement in [
            format!("SELECT * FROM {from}"),
            format!("CREATE TABLE taken AS SELECT * FROM {from}"),
            format!("SELECT (SELECT count(*) FROM {from})"),
        ] {
            let refused = sql(&at.data, statement.clone()).await;
            assert_eq!(
                refused["code"], "source_unsupported",
                "{statement}: {refused}"
            );
            assert!(!refused.to_string().contains("hidden"), "{refused}");
        }
    }
    let listed = sql(&at.data, format!("SELECT * FROM glob('{out}/*')")).await;
    assert!(!listed.to_string().contains("secret."), "{listed}");
    for change in [
        "SET enable_external_access = true",
        "RESET allowed_directories",
        "ATTACH ':memory:' AS other",
    ] {
        let refused = sql(&at.data, change.to_owned()).await;
        assert_eq!(refused["code"], "write_refused", "{change}: {refused}");
    }
    assert_eq!(at.tables().await, json!([]));
}

#[tokio::test]
async fn another_conversation_of_the_bot_reads_its_own_folders() {
    let at = fixture();
    let other = at.root.join("other work");
    fs::create_dir(&other).unwrap();
    at.write("one.csv", "id\n1\n");
    fs::write(other.join("two.csv"), "id\n2\n").unwrap();
    let current = Arc::new(std::sync::Mutex::new(at.work.clone()));
    let shown = current.clone();
    let data = DataService::new(at.root.join("data"), |_| None).with_load_scope(move |_| {
        let cwd = shown.lock().unwrap().clone();
        Some(LoadScope {
            roots: vec![cwd.clone()],
            cwd,
        })
    });
    let one = format!("SELECT * FROM '{}/one.csv'", at.work.display());
    let two = format!("SELECT * FROM '{}/two.csv'", other.display());
    call(&data, "data_load", json!({"source": "one.csv"})).await;
    sql(&data, format!("CREATE VIEW seen AS {one}")).await;
    assert_eq!(sql(&data, two.clone()).await["code"], "source_unsupported");
    *current.lock().unwrap() = other.clone();
    assert_eq!(sql(&data, two).await["rows"], json!([["2"]]));
    for refused in [one, "SELECT * FROM seen".to_owned()] {
        assert_eq!(
            sql(&data, refused).await["code"],
            "source_unsupported",
            "a file of the first conversation"
        );
    }
    let kept = sql(&data, "SELECT * FROM one".to_owned()).await;
    assert_eq!(kept["rows"], json!([["1"]]), "a loaded table is the bot's");
}

#[tokio::test]
async fn a_statement_larger_than_memory_still_spills_to_its_own_folder() {
    let at = fixture();
    let work = at.work.clone();
    let data = DataService::new(at.root.join("small"), |key| {
        (key == "OMB_DUCKDB_MEMORY_LIMIT").then(|| "40MiB".to_owned())
    })
    .with_load_scope(move |_| {
        Some(LoadScope {
            cwd: work.clone(),
            roots: vec![work.clone()],
        })
    });
    let sorted = sql(
        &data,
        "SELECT count(*)::INTEGER AS n FROM (SELECT hash(i) AS h, i FROM range(4000000) t(i) ORDER BY h OFFSET 1)".to_owned(),
    )
    .await;
    assert_eq!(sorted["rows"], json!([[3999999]]), "{sorted}");
}
