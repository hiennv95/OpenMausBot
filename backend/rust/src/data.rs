//! The Data MCP tools (`data_load`, `data_describe`, `data_sql`, `data_show`, `data_export`), ported from pinned Node's
//! `server/data/`. The SQL judge and the sheet are always built; the DuckDB engine behind them only with the `data`
//! feature, which bundles DuckDB 1.5.6, the version pinned Node ships.
//!
//! Ported: `data_describe`, `data_sql`, `data_show` (tables and charts from the small spec) and `data_export` (csv and
//! parquet). `data_load` reads local files when the service knows the conversation's folders
//! (`DataService::with_load_scope`). Raw Vega-Lite charts, chart pictures and xlsx answer an explicit tool error and change
//! nothing.

#[cfg(feature = "data")]
mod cards;
#[cfg(feature = "data")]
pub mod chart;
#[cfg(feature = "data")]
pub mod engine;
#[cfg(feature = "data")]
mod explore;
#[cfg(feature = "data")]
mod export;
#[cfg(feature = "data")]
pub mod load;
#[cfg(feature = "data")]
mod requests;
#[cfg(feature = "data")]
pub mod routes;
#[cfg(feature = "data")]
mod service;
pub mod sheet;
pub mod sql;
#[cfg(feature = "data")]
pub mod tools;

use serde_json::{Map, Value};

/// Where materialised results live inside a bot's database.
pub const DATA_RESULTS_SCHEMA: &str = "omb_results";
pub const DATA_DB_FILE: &str = "data.duckdb";
pub const DATA_TMP_DIR: &str = "data-tmp";

/// `DATA_LIMITS` from pinned `shared/data-surface.ts`.
pub mod limits {
    pub const SQL_ROWS_DEFAULT: i64 = 50;
    pub const SQL_ROWS_MAX: i64 = 500;
    pub const SQL_BYTES_MAX: usize = 32 * 1024;
    pub const DESCRIBE_BYTES_MAX: usize = 16 * 1024;
    pub const DESCRIBE_COLUMNS_MAX: usize = 50;
    pub const SAMPLE_VALUES: usize = 3;
    pub const SAMPLE_CHARS: usize = 40;
    pub const SQL_TIMEOUT_MS: u64 = 60_000;
    pub const PAGE_SIZE: u64 = 1024;
    pub const SHOW_TABLE_ROWS_MAX: usize = 1_000_000;
    pub const SHEET_CARDS_MAX: usize = 200;
}

/// A Data failure as the tools report it. Fields keep the order Node's object spread gives them.
#[derive(Debug, Clone, PartialEq)]
pub struct DataError {
    pub code: String,
    pub message: String,
    fields: Map<String, Value>,
}

impl DataError {
    pub fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.to_owned(),
            message: message.to_owned(),
            fields: Map::new(),
        }
    }

    fn set(mut self, key: &str, value: Value) -> Self {
        self.fields.insert(key.to_owned(), value);
        self
    }

    pub fn with_sql(self, sql: &str) -> Self {
        self.set("sql", Value::String(sql.to_owned()))
    }

    pub fn with_hint(self, hint: &str) -> Self {
        self.set("hint", Value::String(hint.to_owned()))
    }

    pub fn with_line(self, line: u64) -> Self {
        self.set("line", Value::from(line))
    }

    pub fn with_retryable(self) -> Self {
        self.set("retryable", Value::Bool(true))
    }

    pub fn with_candidates(self, candidates: Vec<String>) -> Self {
        self.set("candidates", Value::from(candidates))
    }

    pub fn has(&self, key: &str) -> bool {
        self.fields.contains_key(key)
    }

    pub fn field(&self, key: &str) -> Option<&Value> {
        self.fields.get(key)
    }

    /// `structuredContent` of the tool error.
    pub fn to_value(&self) -> Value {
        let mut object = Map::new();
        object.insert("code".into(), Value::String(self.code.clone()));
        object.insert("message".into(), Value::String(self.message.clone()));
        for (key, value) in &self.fields {
            object.insert(key.clone(), value.clone());
        }
        Value::Object(object)
    }

    /// `dataErrorResult`.
    pub fn tool_result(&self) -> Value {
        let mut text = format!("{}: {}", self.code, self.message);
        if let Some(line) = self
            .fields
            .get("line")
            .and_then(Value::as_u64)
            .filter(|line| *line != 0)
        {
            text.push_str(&format!(" (line {line})"));
        }
        if let Some(hint) = self
            .fields
            .get("hint")
            .and_then(Value::as_str)
            .filter(|hint| !hint.is_empty())
        {
            text.push_str(&format!(" Hint: {hint}"));
        }
        if let Some(candidates) = self
            .fields
            .get("candidates")
            .and_then(Value::as_array)
            .filter(|list| !list.is_empty())
        {
            let names: Vec<&str> = candidates.iter().filter_map(Value::as_str).collect();
            text.push_str(&format!(" Did you mean: {}?", names.join(", ")));
        }
        serde_json::json!({
            "isError": true,
            "content": [{ "type": "text", "text": text }],
            "structuredContent": self.to_value(),
        })
    }
}

/// A successful tool result: the structured object, and the same object as its text.
pub fn ok_result(structured: Value) -> Value {
    let text = serde_json::to_string(&structured).unwrap_or_default();
    serde_json::json!({
        "content": [{ "type": "text", "text": text }],
        "structuredContent": structured,
    })
}

/// `String.prototype.slice(0, n)`, counted in UTF-16 units.
pub fn js_slice(text: &str, n: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().take(n).collect();
    String::from_utf16_lossy(&units)
}

/// `String.prototype.length`.
pub fn js_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `mentionsDataWork`: whether the person's words ask for loading, querying or charting data.
pub fn mentions_data_work(text: &str) -> bool {
    const TERMS: [&str; 22] = [
        "data",
        "csv",
        "tsv",
        "xlsx",
        "xls",
        "parquet",
        "ndjson",
        "json",
        "spreadsheet",
        "sheet",
        "excel",
        "sql",
        "duckdb",
        "database",
        "table",
        "query",
        "chart",
        "graph",
        "plot",
        "pivot",
        "analy",
        "dashboard",
    ];
    let lower = text.to_lowercase();
    TERMS.iter().any(|term| lower.contains(term))
}

/// `botHasData`: its database or its Data sheet exists. Nothing is opened or created.
pub fn bot_has_data(bot_folder: &std::path::Path) -> bool {
    bot_folder.join(DATA_DB_FILE).exists() || bot_folder.join(sheet::SHEET_FILE).exists()
}

/// `ThreadChoices`: each conversation keeps the guide-or-pointer choice of its first turn here, so its stable prompt never
/// changes because of it; capped so the map cannot grow with every thread.
pub fn data_guide(thread_id: &str, decide: impl FnOnce() -> bool) -> bool {
    use std::sync::{Mutex, OnceLock};
    static CHOSEN: OnceLock<Mutex<Vec<(String, bool)>>> = OnceLock::new();
    let mut chosen = CHOSEN
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some((_, guide)) = chosen.iter().find(|(id, _)| id == thread_id) {
        return *guide;
    }
    let guide = decide();
    chosen.push((thread_id.to_owned(), guide));
    if chosen.len() > 5_000 {
        chosen.remove(0);
    }
    guide
}

/// `quoteIdentifier`.
pub fn quote_identifier(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}
