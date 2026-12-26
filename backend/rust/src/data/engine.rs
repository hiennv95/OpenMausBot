//! Pinned Node's `server/data/engine.ts` for the bot's own statements: one DuckDB database per bot at
//! `<bot folder>/data.duckdb`, opened with Node's instance settings, its results kept in `omb_results`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use duckdb::types::{TimeUnit, Value as Duck};
use duckdb::{Config, Connection, InterruptHandle};
use serde_json::{Map, Value, json};

use super::sql::table_identifier_parts;
use super::{DATA_DB_FILE, DATA_RESULTS_SCHEMA, DATA_TMP_DIR, DataError, limits, quote_identifier};

/// The DuckDB version the bundled engine and pinned Node's `@duckdb/node-api` 1.5.6 share.
pub const DUCKDB_VERSION: &str = "v1.5.6";
const SAMPLE_SCAN_ROWS: usize = 1_000;
pub const SMALL_BOX_DUCKDB_MIB: u64 = 192;
pub const SMALL_BOX_BYTES: f64 = 2.5 * 1024.0 * 1024.0 * 1024.0;

#[derive(Debug, Clone, PartialEq)]
pub struct Column {
    pub name: String,
    pub ty: String,
}

/// `RunResult`: JSON cells, bigints and decimals as strings, dates and timestamps as text.
#[derive(Debug, Clone)]
pub struct RunResult {
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Value>>,
    pub row_count: usize,
    pub truncated: bool,
}

/// `instanceSettings`: DuckDB's defaults assume it owns the machine, so memory and threads are capped as Node caps them.
pub fn instance_settings(
    folder: &Path,
    data_dir: &Path,
    env: &dyn Fn(&str) -> Option<String>,
    cpus: usize,
    memory_bytes: f64,
) -> Vec<(String, String)> {
    let small = memory_bytes <= SMALL_BOX_BYTES;
    let quarter = (memory_bytes / 4.0).floor();
    let memory_mib = if small {
        SMALL_BOX_DUCKDB_MIB
    } else {
        ((2.0 * 1024f64.powi(3)).min(quarter) / 1024f64.powi(2))
            .floor()
            .max(256.0) as u64
    };
    let set = |key: &str| env(key).filter(|value| !value.is_empty());
    vec![
        (
            "memory_limit".into(),
            set("OMB_DUCKDB_MEMORY_LIMIT").unwrap_or(format!("{memory_mib}MiB")),
        ),
        (
            "temp_directory".into(),
            folder.join(DATA_TMP_DIR).to_string_lossy().into_owned(),
        ),
        (
            "max_temp_directory_size".into(),
            set("OMB_DUCKDB_MAX_TEMP_SIZE").unwrap_or("20GB".into()),
        ),
        (
            "threads".into(),
            cpus.clamp(1, if small { 2 } else { 4 }).to_string(),
        ),
        (
            "extension_directory".into(),
            data_dir
                .join("duckdb-extensions")
                .join(DUCKDB_VERSION)
                .to_string_lossy()
                .into_owned(),
        ),
        ("autoinstall_known_extensions".into(), "false".into()),
        ("autoload_known_extensions".into(), "true".into()),
        ("allow_persistent_secrets".into(), "false".into()),
        ("preserve_insertion_order".into(), "false".into()),
    ]
}

/// The memory a box offers, as DuckDB itself measures it (its default limit is 80 % of physical or cgroup memory).
pub fn box_memory_bytes() -> f64 {
    let probe = || -> duckdb::Result<f64> {
        let conn = Connection::open_in_memory()?;
        conn.query_row("SELECT current_setting('memory_limit')", [], |row| {
            row.get::<_, String>(0)
        })
        .map(|text| parse_size(&text).unwrap_or(0.0) / 0.8)
    };
    probe().unwrap_or(0.0)
}

fn parse_size(text: &str) -> Option<f64> {
    let (number, unit) = text.trim().split_once(' ')?;
    let value: f64 = number.parse().ok()?;
    let scale = match unit {
        "bytes" => 1.0,
        "KiB" => 1024.0,
        "MiB" => 1024f64.powi(2),
        "GiB" => 1024f64.powi(3),
        "TiB" => 1024f64.powi(4),
        "KB" => 1e3,
        "MB" => 1e6,
        "GB" => 1e9,
        "TB" => 1e12,
        _ => return None,
    };
    Some(value * scale)
}

/// One connection to a bot's open database, one statement at a time.
pub struct BotDb {
    conn: Connection,
    interrupt: Arc<InterruptHandle>,
    reserved: HashSet<String>,
}

#[derive(Debug, Clone)]
pub(super) struct CatalogEntry {
    catalog: String,
    schema: String,
    name: String,
    pub(super) view: bool,
    qualify_catalog: bool,
}

fn duck_message(error: &duckdb::Error) -> String {
    match error {
        duckdb::Error::DuckDBFailure(_, Some(message)) => message.clone(),
        other => other.to_string(),
    }
}

fn parse_line(message: &str) -> Option<u64> {
    let regex = regex::Regex::new(r"\bLINE (\d+):").ok()?;
    regex.captures(message)?.get(1)?.as_str().parse().ok()
}

