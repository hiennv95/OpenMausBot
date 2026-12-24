//! Pinned Node's `server/data/rpc.ts` and the tool bodies of `tools.ts` that the Rust backend runs.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use super::engine::{self, BotDb, Interrupted, Watch, js_len, js_slice};
use super::load::{LoadScope, load_data};
use super::sheet::Sheet;
use super::sql::{SqlClass, gate_sql, query_relation, table_identifier_parts};
use super::{DataError, limits, ok_result};

/// Why a call got no tool result: the HTTP status and message the route answers.
#[derive(Debug, PartialEq, Eq)]
pub enum RpcRefusal {
    BadRequest(&'static str),
    TurnEnded,
    Unavailable(String),
}

/// Each bot's database stays open across its calls, one call at a time.
/// A bot folder's DuckDB instance settings.
type Settings = Box<dyn Fn(&Path) -> Vec<(String, String)> + Send + Sync>;
/// The folders a bot's `data_load` and `data_sql` may read files in; `None` refuses `data_load` and every file.
type Scopes = Box<dyn Fn(&str) -> Option<LoadScope> + Send + Sync>;

pub struct DataService {
    data_dir: PathBuf,
    settings: Settings,
    scopes: Option<Scopes>,
    bots: Mutex<HashMap<String, Arc<Mutex<BotDb>>>>,
}

impl DataService {
    pub fn new(
        data_dir: PathBuf,
        env: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        let cpus = std::thread::available_parallelism().map_or(1, usize::from);
        let memory = std::sync::OnceLock::new();
        let root = data_dir.clone();
        Self {
            data_dir,
            settings: Box::new(move |folder| {
                let bytes = *memory.get_or_init(engine::box_memory_bytes);
                engine::instance_settings(folder, &root, &env, cpus, bytes)
            }),
            scopes: None,
            bots: Mutex::default(),
        }
    }

    pub fn with_load_scope(
        mut self,
        scopes: impl Fn(&str) -> Option<LoadScope> + Send + Sync + 'static,
    ) -> Self {
        self.scopes = Some(Box::new(scopes));
        self
    }

    fn folder(&self, bot_id: &str) -> PathBuf {
        engine::folder_for(&self.data_dir, bot_id)
    }

    fn database(&self, bot_id: &str, roots: &[PathBuf]) -> Result<Arc<Mutex<BotDb>>, DataError> {
        let mut bots = self
            .bots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(open) = bots.get(bot_id) {
            return Ok(open.clone());
        }
        let folder = self.folder(bot_id);
        let open = Arc::new(Mutex::new(BotDb::open(
            &folder,
            &(self.settings)(&folder),
            roots,
        )?));
        bots.insert(bot_id.to_owned(), open.clone());
        Ok(open)
    }

