//! Pinned Node 7e949472's `data_load` (`planLoad` and `loadData` in `server/data/tools.ts`) for local files: csv, tsv,
//! txt, json, ndjson and parquet, one file, a folder or a glob, compressed or not.
//!
//! Security: Node reads any file the server can. Here a source must lie, links resolved, inside one of the
//! conversation's folders, and every file a folder or glob matches is checked before DuckDB opens it. DuckDB checks
//! each file again as it opens it. Known open risk: a file swapped for a link between that check and the open
//! (milind-soni/OpenMausBot#9726).

use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;
use std::time::Instant;

use regex::Regex;
use serde_json::{Map, Value, json};

use super::cards::unsaved;
use super::engine::{self, BotDb, Watch};
use super::service::Bot;
use super::tools::bound_columns;
use super::{DataError, limits};

const LOAD_COLUMNS_MAX: usize = 200;
pub const FOLDER_ENTRIES_MAX: usize = 20_000;

/// Where one conversation's `data_load` and `data_sql` may read files.
#[derive(Debug, Clone)]
pub struct LoadScope {
    /// Relative sources start here.
    pub cwd: PathBuf,
    pub roots: Vec<PathBuf>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Reader {
    Csv,
    Tsv,
    Json,
    Parquet,
}

impl Reader {
    fn name(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Tsv => "tsv",
            Self::Json => "json",
            Self::Parquet => "parquet",
        }
    }
}

struct Plan {
    kind: &'static str,
    source: String,
    stem: String,
    reader: Reader,
    /// The paths or globs Node hands DuckDB.
    targets: Vec<String>,
    many: bool,
    warnings: Vec<String>,
}

fn unsupported(message: &str) -> DataError {
    DataError::new("source_unsupported", message)
}

fn literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

fn identifier(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn escape_glob(path: &str) -> String {
    path.chars().fold(String::new(), |mut out, ch| {
        if matches!(ch, '*' | '?' | '[' | ']') {
            out.push('[');
            out.push(ch);
            out.push(']');
        } else {
            out.push(ch);
        }
        out
    })
}

fn without_compression(path: &str) -> &str {
    let lower = path.to_ascii_lowercase();
    [".gz", ".zst", ".zstd", ".bz2"]
        .iter()
        .find(|suffix| lower.ends_with(*suffix))
        .map_or(path, |suffix| &path[..path.len() - suffix.len()])
}

fn file_name(path: &str) -> &str {
    path.trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default()
}

/// `path.extname` of the path without its compression suffix.
fn extension_of(path: &str) -> &str {
    let name = file_name(without_compression(path));
    match name.rfind('.') {
        Some(at) if name[..at].chars().any(|ch| ch != '.') => &name[at..],
        _ => "",
    }
}

fn stem_of(path: &str) -> String {
    let name = file_name(without_compression(path));
    name[..name.len() - extension_of(path).len()].to_owned()
}

/// `tableNameFrom`.
pub fn table_name_from(stem: &str) -> String {
    static OTHER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new("[^a-z0-9_]+").expect("table name characters"));
    let lower = stem.to_lowercase();
    let mut name: String = OTHER
        .replace_all(&lower, "_")
        .trim_matches('_')
        .chars()
        .take(63)
        .collect();
    if name.is_empty() {
        name = "data".into();
    }
    if name.starts_with(|ch: char| ch.is_ascii_digit()) {
        name = format!("t_{name}").chars().take(63).collect();
    }
    name
}

fn reader_for(extension: &str, kind: &str) -> Result<Option<Reader>, DataError> {
    let named = match kind {
        "auto" | "folder" => extension.to_ascii_lowercase(),
        kind => format!(".{kind}"),
    };
    Ok(Some(match named.as_str() {
        ".csv" | ".txt" => Reader::Csv,
        ".tsv" | ".tab" => Reader::Tsv,
        ".json" | ".ndjson" | ".jsonl" => Reader::Json,
        ".parquet" | ".pq" => Reader::Parquet,
        ".xlsx" | ".db" | ".sqlite" | ".sqlite3" => {
            return Err(unsupported(
                "The Rust backend does not load Excel or SQLite files yet; nothing was loaded.",
            )
            .with_hint("Save the sheet or table as csv or parquet, then load that file."));
        }
        _ => return Ok(None),
    }))
}