/// `missingTableName`.
pub fn missing_table_name(message: &str) -> Option<String> {
    let regex = regex::Regex::new(r#"Table with name "?([^"\n]+?)"? does not exist"#).ok()?;
    Some(regex.captures(message)?.get(1)?.as_str().to_owned())
}

/// `failureFrom` for a statement DuckDB refused or that was interrupted.
pub fn failure_from(message: String, sql: &str, interrupted: Option<Interrupted>) -> DataError {
    match interrupted {
        Some(Interrupted::Timeout) => DataError::new("timeout", &message)
            .with_sql(sql)
            .with_retryable()
            .with_hint(&format!(
                "Stopped after {} ms. Narrow the query or aggregate first.",
                limits::SQL_TIMEOUT_MS
            )),
        Some(Interrupted::Cancelled) => DataError::new("cancelled", &message).with_sql(sql),
        None if message.starts_with("Permission Error")
            && message.contains("disabled by configuration") =>
        {
            DataError::new(
                "source_unsupported",
                "Only files in this conversation's own folders can be read.",
            )
            .with_sql(sql)
            .with_hint("Copy the file into the working folder, then read it from there.")
        }
        None => {
            let line = parse_line(&message);
            let code = if missing_table_name(&message).is_some() {
                "table_not_found"
            } else {
                "sql_error"
            };
            let error = DataError::new(code, &message).with_sql(sql);
            match line {
                Some(line) => error.with_line(line),
                None => error,
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Interrupted {
    Timeout,
    Cancelled,
}

/// What a watcher outside the statement saw: why it interrupted, and when the current statement started (its timeout
/// is per statement, as Node's lane times each one).
pub struct Watch {
    base: Instant,
    started_ms: std::sync::atomic::AtomicU64,
    cause: std::sync::atomic::AtomicU8,
}

impl Default for Watch {
    fn default() -> Self {
        Self {
            base: Instant::now(),
            started_ms: Default::default(),
            cause: Default::default(),
        }
    }
}

impl Watch {
    pub fn begin(&self) {
        use std::sync::atomic::Ordering;
        self.started_ms
            .store(self.base.elapsed().as_millis() as u64, Ordering::SeqCst);
    }

    /// Milliseconds the current statement has run.
    pub fn running_ms(&self) -> u64 {
        use std::sync::atomic::Ordering;
        (self.base.elapsed().as_millis() as u64)
            .saturating_sub(self.started_ms.load(Ordering::SeqCst))
    }

    /// The first cause sticks.
    pub fn stop(&self, cause: Interrupted) {
        use std::sync::atomic::Ordering;
        let code = match cause {
            Interrupted::Timeout => 1,
            Interrupted::Cancelled => 2,
        };
        let _ = self
            .cause
            .compare_exchange(0, code, Ordering::SeqCst, Ordering::SeqCst);
    }

    pub fn cause(&self) -> Option<Interrupted> {
        use std::sync::atomic::Ordering;
        match self.cause.load(Ordering::SeqCst) {
            1 => Some(Interrupted::Timeout),
            2 => Some(Interrupted::Cancelled),
            _ => None,
        }
    }
}

pub(super) fn to_count(cell: Option<&Value>) -> usize {
    match cell {
        Some(Value::String(text)) => text.parse::<f64>().map_or(0, |n| n as usize),
        Some(Value::Number(number)) => number.as_f64().map_or(0, |n| n as usize),
        _ => 0,
    }
}

/// `Math.round(x)` for the percentages Node reports.
fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// A number as `JSON.stringify` writes it: integral values without a fraction.
pub fn js_number(x: f64) -> Value {
    if x.is_finite() && x.fract() == 0.0 && x.abs() < 9_007_199_254_740_992.0 {
        json!(x as i64)
    } else if x.is_finite() {
        json!(x)
    } else {
        Value::Null
    }
}

pub use super::{js_len, js_slice};

const PLAIN_IDENTIFIER: &str = r"^[a-z_][a-z0-9_]*$";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadRoot {
    Directory(PathBuf),
    File(PathBuf),
}

impl BotDb {
    /// Opens (creating) `<folder>/data.duckdb` with Node's instance settings and the results schema.
    ///
    /// Security: statements reach files only inside `roots`, besides this database and its temporary folder. DuckDB
    /// 1.5.6 resolves links before it checks a path, and neither setting can be changed back while the database is open.
    pub fn open(
        folder: &Path,
        settings: &[(String, String)],
        roots: &[ReadRoot],
    ) -> Result<Self, DataError> {
        std::fs::create_dir_all(folder)
            .map_err(|error| DataError::new("engine_unavailable", &error.to_string()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700));
        }
        let open = || -> duckdb::Result<Self> {
            let mut config = Config::default();
            for (key, value) in settings {
                config = config.with(key, value)?;
            }
            let conn = Connection::open_with_flags(folder.join(DATA_DB_FILE), config)?;
            conn.execute_batch(&format!(
                "CREATE SCHEMA IF NOT EXISTS {DATA_RESULTS_SCHEMA}"
            ))?;
            let mut statement = conn.prepare(
                "SELECT keyword_name FROM duckdb_keywords() WHERE keyword_category = 'reserved'",
            )?;
            let reserved = statement
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<duckdb::Result<Vec<_>>>()?
                .into_iter()
                .map(|keyword| keyword.to_lowercase())
                .collect();
            drop(statement);
            let mut directories = Vec::new();
            let mut files = Vec::new();
            for root in roots {
                let (path, allowed) = match root {
                    ReadRoot::Directory(path) => (path, &mut directories),
                    ReadRoot::File(path) if path.is_file() => (path, &mut files),
                    ReadRoot::File(_) => continue,
                };
                if path.canonicalize().as_ref().ok() == Some(path) {
                    allowed.push(format!("'{}'", path.to_string_lossy().replace('\'', "''")));
                }
            }
            conn.execute_batch(&format!(
                "SET allowed_directories = [{}]; SET allowed_paths = [{}]; SET enable_external_access = false",
                directories.join(", "), files.join(", ")
            ))?;
            let interrupt = conn.interrupt_handle();
            Ok(Self {
                conn,
                interrupt,
                reserved,
            })
        };
        open().map_err(|error| DataError::new("engine_unavailable", &duck_message(&error)))
    }

    /// Another connection to the same open database, with statements and temporary tables of its own.
    pub fn second(&self) -> Result<Self, DataError> {
        let conn = self
            .conn
            .try_clone()
            .map_err(|error| DataError::new("engine_unavailable", &duck_message(&error)))?;
        Ok(Self {
            interrupt: conn.interrupt_handle(),
            conn,
            reserved: self.reserved.clone(),
        })
    }

    pub fn interrupt_handle(&self) -> Arc<InterruptHandle> {
        self.interrupt.clone()
    }

    /// Resolve the literal file arguments of Data tab readers using DuckDB's parser.
    pub fn resolve_panel_sql(&self, sql: &str, scope: &super::load::LoadScope) -> Option<String> {
        let ast: String = self
            .conn
            .query_row(
                "SELECT CAST(json_serialize_sql(CAST(? AS VARCHAR)) AS VARCHAR)",
                [sql],
                |row| row.get(0),
            )
            .ok()?;
        let mut ast: Value = crate::json_input::from_slice(ast.as_bytes()).ok()?;
        if ast["error"] != false || !super::sql::resolve_file_arguments(&mut ast, scope) {
            return None;
        }
        self.conn
            .query_row(
                "SELECT json_deserialize_sql(CAST(? AS JSON))",
                [ast.to_string()],
                |row| row.get(0),
            )
            .ok()
    }

    /// One statement on the bot's connection; at most `max_rows` rows are kept, all are counted.
    pub fn run(&self, sql: &str, max_rows: usize) -> Result<RunResult, String> {
        let mut statement = self
            .conn
            .prepare(sql)
            .map_err(|error| duck_message(&error))?;
        let mut rows = statement.query([]).map_err(|error| duck_message(&error))?;
        let mut kept = Vec::new();
        let mut row_count = 0usize;
        let mut types: Vec<String> = Vec::new();
        let mut names: Vec<String> = Vec::new();
        let mut first = true;
        while let Some(row) = rows.next().map_err(|error| duck_message(&error))? {
            let statement = row.as_ref();
            if first {
                first = false;
                names = statement.column_names();
                types = (0..statement.column_count())
                    .map(|index| type_name(statement, index))
                    .collect();
            }
            if kept.len() < max_rows {
                let mut cells = Vec::with_capacity(names.len());
                for (index, ty) in types.iter().enumerate() {
                    let value: Duck = row.get(index).map_err(|error| duck_message(&error))?;
                    cells.push(cell(value, ty));
                }
                kept.push(cells);
            }
            row_count += 1;
        }
        drop(rows);
        if first {
            names = statement.column_names();
            types = (0..statement.column_count())
                .map(|index| type_name(&statement, index))
                .collect();
        }
        let columns = names
            .into_iter()
            .zip(types)
            .map(|(name, ty)| Column { name, ty })
            .collect();
        Ok(RunResult {
            columns,
            truncated: kept.len() < row_count,
            rows: kept,
            row_count,
        })
    }

    /// `run` with Node's failure shape; `label` is the SQL a failure reports.
    pub fn statement(
        &self,
        sql: &str,
        label: &str,
        max_rows: usize,
        watch: &Watch,
    ) -> Result<RunResult, DataError> {
        watch.begin();
        self.run(sql, max_rows).map_err(|message| {
            let error = failure_from(message, label, watch.cause());
            if error.code == "table_not_found"
                && let Some(wanted) = missing_table_name(&error.message)
            {
                let candidates = self.candidates(&wanted).unwrap_or_default();
                return error.with_candidates(candidates);
            }
            error
        })
    }

    fn catalog(&self, temporary: bool) -> Result<Vec<CatalogEntry>, DataError> {
        let catalogs = if temporary {
            "(table_catalog = current_database() OR table_catalog = 'temp')"
        } else {
            "table_catalog = current_database()"
        };
        let sql = format!(
            "SELECT table_catalog, table_schema, table_name, table_type FROM information_schema.tables WHERE {catalogs} AND table_schema NOT IN ('information_schema', 'pg_catalog') ORDER BY table_schema, table_name"
        );
        let result = self
            .run(&sql, usize::MAX)
            .map_err(|message| failure_from(message, &sql, None))?;
        Ok(result
            .rows
            .iter()
            .map(|row| CatalogEntry {
                catalog: js_text(row.first()),
                schema: js_text(row.get(1)),
                name: js_text(row.get(2)),
                view: js_text(row.get(3)) == "VIEW",
                qualify_catalog: false,
            })
            .collect())
    }

    pub(super) fn display_name(entry: &CatalogEntry) -> String {
        if entry.schema == "main" {
            entry.name.clone()
        } else {
            format!("{}.{}", entry.schema, entry.name)
        }
    }

    pub(super) fn qualified(&self, entry: &CatalogEntry) -> String {
        let plain = regex::Regex::new(PLAIN_IDENTIFIER).expect("plain identifier pattern");
        let part = |name: &str| {
            if plain.is_match(name) && !self.reserved.contains(name) {
                name.to_owned()
            } else {
                quote_identifier(name)
            }
        };
        let catalog = if entry.qualify_catalog || entry.catalog == "temp" {
            format!("{}.", part(&entry.catalog))
        } else {
            String::new()
        };
        format!("{catalog}{}.{}", part(&entry.schema), part(&entry.name))
    }

    fn split_identifier(text: &str) -> Vec<String> {
        let mut parts = Vec::new();
        let mut current = String::new();
        let mut quoted = false;
        let chars: Vec<char> = text.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            let ch = chars[i];
            if ch == '"' {
                if quoted && chars.get(i + 1) == Some(&'"') {
                    current.push('"');
                    i += 1;
                } else {
                    quoted = !quoted;
                }
            } else if ch == '.' && !quoted {
                parts.push(std::mem::take(&mut current));
            } else {
                current.push(ch);
            }
            i += 1;
        }
        parts.push(current);
        parts
            .into_iter()
            .map(|part| js_trim(&part).to_owned())
            .collect()
    }

    pub(super) fn lookup(&self, name: &str) -> Result<CatalogEntry, DataError> {
        let parts =
            table_identifier_parts(name).unwrap_or_else(|| Self::split_identifier(js_trim(name)));
        let table = parts.last().cloned().unwrap_or_default();
        let schema = (parts.len() > 1).then(|| parts[parts.len() - 2].clone());
        let catalog = (parts.len() == 3).then(|| parts[0].clone());
        if table.is_empty() {
            return Err(DataError::new("invalid_input", "A table name is required."));
        }
        if parts.len() > 3 {
            return Err(DataError::new(
                "invalid_input",
                "A table name has at most three identifier parts.",
            ));
        }
        let entries = self.catalog(true)?;
        let in_catalog: Vec<&CatalogEntry> = entries
            .iter()
            .filter(|entry| {
                catalog
                    .as_ref()
                    .is_none_or(|catalog| entry.catalog.to_lowercase() == catalog.to_lowercase())
            })
            .collect();
        let in_schema: Vec<&CatalogEntry> = in_catalog
            .into_iter()
            .filter(|entry| {
                schema.as_ref().is_none_or(|schema| {
                    entry.schema == *schema || entry.schema.to_lowercase() == schema.to_lowercase()
                })
            })
            .collect();
        let rank = |entry: &CatalogEntry| {
            if entry.schema == "main" {
                0
            } else if entry.schema == DATA_RESULTS_SCHEMA {
                1
            } else {
                2
            }
        };
        let mut exact: Vec<&CatalogEntry> = in_schema
            .iter()
            .copied()
            .filter(|entry| entry.name == table)
            .collect();
        exact.sort_by_key(|entry| rank(entry));
        let mut folded: Vec<&CatalogEntry> = in_schema
            .iter()
            .copied()
            .filter(|entry| entry.name.to_lowercase() == table.to_lowercase())
            .collect();
        folded.sort_by_key(|entry| rank(entry));
        let found = folded
            .iter()
            .find(|entry| entry.catalog == "temp")
            .or(exact.first())
            .or(folded.first())
            .map(|entry| (*entry).clone());
        if let Some(mut found) = found {
            if catalog.is_some() {
                found.qualify_catalog = true;
            }
            return Ok(found);
        }
        let names: Vec<String> = entries.iter().map(Self::display_name).collect();
        Err(DataError::new(
            "table_not_found",
            &format!("Table {} does not exist.", js_trim(name)),
        )
        .with_candidates(close_names(&table, &names, 5)))
    }

    fn candidates(&self, wanted: &str) -> Result<Vec<String>, DataError> {
        let entries = self.catalog(false)?;
        let table = Self::split_identifier(wanted)
            .pop()
            .unwrap_or_else(|| wanted.to_owned());
        let names: Vec<String> = entries.iter().map(Self::display_name).collect();
        Ok(close_names(&table, &names, 5))
    }

    pub fn resolve_table(&self, name: &str) -> Result<String, DataError> {
        let entry = self.lookup(name)?;
        Ok(self.qualified(&entry))
    }

    /// `listTables`: every table but the kept results, with its exact row count.
    pub fn list_tables(&self) -> Result<Vec<(String, String, usize)>, DataError> {
        let entries: Vec<CatalogEntry> = self
            .catalog(false)?
            .into_iter()
            .filter(|entry| entry.schema != DATA_RESULTS_SCHEMA)
            .collect();
        if entries.is_empty() {
            return Ok(Vec::new());
        }
        let count_sql = format!(
            "SELECT {}",
            entries
                .iter()
                .map(|entry| format!("(SELECT count(*) FROM {})", self.qualified(entry)))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let counts = self
            .run(&count_sql, 1)
            .map_err(|message| failure_from(message, &count_sql, None))?;
        let row = counts.rows.first().cloned().unwrap_or_default();
        Ok(entries
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                let qualified = self.qualified(entry);
                let sql_name = if entry.schema == "main" {
                    qualified["main.".len()..].to_owned()
                } else {
                    qualified
                };
                (
                    Self::display_name(entry),
                    sql_name,
                    to_count(row.get(index)),
                )
            })
            .collect())
    }

    /// `source`: a table name resolves through the catalog; anything else is described as a subquery.
    fn source(&self, target: &str) -> Result<String, DataError> {
        let text = strip_terminators(js_trim(target));
        let display_name = regex::Regex::new(r#"^[\w."$ -]+$"#)
            .expect("display name")
            .is_match(&text)
            && !regex::RegexBuilder::new(r"\s(?:from|select|with|values)\s")
                .case_insensitive(true)
                .build()
                .expect("verbs")
                .is_match(&text)
            && !regex::RegexBuilder::new(
                r"^(?:select|with|from|values|pivot|unpivot|show|describe)\b",
            )
            .case_insensitive(true)
            .build()
            .expect("leading verb")
            .is_match(&text);
        if table_identifier_parts(&text).is_some() || display_name {
            return self.resolve_table(&text);
        }
        Ok(format!("({text}) AS omb_described"))
    }

    /// `columnsOf`.
    pub(super) fn columns_of(
        &self,
        from: &str,
        watch: &Watch,
    ) -> Result<Vec<Map<String, Value>>, DataError> {
        let describe_sql = if from.starts_with('(') {
            format!("DESCRIBE SELECT * FROM {from}")
        } else {
            format!("DESCRIBE {from}")
        };
        let described = self.statement(&describe_sql, &describe_sql, usize::MAX, watch)?;
        Ok(described
            .rows
            .iter()
            .map(|row| {
                let mut column = Map::new();
                column.insert("name".into(), Value::String(js_text(row.first())));
                column.insert("type".into(), Value::String(js_text(row.get(1))));
                column
            })
            .collect())
    }

    /// `aggregate`: the row count, and each column's empty share, distinct estimate and range.
    pub(super) fn aggregate(
        &self,
        from: &str,
        columns: &mut [Map<String, Value>],
        watch: &Watch,
    ) -> Result<usize, DataError> {
        let count_sql = format!("SELECT count(*) FROM {from}");
        let count = self.statement(&count_sql, &count_sql, usize::MAX, watch)?;
        let row_count = to_count(count.rows.first().and_then(|row| row.first()));
        if !columns.is_empty() {
            let quoted = |column: &Map<String, Value>| {
                quote_identifier(column["name"].as_str().unwrap_or_default())
            };
            let nulls_sql = format!(
                "SELECT {} FROM {from}",
                columns
                    .iter()
                    .map(|column| format!("count({0}), approx_count_distinct({0})", quoted(column)))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            let nulls = self.statement(&nulls_sql, &nulls_sql, usize::MAX, watch)?;
            let null_row = nulls.rows.first().cloned().unwrap_or_default();
            for (index, column) in columns.iter_mut().enumerate() {
                let non_null = to_count(null_row.get(index * 2));
                let pct = if row_count == 0 {
                    0.0
                } else {
                    js_round(
                        ((row_count - non_null.min(row_count)) as f64 / row_count as f64) * 1000.0,
                    ) / 10.0
                };
                column.insert("nullPct".into(), js_number(pct));
                column.insert(
                    "approxUnique".into(),
                    json!(to_count(null_row.get(index * 2 + 1))),
                );
            }
            let comparable: Vec<usize> = (0..columns.len())
                .filter(|&index| {
                    comparable_type(columns[index]["type"].as_str().unwrap_or_default())
                })
                .collect();
            if !comparable.is_empty() {
                let range_sql = format!(
                    "SELECT {} FROM {from}",
                    comparable
                        .iter()
                        .map(|&index| format!(
                            "CAST(min({0}) AS VARCHAR), CAST(max({0}) AS VARCHAR)",
                            quoted(&columns[index])
                        ))
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                let range = self.statement(&range_sql, &range_sql, usize::MAX, watch)?;
                let range_row = range.rows.first().cloned().unwrap_or_default();
                for (slot, &index) in comparable.iter().enumerate() {
                    columns[index].insert(
                        "min".into(),
                        range_row.get(slot * 2).cloned().unwrap_or(Value::Null),
                    );
                    columns[index].insert(
                        "max".into(),
                        range_row.get(slot * 2 + 1).cloned().unwrap_or(Value::Null),
                    );
                }
            }
        }
        Ok(row_count)
    }

    /// `describe`: names and types, then Node's two-pass profile and distinct samples for the first 50 columns.
    pub fn describe(
        &self,
        target: &str,
        watch: &Watch,
    ) -> Result<(usize, Vec<Map<String, Value>>), DataError> {
        let from = self.source(target)?;
        let all = self.columns_of(&from, watch)?;
        let profiled_len = all.len().min(limits::DESCRIBE_COLUMNS_MAX);
        let mut columns: Vec<Map<String, Value>> = all[..profiled_len].to_vec();
        let row_count = self.aggregate(&from, &mut columns, watch)?;
        if !columns.is_empty() {
            let quoted = |column: &Map<String, Value>| {
                quote_identifier(column["name"].as_str().unwrap_or_default())
            };
            let samples_sql = format!(
                "SELECT {} FROM (SELECT * FROM {from} LIMIT {SAMPLE_SCAN_ROWS})",
                columns
                    .iter()
                    .map(|column| format!(
                        "list(DISTINCT CAST({0} AS VARCHAR)) FILTER (WHERE {0} IS NOT NULL)[1:{1}]",
                        quoted(column),
                        limits::SAMPLE_VALUES
                    ))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            let samples = self.statement(&samples_sql, &samples_sql, usize::MAX, watch)?;
            let sample_row = samples.rows.first().cloned().unwrap_or_default();
            for (index, column) in columns.iter_mut().enumerate() {
                let values = match sample_row.get(index) {
                    Some(Value::String(text)) => {
                        serde_json::from_str::<Value>(text).unwrap_or(json!([]))
                    }
                    Some(other) => other.clone(),
                    None => Value::Null,
                };
                let sample: Vec<Value> = values
                    .as_array()
                    .map(|items| {
                        items
                            .iter()
                            .map(|item| {
                                Value::String(js_slice(&js_string_of(item), limits::SAMPLE_CHARS))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                column.insert("sample".into(), Value::Array(sample));
            }
        }
        columns.extend(all[profiled_len..].iter().cloned());
        Ok((row_count, columns))
    }

    /// `listTables`' columns: each table's names and types, keyed by the name `list_tables` shows.
    pub(super) fn table_columns(&self) -> Result<Vec<(String, Vec<Column>)>, DataError> {
        let sql = "SELECT table_schema, table_name, column_name, data_type FROM information_schema.columns WHERE table_catalog = current_database() ORDER BY table_schema, table_name, ordinal_position";
        let listed = self
            .run(sql, usize::MAX)
            .map_err(|message| failure_from(message, sql, None))?;
        let mut tables: Vec<(String, Vec<Column>)> = Vec::new();
        for row in &listed.rows {
            let (schema, table) = (js_text(row.first()), js_text(row.get(1)));
            let shown = if schema == "main" {
                table
            } else {
                format!("{schema}.{table}")
            };
            let column = Column {
                name: js_text(row.get(2)),
                ty: js_text(row.get(3)),
            };
            match tables.last_mut() {
                Some((name, columns)) if *name == shown => columns.push(column),
                _ => tables.push((shown, vec![column])),
            }
        }
        Ok(tables)
    }

    /// `dropResult`.
    pub(super) fn drop_result(&self, name: &str, watch: &Watch) -> Result<(), DataError> {
        result_name(name)?;
        let sql = format!("DROP TABLE IF EXISTS {DATA_RESULTS_SCHEMA}.{name}");
        self.statement(&sql, &sql, 0, watch).map(drop)
    }

    /// `materialise`: `CREATE OR REPLACE TABLE omb_results.<name> AS <sql>`, then its columns from `DESCRIBE`.
    pub fn materialise(
        &self,
        sql: &str,
        name: &str,
        watch: &Watch,
    ) -> Result<(String, Vec<Column>, usize), DataError> {
        result_name(name)?;
        let table = format!("{DATA_RESULTS_SCHEMA}.{name}");
        let body = strip_terminators(js_trim(sql));
        let create = format!("CREATE OR REPLACE TABLE {table} AS {body}");
        let created = self.statement(&create, sql, usize::MAX, watch)?;
        let described = self.statement(&format!("DESCRIBE {table}"), sql, usize::MAX, watch)?;
        let columns = described
            .rows
            .iter()
            .map(|row| Column {
                name: js_text(row.first()),
                ty: js_text(row.get(1)),
            })
            .collect();
        Ok((
            table,
            columns,
            to_count(created.rows.first().and_then(|row| row.first())),
        ))
    }
}

fn result_name(name: &str) -> Result<(), DataError> {
    if regex::Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*$")
        .expect("result name")
        .is_match(name)
    {
        return Ok(());
    }
    Err(DataError::new(
        "invalid_input",
        &format!(
            "Result name \"{name}\" must be a plain identifier (letters, digits, underscore)."
        ),
    ))
}

/// `sql.trim().replace(/;+\s*$/, "")`.
fn strip_terminators(text: &str) -> String {
    let regex = regex::Regex::new(r";+\s*$").expect("terminators");
    regex.replace(text, "").into_owned()
}

/// `String.prototype.trim`.
pub fn js_trim(text: &str) -> &str {
    text.trim_matches(|ch: char| ch.is_whitespace() || ch == '\u{feff}')
}

fn js_text(cell: Option<&Value>) -> String {
    cell.map(js_string_of).unwrap_or_else(|| "undefined".into())
}

/// `String(value)` for a JSON cell.
pub fn js_string_of(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "null".into(),
        other => other.to_string(),
    }
}

fn comparable_type(ty: &str) -> bool {
    let blocked = ["STRUCT", "MAP", "UNION", "JSON", "GEOMETRY", "VARIANT"];
    !blocked.iter().any(|prefix| ty.starts_with(prefix)) && !ty.contains('[') && !ty.contains(']')
}

/// `levenshtein`.
fn levenshtein(a: &[char], b: &[char]) -> usize {
    if a == b {
        return 0;
    }
    if a.is_empty() || b.is_empty() {
        return a.len().max(b.len());
    }
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut current = vec![i];
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            current.push(
                (previous[j] + 1)
                    .min(current[j - 1] + 1)
                    .min(previous[j - 1] + cost),
            );
        }
        previous = current;
    }
    previous[b.len()]
}

/// `closeNames`. `localeCompare` is approximated by a case-insensitive comparison, lower case first on a tie.
pub fn close_names(wanted: &str, names: &[String], max: usize) -> Vec<String> {
    let target: Vec<char> = wanted.to_lowercase().chars().collect();
    let target_text: String = target.iter().collect();
    let budget = 2.max(target.len() / 3);
    let mut entries: Vec<(String, usize, bool)> = names
        .iter()
        .filter_map(|name| {
            let folded = name.to_lowercase();
            let distance = levenshtein(&target, &folded.chars().collect::<Vec<_>>());
            let prefix = folded.starts_with(&target_text) || target_text.starts_with(&folded);
            let related = prefix || folded.contains(&target_text);
            (related || distance <= budget).then(|| (name.clone(), distance, prefix))
        })
        .collect();
    entries.sort_by(|x, y| {
        y.2.cmp(&x.2).then(x.1.cmp(&y.1)).then_with(|| {
            x.0.to_lowercase()
                .cmp(&y.0.to_lowercase())
                .then_with(|| y.0.cmp(&x.0))
        })
    });
    entries.into_iter().take(max).map(|entry| entry.0).collect()
}

/// DuckDB's name for a result column's type, as `DuckDBType.toString()` prints it.
fn type_name(statement: &duckdb::Statement<'_>, index: usize) -> String {
    logical_name(&statement.column_logical_type(index))
}

fn logical_name(handle: &duckdb::core::LogicalTypeHandle) -> String {
    use duckdb::core::LogicalTypeId as Id;
    if let Some(alias) = handle.get_alias().filter(|alias| !alias.is_empty()) {
        return alias;
    }
    match handle.id() {
        Id::Boolean => "BOOLEAN".into(),
        Id::Tinyint => "TINYINT".into(),
        Id::Smallint => "SMALLINT".into(),
        Id::Integer => "INTEGER".into(),
        Id::Bigint => "BIGINT".into(),
        Id::Hugeint => "HUGEINT".into(),
        Id::UHugeint => "UHUGEINT".into(),
        Id::UTinyint => "UTINYINT".into(),
        Id::USmallint => "USMALLINT".into(),
        Id::UInteger => "UINTEGER".into(),
        Id::UBigint => "UBIGINT".into(),
        Id::Float => "FLOAT".into(),
        Id::Double => "DOUBLE".into(),
        Id::Decimal => format!(
            "DECIMAL({},{})",
            handle.decimal_width(),
            handle.decimal_scale()
        ),
        Id::Timestamp => "TIMESTAMP".into(),
        Id::TimestampS => "TIMESTAMP_S".into(),
        Id::TimestampMs => "TIMESTAMP_MS".into(),
        Id::TimestampNs => "TIMESTAMP_NS".into(),
        Id::TimestampTZ => "TIMESTAMP WITH TIME ZONE".into(),
        Id::Date => "DATE".into(),
        Id::Time => "TIME".into(),
        Id::TimeTZ => "TIME WITH TIME ZONE".into(),
        Id::Interval => "INTERVAL".into(),
        Id::Varchar => "VARCHAR".into(),
        Id::Blob => "BLOB".into(),
        Id::Uuid => "UUID".into(),
        Id::List => format!("{}[]", logical_name(&handle.child(0))),
        Id::Map => format!(
            "MAP({}, {})",
            logical_name(&handle.child(0)),
            logical_name(&handle.child(1))
        ),
        Id::Struct => format!(
            "STRUCT({})",
            (0..handle.num_children())
                .map(|index| format!(
                    "{} {}",
                    struct_field(&handle.child_name(index)),
                    logical_name(&handle.child(index))
                ))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        other => format!("{other:?}").to_uppercase(),
    }
}

fn struct_field(name: &str) -> String {
    let plain = regex::Regex::new(PLAIN_IDENTIFIER).expect("plain identifier pattern");
    if plain.is_match(name) {
        name.to_owned()
    } else {
        quote_identifier(name)
    }
}

/// One cell as `JsonDuckDBValueConverter` gives it, objects and arrays as their JSON text.
fn cell(value: Duck, ty: &str) -> Value {
    match json_value(value, ty) {
        nested @ (Value::Array(_) | Value::Object(_)) => {
            Value::String(serde_json::to_string(&nested).unwrap_or_default())
        }
        other => other,
    }
}

fn float(x: f64) -> Value {
    if x.is_finite() {
        js_number(x)
    } else if x.is_nan() {
        json!("NaN")
    } else if x > 0.0 {
        json!("Infinity")
    } else {
        json!("-Infinity")
    }
}

fn json_value(value: Duck, ty: &str) -> Value {
    match value {
        Duck::Null => Value::Null,
        Duck::Boolean(flag) => json!(flag),
        Duck::TinyInt(n) => json!(n),
        Duck::SmallInt(n) => json!(n),
        Duck::Int(n) => json!(n),
        Duck::UTinyInt(n) => json!(n),
        Duck::USmallInt(n) => json!(n),
        Duck::UInt(n) => json!(n),
        Duck::BigInt(n) => json!(n.to_string()),
        Duck::UBigInt(n) => json!(n.to_string()),
        Duck::HugeInt(n) => json!(n.to_string()),
        Duck::UHugeInt(n) => json!(n.to_string()),
        Duck::Float(x) => float(f64::from(x)),
        Duck::Double(x) => float(x),
        Duck::Decimal(decimal) => json!(decimal.to_string()),
        Duck::Text(text) => json!(text),
        Duck::Blob(bytes) => json!(format!("<blob {} bytes>", bytes.len())),
        Duck::Date32(days) => json!(format_date(i64::from(days))),
        Duck::Time64(unit, value) => {
            json!(format_time(micros(unit, value).rem_euclid(86_400_000_000)))
        }
        Duck::Timestamp(unit, value) => {
            let text = format_timestamp(micros(unit, value));
            json!(if ty.starts_with("TIMESTAMP WITH TIME ZONE") {
                format!("{text}+00")
            } else {
                text
            })
        }
        Duck::List(items) | Duck::Array(items) => {
            let child = ty.strip_suffix("[]").unwrap_or(ty);
            Value::Array(
                items
                    .into_iter()
                    .map(|item| json_value(item, child))
                    .collect(),
            )
        }
        Duck::Enum(text) => json!(text),
        Duck::Struct(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, value)| (key.clone(), json_value(value.clone(), "")))
                .collect(),
        ),
        other => json!(format!("{other:?}")),
    }
}

fn micros(unit: TimeUnit, value: i64) -> i64 {
    match unit {
        TimeUnit::Second => value.saturating_mul(1_000_000),
        TimeUnit::Millisecond => value.saturating_mul(1_000),
        TimeUnit::Microsecond => value,
        TimeUnit::Nanosecond => value / 1_000,
    }
}

fn format_date(days: i64) -> String {
    let epoch = jiff::civil::date(1970, 1, 1);
    match epoch.checked_add(jiff::Span::new().days(days)) {
        Ok(date) => date.to_string(),
        Err(_) => days.to_string(),
    }
}

fn format_time(micros_of_day: i64) -> String {
    let seconds = micros_of_day / 1_000_000;
    let fraction = micros_of_day % 1_000_000;
    let mut text = format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        (seconds / 60) % 60,
        seconds % 60
    );
    if fraction != 0 {
        let digits = format!("{fraction:06}");
        text.push('.');
        text.push_str(digits.trim_end_matches('0'));
    }
    text
}

fn format_timestamp(micros: i64) -> String {
    let days = micros.div_euclid(86_400_000_000);
    format!(
        "{} {}",
        format_date(days),
        format_time(micros.rem_euclid(86_400_000_000))
    )
}

/// How long ago `started` was, in whole milliseconds, as `Math.round(performance.now() - started)`.
pub fn elapsed_ms(started: Instant) -> u64 {
    started.elapsed().as_millis() as u64
}

pub fn folder_for(data_dir: &Path, bot_id: &str) -> PathBuf {
    data_dir.join("bots").join(bot_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_names_rank_prefixes_then_distance() {
        let names = vec![
            "sales".to_owned(),
            "sale_items".to_owned(),
            "people".to_owned(),
        ];
        assert_eq!(
            close_names("sale", &names, 5),
            vec!["sales".to_owned(), "sale_items".to_owned()]
        );
        assert!(close_names("zzz", &names, 5).is_empty());
    }

    #[test]
    fn temporal_text_matches_duckdb() {
        assert_eq!(format_date(19_723), "2024-01-01");
        assert_eq!(
            format_timestamp(1_704_103_200_500_000),
            "2024-01-01 10:00:00.5"
        );
    }
}