    /// `dataRpc` behind `POST /api/internal/data/mcp` for a `tools/call`: opens the bot's database first, as Node's route
    /// does, checks the turn before and after, and interrupts DuckDB on timeout, revocation or a dropped request.
    pub async fn call(
        &self,
        bot_id: &str,
        request: &Value,
        is_active: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Result<Value, RpcRefusal> {
        let scope = self.scopes.as_ref().and_then(|scopes| scopes(bot_id));
        let roots = scope
            .as_ref()
            .map(LoadScope::real_roots)
            .unwrap_or_default();
        let database = self
            .database(bot_id, &roots)
            .map_err(|error| RpcRefusal::Unavailable(error.message))?;
        if !is_active() {
            return Err(RpcRefusal::TurnEnded);
        }
        if request.get("method").and_then(Value::as_str) != Some("tools/call") {
            return Err(RpcRefusal::BadRequest("unsupported data method"));
        }
        let params = request
            .get("params")
            .filter(|params| params.is_object())
            .cloned()
            .unwrap_or(json!({}));
        let name = params.get("name").cloned().unwrap_or(Value::Null);
        let args = match params.get("arguments") {
            None | Some(Value::Null) => json!({}),
            Some(args) => args.clone(),
        };
        if let Some(problem) = call_problem(&name, &args) {
            return Ok(DataError::new("invalid_input", &problem).tool_result());
        }
        if !is_active() {
            return Err(RpcRefusal::TurnEnded);
        }
        let name = name.as_str().unwrap_or_default().to_owned();
        let folder = self.folder(bot_id);
        let bot = bot_id.to_owned();
        let watch = Arc::new(Watch::default());
        let interrupt = Running::default();
        let stop = StopOnDrop {
            watch: watch.clone(),
            interrupt: interrupt.clone(),
            done: Arc::default(),
        };
        let work = {
            let watch = watch.clone();
            let done = stop.done.clone();
            let interrupt = interrupt.clone();
            tokio::task::spawn_blocking(move || {
                let mut database = database
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let result = match database.confine(&roots) {
                    Ok(()) => {
                        interrupt.set(Some(database.interrupt_handle()));
                        run_tool(
                            &database,
                            (&folder, scope.as_ref()),
                            &bot,
                            &name,
                            &args,
                            &watch,
                        )
                    }
                    Err(error) => error.tool_result(),
                };
                interrupt.set(None);
                done.store(true, std::sync::atomic::Ordering::SeqCst);
                result
            })
        };
        let watcher = {
            let watch = watch.clone();
            let is_active = is_active.clone();
            let done = stop.done.clone();
            async move {
                loop {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    if done.load(std::sync::atomic::Ordering::SeqCst) {
                        return;
                    }
                    if !is_active() {
                        watch.stop(Interrupted::Cancelled);
                    } else if watch.running_ms() >= limits::SQL_TIMEOUT_MS {
                        watch.stop(Interrupted::Timeout);
                    }
                    if watch.cause().is_some() {
                        // DuckDB honours an interrupt only once its statement is dispatched, so it is delivered again until it settles.
                        interrupt.interrupt();
                    }
                }
            }
        };
        let (result, ()) = tokio::join!(work, watcher);
        drop(stop);
        let result = result.map_err(|error| RpcRefusal::Unavailable(error.to_string()))?;
        if !is_active() {
            return Err(RpcRefusal::TurnEnded);
        }
        Ok(result)
    }
}

/// The connection this call is running on, once it has its turn: a call that still waits interrupts nobody.
#[derive(Clone, Default)]
struct Running(Arc<Mutex<Option<Arc<duckdb::InterruptHandle>>>>);

impl Running {
    fn set(&self, handle: Option<Arc<duckdb::InterruptHandle>>) {
        *self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = handle;
    }

    fn interrupt(&self) {
        if let Some(handle) = &*self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
        {
            handle.interrupt();
        }
    }
}

/// The request went away (the engine's proxy timed out or closed): the statement is cancelled, as Node aborts it.
struct StopOnDrop {
    watch: Arc<Watch>,
    interrupt: Running,
    done: Arc<std::sync::atomic::AtomicBool>,
}

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        if !self.done.load(std::sync::atomic::Ordering::SeqCst) {
            self.watch.stop(Interrupted::Cancelled);
            self.interrupt.interrupt();
        }
    }
}

const NOT_PORTED: &str = "This Data tool has not been ported to the Rust backend, so nothing was loaded, shown or written. data_describe and data_sql work here.";

fn run_tool(
    database: &BotDb,
    (folder, scope): (&Path, Option<&LoadScope>),
    bot_id: &str,
    name: &str,
    args: &Value,
    watch: &Watch,
) -> Value {
    let sql = args.get("sql").and_then(Value::as_str);
    let outcome = match name {
        "data_describe" => {
            let target = args
                .get("target")
                .and_then(Value::as_str)
                .filter(|target| !target.is_empty());
            let id = args
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty());
            if target.is_some() && id.is_some() {
                Err(DataError::new(
                    "invalid_input",
                    "Give target or id, not both.",
                ))
            } else if let Some(target) = target {
                describe_target(database, target, watch)
            } else {
                describe_saved_result(database, folder, bot_id, id)
            }
        }
        "data_sql" => run_sql(database, folder, bot_id, args, watch),
        "data_load" => match scope {
            Some(scope) => load_data(database, folder, bot_id, scope, args, watch),
            None => Err(DataError::new("engine_unavailable", NOT_PORTED)),
        },
        "data_show" | "data_export" => Err(DataError::new("engine_unavailable", NOT_PORTED)),
        _ => Err(DataError::new("invalid_input", "Unknown Data tool.")),
    };
    match outcome {
        Ok(structured) => ok_result(structured),
        Err(error) => to_data_error(error, sql).tool_result(),
    }
}

/// `toDataError` for a `DataFailure`: its own fields, and the call's SQL when it names none.
fn to_data_error(error: DataError, sql: Option<&str>) -> DataError {
    match sql {
        Some(sql) if !sql.is_empty() && !error.has("sql") => error.with_sql(sql),
        _ => error,
    }
}