pub fn supported_folder_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| matches!(reader_for(extension_of(name), "auto"), Ok(Some(_))))
}

fn lexical(cwd: &Path, source: &str) -> PathBuf {
    let home = || std::env::var_os("HOME").map(PathBuf::from);
    let joined = match source.strip_prefix("~/") {
        Some(rest) => home().map_or_else(|| cwd.join(source), |home| home.join(rest)),
        None if source == "~" => home().unwrap_or_else(|| cwd.join(source)),
        None => cwd.join(source),
    };
    let mut out = PathBuf::new();
    for part in joined.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

impl LoadScope {
    pub(super) fn read_roots(&self) -> Vec<engine::ReadRoot> {
        self.real_roots()
            .into_iter()
            .map(engine::ReadRoot::Directory)
            .collect()
    }

    /// The folders that exist, links resolved.
    pub fn real_roots(&self) -> Vec<PathBuf> {
        let mut roots: Vec<PathBuf> = self
            .roots
            .iter()
            .filter_map(|root| root.canonicalize().ok())
            .collect();
        roots.sort();
        roots.dedup();
        roots
    }

    /// The nearest part of `path` that exists, links resolved, must lie in one of the roots.
    fn admits(&self, path: &Path) -> bool {
        let mut at = path;
        let real = loop {
            match at.canonicalize() {
                Ok(real) => break real,
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    if at.symlink_metadata().is_ok() {
                        return false;
                    }
                    match at.parent() {
                        Some(parent) => at = parent,
                        None => return false,
                    }
                }
                Err(_) => return false,
            }
        };
        self.real_roots().iter().any(|root| real.starts_with(root))
    }

    fn check(&self, path: &Path) -> Result<(), DataError> {
        if self.admits(path) {
            return Ok(());
        }
        Err(
            unsupported("Only files in this conversation's own folders can be loaded.")
                .with_hint("Copy the file into the working folder, then load it from there."),
        )
    }
}

fn is_remote(source: &str) -> bool {
    static SCHEME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^[a-z][a-z0-9+.-]*://").expect("URL scheme"));
    SCHEME.is_match(source)
}

/// The compression-aware suffixes of each reader's files below `folder`, not following links.
fn families(
    folder: &Path,
    exact_files: Option<&[PathBuf]>,
) -> Result<Vec<(Reader, BTreeSet<String>)>, DataError> {
    let mut found: Vec<(Reader, BTreeSet<String>)> = Vec::new();
    let mut add = |path: &Path, exact: bool| {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            return;
        };
        let extension = extension_of(name);
        let Ok(Some(reader)) = reader_for(extension, "auto") else {
            return;
        };
        let compression = &name[without_compression(name).len()..];
        let target = if exact {
            escape_glob(&path.to_string_lossy())
        } else {
            format!("{extension}{compression}").to_lowercase()
        };
        match found.iter_mut().find(|(known, _)| *known == reader) {
            Some((_, targets)) => {
                targets.insert(target);
            }
            None => found.push((reader, BTreeSet::from([target]))),
        }
    };
    if let Some(files) = exact_files {
        for file in files {
            add(file, true);
        }
        return Ok(found);
    }
    let mut waiting = std::collections::VecDeque::from([folder.to_owned()]);
    let mut seen = 0;
    while let Some(folder) = waiting.pop_front() {
        let failed = |error: std::io::Error| {
            DataError::new(
                "source_not_found",
                &format!("{} could not be read: {}", folder.display(), error.kind()),
            )
        };
        let mut entries = std::fs::read_dir(&folder)
            .and_then(|entries| entries.collect::<Result<Vec<_>, _>>())
            .map_err(failed)?;
        entries.sort_by_key(std::fs::DirEntry::file_name);
        for entry in entries {
            seen += 1;
            if seen > FOLDER_ENTRIES_MAX {
                return Err(DataError::new(
                    "invalid_input",
                    &format!("The folder holds more than {FOLDER_ENTRIES_MAX} entries."),
                )
                .with_hint("Load a smaller folder, or a glob such as reports/*.csv."));
            }
            let kind = entry.file_type().map_err(failed)?;
            if kind.is_dir() {
                waiting.push_back(entry.path());
                continue;
            }
            if kind.is_file() {
                add(&entry.path(), false);
            }
        }
    }
    Ok(found)
}