fn describe_target(database: &BotDb, target: &str, watch: &Watch) -> Result<Value, DataError> {
    let started = Instant::now();
    let (relation, name, sql) = if table_identifier_parts(target).is_some() {
        let name = database.resolve_table(engine::js_trim(target))?;
        (name.clone(), Some(name), None)
    } else {
        match gate_sql(target, false)? {
            SqlClass::Read {
                materialisable: true,
            } => (query_relation(target)?, None, Some(target.to_owned())),
            _ => {
                return Err(DataError::new(
                    "invalid_input",
                    "Describe takes a table name or a SELECT.",
                )
                .with_sql(target));
            }
        }
    };
    let (row_count, columns) = database.describe(&relation, watch)?;
    let (columns, truncated) = bound_columns(
        columns,
        limits::DESCRIBE_BYTES_MAX,
        limits::DESCRIBE_COLUMNS_MAX,
    );
    let mut out = Map::new();
    if let Some(name) = name {
        out.insert("name".into(), json!(name));
    }
    if let Some(sql) = sql {
        out.insert("sql".into(), json!(sql));
    }
    out.insert("rowCount".into(), json!(row_count));
    out.insert(
        "columns".into(),
        Value::Array(columns.into_iter().map(Value::Object).collect()),
    );
    if truncated {
        out.insert("truncated".into(), json!(true));
    }
    out.insert("elapsedMs".into(), json!(engine::elapsed_ms(started)));
    Ok(Value::Object(out))
}

fn byte_len(value: &Value) -> usize {
    serde_json::to_string(value).map_or(usize::MAX, |text| text.len())
}

fn trim_sample(sample: &Value) -> Value {
    let items = sample.as_array().cloned().unwrap_or_default();
    Value::Array(
        items
            .into_iter()
            .take(limits::SAMPLE_VALUES)
            .map(|value| {
                let text = value.as_str().unwrap_or_default();
                if js_len(text) > limits::SAMPLE_CHARS {
                    json!(format!("{}…", js_slice(text, limits::SAMPLE_CHARS)))
                } else {
                    value
                }
            })
            .collect(),
    )
}