fn plan(scope: &LoadScope, args: &Value, exact_files: bool) -> Result<Vec<Plan>, DataError> {
    let text = |key: &str| args.get(key).and_then(Value::as_str);
    let source = text("source").unwrap_or_default();
    let kind = text("kind").unwrap_or("auto");
    let name = text("name");
    if is_remote(source) || matches!(kind, "url" | "postgres" | "mysql" | "gsheet") {
        return Err(unsupported(
            "The Rust backend loads only local files yet; nothing was fetched or loaded.",
        )
        .with_hint("Save the data as a csv, json or parquet file in the working folder first."));
    }
    let path = lexical(&scope.cwd, source);
    let local = path.to_string_lossy().into_owned();
    let exact_folder = exact_files
        && path.canonicalize().is_ok_and(|folder| {
            !scope.roots.is_empty()
                && scope
                    .roots
                    .iter()
                    .all(|file| file != &folder && file.starts_with(&folder))
        });
    let globbed = (if exact_files { source } else { &local }).contains(['*', '?', '[', ']']);
    let exists = exact_folder || (scope.admits(&path) && path.exists());
    if (globbed || kind == "folder") && !exists {
        if !exact_files {
            scope.check(match local.find(['*', '?', '[', ']']) {
                Some(at) if local[..at].ends_with('/') => Path::new(&local[..at]),
                Some(at) => Path::new(&local[..at]).parent().unwrap_or(&path),
                None => &path,
            })?;
        }
        let reader = reader_for(extension_of(&local), kind)
            .ok()
            .flatten()
            .ok_or_else(|| {
                unsupported(
                    "A glob needs a file extension DuckDB reads many of: *.csv, *.parquet, *.json.",
                )
                .with_hint("Pass kind: csv, json or parquet with the glob.")
            })?;
        let targets = if exact_files {
            if scope.roots.is_empty() {
                return Err(DataError::new(
                    "source_not_found",
                    &format!("{local} matches no files."),
                ));
            }
            scope
                .roots
                .iter()
                .map(|path| escape_glob(&path.to_string_lossy()))
                .collect()
        } else {
            vec![local.clone()]
        };
        let folder = path
            .parent()
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "files".into());
        return Ok(vec![Plan {
            kind: "folder",
            source: local.clone(),
            stem: name.map_or(folder, str::to_owned),
            reader,
            targets,
            many: true,
            warnings: Vec::new(),
        }]);
    }
    if !exact_folder {
        scope.check(&path)?;
    }
    let details = path
        .metadata()
        .map_err(|_| DataError::new("source_not_found", &format!("{local} does not exist.")))?;
    if details.is_dir() {
        let families = families(&path, exact_folder.then_some(&scope.roots[..]))?;
        if families.is_empty() {
            return Err(unsupported(&format!(
                "{local} holds no csv, tsv, json or parquet files."
            )));
        }
        let stem = name.unwrap_or_else(|| file_name(&local)).to_owned();
        let single = families.len() == 1;
        let folder = escape_glob(&local);
        return Ok(families
            .into_iter()
            .map(|(reader, suffixes)| Plan {
                kind: "folder",
                source: local.clone(),
                stem: if single {
                    stem.clone()
                } else {
                    format!("{stem}_{}", reader.name())
                },
                reader,
                targets: suffixes
                    .iter()
                    .map(|suffix| {
                        if exact_folder {
                            return suffix.clone();
                        }
                        let any_case: String = suffix
                            .chars()
                            .map(|ch| {
                                if ch.is_ascii_lowercase() {
                                    format!("[{ch}{}]", ch.to_ascii_uppercase())
                                } else {
                                    ch.to_string()
                                }
                            })
                            .collect();
                        format!("{folder}/**/*{any_case}")
                    })
                    .collect(),
                many: true,
                warnings: Vec::new(),
            })
            .collect());
    }
    let extension = extension_of(&local);
    let reader = reader_for(extension, kind)?.ok_or_else(|| {
        let what = if extension.is_empty() {
            "a file without an extension"
        } else {
            extension
        };
        unsupported(&format!("No reader for {what}."))
            .with_hint("Pass kind: csv, tsv, json, parquet, xlsx or sqlite.")
    })?;
    let mut warnings = Vec::new();
    if extension.eq_ignore_ascii_case(".txt") {
        warnings
            .push("Read as CSV; pass options.delimiter if the columns did not split.".to_owned());
    }
    let stem = match (name, text("sheet").filter(|sheet| !sheet.is_empty())) {
        (Some(name), _) => name.to_owned(),
        (None, Some(sheet)) => format!("{}_{sheet}", stem_of(&local)),
        (None, None) => stem_of(&local),
    };
    Ok(vec![Plan {
        kind: if reader == Reader::Tsv {
            "csv"
        } else {
            reader.name()
        },
        source: local.clone(),
        stem,
        reader,
        targets: vec![local],
        many: false,
        warnings,
    }])
}

/// `readerExpression`; `filename` is the value of the multi-file option of that name.
fn reader_expression(
    reader: Reader,
    targets: &[String],
    options: &Map<String, Value>,
    filename: Option<&str>,
) -> String {
    let path = match targets {
        [one] => literal(one),
        many => format!(
            "[{}]",
            many.iter()
                .map(|target| literal(target))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    let ignore_errors = options.get("ignore_errors") == Some(&Value::Bool(true));
    let many = |out: &mut String| {
        if let Some(filename) = filename {
            out.push_str(&format!(", union_by_name=true, filename={filename}"));
        }
    };
    match reader {
        Reader::Csv | Reader::Tsv => {
            let mut parts = Vec::new();
            let flag = |parts: &mut Vec<String>, key: &str| {
                if let Some(value) = options.get(key).and_then(Value::as_bool) {
                    parts.push(format!("{key}={value}"));
                }
            };
            flag(&mut parts, "header");
            let delimiter = options.get("delimiter").and_then(Value::as_str);
            if let Some(delimiter) = delimiter.or((reader == Reader::Tsv).then_some("\t")) {
                parts.push(format!("delim={}", literal(delimiter)));
            }
            for key in ["union_by_name", "all_varchar", "ignore_errors"] {
                flag(&mut parts, key);
            }
            if let Some(size) = options.get("sample_size").and_then(Value::as_f64) {
                parts.push(format!("sample_size={}", size.trunc() as i64));
            }
            if let Some(filename) = filename {
                if !options.contains_key("union_by_name") {
                    parts.push("union_by_name=true".into());
                }
                parts.push(format!("filename={filename}"));
            }
            let options = parts
                .iter()
                .map(|part| format!(", {part}"))
                .collect::<String>();
            format!("read_csv({path}{options})")
        }
        Reader::Json => {
            let mut out = format!("read_json_auto({path}");
            many(&mut out);
            if ignore_errors {
                out.push_str(", ignore_errors=true");
            }
            out.push(')');
            out
        }
        Reader::Parquet => {
            let mut out = format!("read_parquet({path}");
            many(&mut out);
            out.push(')');
            out
        }
    }
}

/// The files a plan's targets name, each checked; written so DuckDB opens exactly these.
fn checked_files(
    database: &BotDb,
    scope: &LoadScope,
    plan: &Plan,
    watch: &Watch,
) -> Result<Vec<String>, DataError> {
    if !plan.many {
        return Ok(plan.targets.iter().map(|path| escape_glob(path)).collect());
    }
    let mut files = BTreeSet::new();
    for target in &plan.targets {
        let sql = format!("SELECT file FROM glob({})", literal(target));
        let listed = database.statement(&sql, &sql, FOLDER_ENTRIES_MAX, watch)?;
        if listed.truncated {
            return Err(DataError::new(
                "invalid_input",
                &format!("The source matches more than {FOLDER_ENTRIES_MAX} files."),
            ));
        }
        for row in &listed.rows {
            let file = row.first().and_then(Value::as_str).unwrap_or_default();
            scope.check(Path::new(file))?;
            files.insert(escape_glob(file));
        }
    }
    if files.is_empty() {
        return Ok(plan.targets.clone());
    }
    Ok(files.into_iter().collect())
}

fn names_collide(message: &str) -> bool {
    static COLLISION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r#"^Binder Error: (?:Option filename adds column "filename", but a column with this name is also in the file\.|"#,
            r#"table "(?:read_csv|read_json_auto|read_parquet)" has duplicate column name "filename")"#
        )).expect("filename collision")
    });
    COLLISION.is_match(message)
}