fn only(column: &Map<String, Value>, keep: &[&str]) -> Map<String, Value> {
    column
        .iter()
        .filter(|(key, _)| keep.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

fn without(column: &Map<String, Value>, drop: &[&str]) -> Map<String, Value> {
    column
        .iter()
        .filter(|(key, _)| !drop.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

/// `boundColumns`.
pub fn bound_columns(
    columns: Vec<Map<String, Value>>,
    max_bytes: usize,
    columns_max: usize,
) -> (Vec<Map<String, Value>>, bool) {
    let mut truncated = columns.len() > columns_max;
    let mut kept: Vec<Map<String, Value>> = if truncated {
        columns
            .iter()
            .map(|column| only(column, &["name", "type"]))
            .collect()
    } else {
        columns
            .iter()
            .map(|column| {
                let mut column = column.clone();
                if let Some(sample) = column.get("sample").cloned() {
                    column.insert("sample".into(), trim_sample(&sample));
                }
                column
            })
            .collect()
    };
    let size = |kept: &Vec<Map<String, Value>>| {
        byte_len(&Value::Array(
            kept.iter().cloned().map(Value::Object).collect(),
        ))
    };
    if size(&kept) > max_bytes {
        kept = kept
            .iter()
            .map(|column| without(column, &["sample"]))
            .collect();
        truncated = true;
    }
    if size(&kept) > max_bytes {
        kept = kept
            .iter()
            .map(|column| without(column, &["min", "max"]))
            .collect();
    }
    if size(&kept) > max_bytes {
        kept = kept
            .iter()
            .map(|column| only(column, &["name", "type"]))
            .collect();
    }
    while !kept.is_empty() && size(&kept) > max_bytes {
        let drop = 1.max(kept.len().div_ceil(10));
        kept.truncate(kept.len().saturating_sub(drop));
    }
    (kept, truncated)
}

const CELL_CHARS_MAX: usize = 2000;

/// `boundRows`.
pub fn bound_rows(
    rows: Vec<Vec<Value>>,
    max_rows: usize,
    max_bytes: usize,
) -> (Vec<Vec<Value>>, bool) {
    let mut truncated = rows.len() > max_rows;
    let mut kept: Vec<Vec<Value>> = rows
        .into_iter()
        .take(max_rows)
        .map(|row| {
            row.into_iter()
                .map(|cell| match cell {
                    Value::String(text) if js_len(&text) > CELL_CHARS_MAX => {
                        truncated = true;
                        json!(format!("{}…", js_slice(&text, CELL_CHARS_MAX)))
                    }
                    other => other,
                })
                .collect()
        })
        .collect();
    while !kept.is_empty() && byte_len(&json!(kept)) > max_bytes {
        let drop = 1.max(kept.len().div_ceil(10));
        kept.truncate(kept.len().saturating_sub(drop));
        truncated = true;
    }
    (kept, truncated)
}

fn describe_saved_result(
    database: &BotDb,
    folder: &Path,
    bot_id: &str,
    id: Option<&str>,
) -> Result<Value, DataError> {
    let sheet = Sheet::load(folder, bot_id);
    let mut cards: Vec<Value> = sheet.cards().iter().rev().cloned().collect();
    cards.sort_by(|left, right| {
        let at = |card: &Value| {
            card.get("updatedAt")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        at(right).cmp(&at(left))
    });
    let selected = match id {
        Some(id) => Some(
            cards
                .iter()
                .find(|card| card.get("id").and_then(Value::as_str) == Some(id))
                .ok_or_else(|| {
                    DataError::new("card_not_found", &format!("No card {id} on the sheet."))
                })?,
        ),
        None => cards.first(),
    };
    let summary = |card: &Value| {
        let mut out = Map::new();
        for key in [
            "id",
            "title",
            "kind",
            "status",
            "rowCount",
            "updatedAt",
            "by",
        ] {
            if let Some(value) = card.get(key) {
                out.insert(key.into(), value.clone());
            }
        }
        out
    };
    let mut result = Map::new();
    result.insert(
        "card".into(),
        selected.map_or(Value::Null, |card| Value::Object(summary(card))),
    );
    result.insert("cards".into(), json!([]));
    result.insert("tables".into(), json!([]));
    result.insert("truncated".into(), json!(false));
    result.insert("omitted".into(), json!([]));
    let fits = |result: &Map<String, Value>| {
        byte_len(&Value::Object(result.clone())) <= limits::DESCRIBE_BYTES_MAX
    };
    if let Some(selected) = selected {
        let chart_field = if selected.get("chart").is_some_and(|chart| !chart.is_null()) {
            "chart"
        } else {
            "vegaLite"
        };
        for field in ["sql", chart_field] {
            let Some(value) = selected.get(field) else {
                continue;
            };
            result["card"][field] = value.clone();
            if !fits(&result) {
                if let Some(card) = result["card"].as_object_mut() {
                    card.remove(field);
                }
                result["omitted"]
                    .as_array_mut()
                    .expect("omitted list")
                    .push(json!(field));
                result["truncated"] = json!(true);
            }
        }
    }
    for entry in &cards {
        result["cards"]
            .as_array_mut()
            .expect("cards list")
            .push(Value::Object(summary(entry)));
        if !fits(&result) {
            result["cards"].as_array_mut().expect("cards list").pop();
            result["truncated"] = json!(true);
            break;
        }
    }
    for (name, sql_name, row_count) in database.list_tables()? {
        let mut table = Map::new();
        table.insert("name".into(), json!(name));
        if !sql_name.is_empty() {
            table.insert("sqlName".into(), json!(sql_name));
        }
        table.insert("rowCount".into(), json!(row_count));
        result["tables"]
            .as_array_mut()
            .expect("tables list")
            .push(Value::Object(table));
        if !fits(&result) {
            result["tables"].as_array_mut().expect("tables list").pop();
            result["truncated"] = json!(true);
            break;
        }
    }
    Ok(Value::Object(result))
}

/// `tableNameFrom`.
pub fn table_name_from(stem: &str) -> String {
    let lower = stem.to_lowercase();
    let mut name = String::new();
    let mut in_run = false;
    for ch in lower.chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' {
            name.push(ch);
            in_run = false;
        } else if !in_run {
            name.push('_');
            in_run = true;
        }
    }
    let mut name = js_slice(name.trim_matches('_'), 63);
    if name.is_empty() {
        name = "data".into();
    }
    if !name.starts_with(|ch: char| ch.is_ascii_lowercase() || ch == '_') {
        name = js_slice(&format!("t_{name}"), 63);
    }
    name
}

fn columns_value(columns: &[engine::Column]) -> Value {
    Value::Array(
        columns
            .iter()
            .map(|column| json!({"name": column.name, "type": column.ty}))
            .collect(),
    )
}

fn run_sql(
    database: &BotDb,
    folder: &Path,
    bot_id: &str,
    args: &Value,
    watch: &Watch,
) -> Result<Value, DataError> {
    let started = Instant::now();
    let sql = args.get("sql").and_then(Value::as_str).unwrap_or_default();
    let limit = args
        .get("limit")
        .and_then(Value::as_f64)
        .map_or(limits::SQL_ROWS_DEFAULT, |limit| limit.trunc() as i64)
        .clamp(1, limits::SQL_ROWS_MAX) as usize;
    match gate_sql(sql, true)? {
        SqlClass::Create { target } => {
            database.statement(sql, sql, usize::MAX, watch)?;
            let (row_count, columns) = database.describe(&target, watch)?;
            let (columns, truncated) = bound_columns(
                columns,
                limits::DESCRIBE_BYTES_MAX,
                limits::DESCRIBE_COLUMNS_MAX,
            );
            Ok(json!({
                "table": target,
                "columns": columns,
                "rowCount": row_count,
                "rows": [],
                "truncated": truncated,
                "elapsedMs": engine::elapsed_ms(started),
            }))
        }
        SqlClass::Read {
            materialisable: false,
        } => {
            let result = database.statement(sql, sql, limit + 1, watch)?;
            let (rows, truncated) = bound_rows(result.rows, limit, limits::SQL_BYTES_MAX);
            Ok(json!({
                "table": null,
                "columns": columns_value(&result.columns),
                "rowCount": result.row_count,
                "rows": rows,
                "truncated": truncated || result.truncated,
                "elapsedMs": engine::elapsed_ms(started),
            }))
        }
        SqlClass::Read {
            materialisable: true,
        } => {
            let mut sheet = Sheet::load(folder, bot_id);
            let name = match args.get("name").and_then(Value::as_str) {
                Some(name) => table_name_from(name),
                None => sheet
                    .next_result_name()
                    .map_err(|error| DataError::new("engine_unavailable", &error.to_string()))?,
            };
            if args.get("name").is_some_and(Value::is_string)
                && sheet.cards().iter().any(|card| {
                    let result = card.get("result").and_then(Value::as_str);
                    result == Some(name.as_str())
                        || (result.is_none()
                            && card.get("status").and_then(Value::as_str) == Some("running")
                            && card.get("id").and_then(Value::as_str) == Some(name.as_str()))
                })
            {
                return Err(DataError::new(
                    "invalid_input",
                    &format!("Result name \"{name}\" belongs to a saved card."),
                )
                .with_hint(
                    "Choose another result name, or update the card with data_show and its id.",
                ));
            }
            let (table, columns, row_count) = database.materialise(sql, &name, watch)?;
            let page_sql = format!("SELECT * FROM {table} LIMIT {}", limit + 1);
            let page = database.statement(&page_sql, &page_sql, limit + 1, watch)?;
            let (rows, truncated) = bound_rows(page.rows, limit, limits::SQL_BYTES_MAX);
            let kept = rows.len();
            Ok(json!({
                "table": table,
                "columns": columns_value(&columns),
                "rowCount": row_count,
                "rows": rows,
                "truncated": truncated || row_count > kept,
                "elapsedMs": engine::elapsed_ms(started),
            }))
        }
        SqlClass::Refused { .. } => unreachable_refusal(),
    }
}

fn unreachable_refusal() -> Result<Value, DataError> {
    Err(DataError::new(
        "write_refused",
        "This statement is not allowed here.",
    ))
}

/// `dataToolCallProblem`: the advertised input schema, checked as Ajv reports it.
pub fn call_problem(name: &Value, args: &Value) -> Option<String> {
    let schema = name.as_str().and_then(input_schema);
    let Some(schema) = schema else {
        return Some("Unknown Data tool. Use one of data_load, data_describe, data_sql, data_show, data_export.".into());
    };
    if !args.is_object() {
        return Some("Tool arguments do not match the advertised input schema: use its required fields and types.".into());
    }
    let mut problems = Vec::new();
    validate(&schema, args, "", &mut problems);
    if problems.is_empty() {
        return None;
    }
    let mut seen = Vec::new();
    for problem in problems {
        if !seen.contains(&problem) {
            seen.push(problem);
        }
    }
    seen.truncate(8);
    Some(format!(
        "Tool arguments do not match the advertised input schema: {}.",
        seen.join("; ")
    ))
}

fn input_schema(name: &str) -> Option<Value> {
    crate::harness_mcp::data_tools()
        .into_iter()
        .find(|tool| tool.get("name").and_then(Value::as_str) == Some(name))
        .and_then(|tool| tool.get("inputSchema").cloned())
}

fn json_type_matches(ty: &str, value: &Value) -> bool {
    match ty {
        "object" => value.is_object(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "array" => value.is_array(),
        "number" => value.is_number(),
        "integer" => value.as_f64().is_some_and(|number| number.fract() == 0.0),
        "null" => value.is_null(),
        _ => true,
    }
}

fn validate(schema: &Value, value: &Value, path: &str, problems: &mut Vec<String>) {
    let at = |message: String| {
        if path.is_empty() {
            message
        } else {
            format!("{}: {message}", path[1..].replace('/', "."))
        }
    };
    if let Some(allowed) = schema.get("enum").and_then(Value::as_array)
        && !allowed.contains(value)
    {
        let listed = serde_json::to_string(allowed).unwrap_or_default();
        problems.push(at(format!(
            "must be equal to one of the allowed values: {}",
            js_slice(&listed, 200)
        )));
    }
    if let Some(ty) = schema.get("type").and_then(Value::as_str)
        && !json_type_matches(ty, value)
    {
        problems.push(at(format!("must be {ty}")));
        return;
    }
    match value {
        Value::String(text) => {
            let length = text.chars().count();
            if let Some(max) = schema.get("maxLength").and_then(Value::as_u64)
                && length as u64 > max
            {
                problems.push(at(format!("must NOT have more than {max} characters")));
            }
            if let Some(min) = schema.get("minLength").and_then(Value::as_u64)
                && (length as u64) < min
            {
                problems.push(at(format!("must NOT have fewer than {min} characters")));
            }
            if let Some(pattern) = schema.get("pattern").and_then(Value::as_str)
                && !regex::Regex::new(pattern).is_ok_and(|regex| regex.is_match(text))
            {
                problems.push(at(format!("must match pattern \"{pattern}\"")));
            }
        }
        Value::Number(number) => {
            let number = number.as_f64().unwrap_or_default();
            if let Some(max) = schema.get("maximum").and_then(Value::as_f64)
                && number > max
            {
                problems.push(at(format!("must be <= {}", engine::js_number(max))));
            }
            if let Some(min) = schema.get("minimum").and_then(Value::as_f64)
                && number < min
            {
                problems.push(at(format!("must be >= {}", engine::js_number(min))));
            }
        }
        Value::Object(object) => {
            let properties = schema.get("properties").and_then(Value::as_object);
            for required in schema
                .get("required")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                if !object.contains_key(required) {
                    problems.push(at(format!("must have required property '{required}'")));
                }
            }
            if schema.get("additionalProperties") == Some(&Value::Bool(false)) {
                for key in object.keys() {
                    if !properties.is_some_and(|properties| properties.contains_key(key)) {
                        problems.push(at(format!("must NOT have additional properties ({key})")));
                    }
                }
            }
            for (key, child) in properties.into_iter().flatten() {
                if let Some(item) = object.get(key) {
                    validate(child, item, &format!("{path}/{key}"), problems);
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_are_checked_against_the_advertised_schema() {
        assert_eq!(
            call_problem(&json!("data_sql"), &json!({"sql": "SELECT 1"})),
            None
        );
        assert_eq!(
            call_problem(&json!("data_sql"), &json!({"limit": 0, "extra": 1})).unwrap(),
            "Tool arguments do not match the advertised input schema: must have required property 'sql'; must NOT have additional properties (extra); limit: must be >= 1."
        );
        assert_eq!(
            call_problem(&json!("data_describe"), &json!({"id": "x"})).unwrap(),
            "Tool arguments do not match the advertised input schema: id: must match pattern \"^c_[0-9]+$\"."
        );
        assert!(
            call_problem(&json!("data_nope"), &json!({}))
                .unwrap()
                .starts_with("Unknown Data tool.")
        );
    }

    #[test]
    fn result_names_are_plain_lower_case_identifiers() {
        assert_eq!(table_name_from("Q3 Sales!"), "q3_sales");
        assert_eq!(table_name_from("2024"), "t_2024");
        assert_eq!(table_name_from("—"), "data");
    }
}