/// `loadData`: every table the source gives, replaced or added, and recorded as a source on the bot's sheet.
pub(super) fn load_data(
    database: &BotDb,
    bot: &Bot,
    scope: &LoadScope,
    exact_files: bool,
    args: &Value,
    watch: &Watch,
) -> Result<Value, DataError> {
    let started = Instant::now();
    let plans = plan(scope, args, exact_files)?;
    let replace = args.get("replace") != Some(&Value::Bool(false));
    let none = Map::new();
    let options = args
        .get("options")
        .and_then(Value::as_object)
        .unwrap_or(&none);
    let mut recorded = Map::new();
    if let Some(sheet) = args
        .get("sheet")
        .and_then(Value::as_str)
        .filter(|sheet| !sheet.is_empty())
    {
        recorded.insert("sheet".into(), json!(sheet));
    }
    recorded.extend(options.clone());

    let mut existing: Vec<String> = database
        .list_tables()?
        .into_iter()
        .map(|(name, _, _)| name.to_lowercase())
        .collect();
    let mut loaded: Vec<String> = Vec::new();
    let (mut tables, mut warnings) = (Vec::new(), Vec::new());
    for plan in plans {
        warnings.extend(plan.warnings.iter().cloned());
        let stem = table_name_from(&plan.stem);
        let mut name = stem.clone();
        let mut number = 2;
        while loaded.contains(&name) || (!replace && existing.contains(&name)) {
            let suffix = format!("_{number}");
            name = stem.chars().take(63 - suffix.len()).collect::<String>() + &suffix;
            number += 1;
        }
        existing.push(name.clone());

        let files = if exact_files && plan.many {
            plan.targets.clone()
        } else {
            checked_files(database, scope, &plan, watch)?
        };
        let create = |targets: &[String], filename: Option<&str>| {
            format!(
                "CREATE {}TABLE {} AS SELECT * FROM {}",
                if replace { "OR REPLACE " } else { "" },
                identifier(&name),
                reader_expression(plan.reader, targets, options, filename)
            )
        };
        let run = |filename: Option<&str>| {
            database.statement(
                &create(&files, filename),
                &create(&plan.targets, filename),
                0,
                watch,
            )
        };
        match run(plan.many.then_some("true")) {
            Ok(_) => {}
            Err(error) if plan.many && names_collide(&error.message) => {
                let probe = |targets: &[String]| {
                    format!(
                        "DESCRIBE SELECT * FROM {}",
                        reader_expression(plan.reader, targets, options, Some("false"))
                    )
                };
                let schema =
                    database.statement(&probe(&files), &probe(&plan.targets), usize::MAX, watch)?;
                let taken: Vec<String> = schema
                    .rows
                    .iter()
                    .filter_map(|row| row.first()?.as_str().map(str::to_lowercase))
                    .collect();
                let mut column = "source_filename".to_owned();
                let mut suffix = 2;
                while taken.contains(&column) {
                    column = format!("source_filename_{suffix}");
                    suffix += 1;
                }
                run(Some(&literal(&column)))?;
                warnings.push(format!(
                    "Source file paths are in \"{column}\"; the files' own \"filename\" column is unchanged."
                ));
            }
            Err(error) => return Err(error),
        }
        let (row_count, columns) = database.describe(&identifier(&name), watch)?;
        let (columns, _) = bound_columns(columns, limits::DESCRIBE_BYTES_MAX, LOAD_COLUMNS_MAX);
        let source = json!({
            "name": name, "sqlName": identifier(&name), "kind": plan.kind, "source": plan.source,
            "options": recorded, "rowCount": row_count, "columns": columns, "loadedAt": super::sheet::now(),
        });
        bot.with_sheet(|sheet| sheet.record_source(source))
            .map_err(unsaved)?;
        tables.push(json!({
            "name": name, "rowCount": row_count, "columns": columns, "source": plan.source,
        }));
        loaded.push(name);
    }
    Ok(json!({
        "tables": tables, "warnings": warnings, "elapsedMs": engine::elapsed_ms(started),
    }))
}
