//! `exportData` and `resolveExportPath` from pinned Node's `server/data/tools.ts`: a card, a table or a SELECT written
//! to a csv or parquet file inside the folders an export may use.
//!
//! Security: DuckDB writes the file into the bot's own temporary folder, which it may reach while it reads nothing outside
//! the conversation's folders; the backend then moves it to the checked destination.

use super::engine::ReadRoot;
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value, json};

use super::cards::no_card;
use super::engine::{self, BotDb};
use super::service::{Bot, Call, Lane, held};
use super::sql::{SqlClass, gate_sql, query_relation};
use super::tools::table_name_from;
use super::{DATA_RESULTS_SCHEMA, DATA_TMP_DIR, DataError, quote_identifier};

pub struct ExportInput {
    pub id: Option<String>,
    pub table: Option<String>,
    pub sql: Option<String>,
    pub format: String,
    pub path: Option<String>,
}

fn invalid(message: &str) -> DataError {
    DataError::new("invalid_input", message)
}

fn quote_literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// `path.resolve`: absolute, with `.` and `..` folded away.
fn resolve(path: &Path) -> PathBuf {
    let mut out = PathBuf::from("/");
    for component in path.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
            Component::RootDir | Component::CurDir | Component::Prefix(_) => {}
        }
    }
    out
}

/// `realIntent`: links resolved in the part of the path that exists, so a link inside an allowed folder cannot lead out.
fn real_intent(path: &Path) -> PathBuf {
    let mut dir = path.to_path_buf();
    let mut rest = Vec::new();
    while !dir.exists() {
        let Some(name) = dir.file_name().map(ToOwned::to_owned) else {
            return path.to_path_buf();
        };
        rest.insert(0, name);
        if !dir.pop() {
            return path.to_path_buf();
        }
    }
    let mut real = std::fs::canonicalize(&dir).unwrap_or(dir);
    real.extend(rest);
    real
}

fn is_under(child: &Path, root: &Path) -> bool {
    child == root || child.starts_with(root)
}

/// `extname`: the last dot of the last part, unless the part starts with it.
fn extname(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    match name.rfind('.') {
        Some(0) | None => String::new(),
        Some(at) => name[at..].to_owned(),
    }
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from)
}

/// Destinations an export has chosen and not yet written, so two exports never pick the same file.
static PENDING: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);

fn pending_has(path: &Path) -> bool {
    held(&PENDING)
        .as_ref()
        .is_some_and(|pending| pending.contains(&real_intent(path)))
}

struct Reserved(PathBuf);

impl Drop for Reserved {
    fn drop(&mut self) {
        if let Some(pending) = held(&PENDING).as_mut() {
            pending.remove(&self.0);
        }
    }
}

/// `resolveExportPath`: `invalid_input` for a path outside every root; the folder is made and the name made unique.
pub fn resolve_export_path(
    roots: &[PathBuf],
    requested: Option<&str>,
    stem: &str,
    ext: &str,
) -> Result<PathBuf, DataError> {
    let allowed: Vec<PathBuf> = roots
        .iter()
        .filter(|root| root.is_absolute())
        .map(|root| resolve(root))
        .collect();
    let Some(first) = allowed.first() else {
        return Err(invalid(
            "There is no folder to export into on this computer.",
        ));
    };
    let file_name = format!("{}.{ext}", table_name_from(stem));
    let target = match requested {
        None => first.join(&file_name),
        Some(requested) => {
            let expanded = match requested.strip_prefix('~') {
                Some(rest) if rest.is_empty() || rest.starts_with('/') => {
                    home().join(rest.trim_start_matches('/'))
                }
                _ => PathBuf::from(requested),
            };
            let target = resolve(&if expanded.is_absolute() {
                expanded
            } else {
                first.join(expanded)
            });
            if target.is_dir() {
                target.join(&file_name)
            } else if extname(&target).is_empty() {
                let mut named = target.into_os_string();
                named.push(format!(".{ext}"));
                PathBuf::from(named)
            } else {
                target
            }
        }
    };
    let intent = real_intent(&target);
    if !allowed
        .iter()
        .any(|root| is_under(&intent, &real_intent(root)))
    {
        let shown = requested.map_or_else(|| target.to_string_lossy().into_owned(), str::to_owned);
        let folders: Vec<String> = allowed
            .iter()
            .map(|root| root.to_string_lossy().into_owned())
            .collect();
        return Err(invalid(&format!(
            "{shown} is outside the folders an export may use."
        ))
        .with_hint(&format!("Export into {}.", folders.join(" or "))));
    }
    let ext_part = extname(&target);
    let parent = target.parent().map(Path::to_path_buf).unwrap_or_default();
    let base = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let base = base.strip_suffix(&ext_part).unwrap_or(&base).to_owned();
    let mut unique = target.clone();
    let mut n = 2;
    while unique.exists() || unique.is_symlink() || pending_has(&unique) {
        unique = parent.join(format!("{base}-{n}{ext_part}"));
        n += 1;
    }
    std::fs::create_dir_all(&parent)
        .map_err(|error| DataError::new("engine_unavailable", &error.to_string()))?;
    Ok(unique)
}

fn reserve(path: &Path) -> Reserved {
    let key = real_intent(path);
    held(&PENDING)
        .get_or_insert_with(HashSet::new)
        .insert(key.clone());
    Reserved(key)
}

/// Image exports draw the chart with Vega and resvg, which the Rust backend does not have.
fn render_refused() -> DataError {
    DataError::new(
        "engine_unavailable",
        "Chart pictures have not been ported to the Rust backend, so nothing was drawn or written.",
    )
}

/// The excel extension DuckDB downloads at first use cannot load into a database that reads only the conversation's
/// folders.
fn xlsx_refused() -> DataError {
    DataError::new(
        "engine_unavailable",
        "Exporting to xlsx has not been ported to the Rust backend, so nothing was written. Export csv or parquet.",
    )
}

/// `exportData`.
pub(super) fn export_data(
    bot: &Bot,
    roots: &[ReadRoot],
    export_roots: &[PathBuf],
    call: &Arc<Call>,
    lane: Lane,
    input: &ExportInput,
) -> Result<Value, DataError> {
    let named = |value: &Option<String>| value.as_deref().is_some_and(|text| !text.is_empty());
    let given = [&input.id, &input.table, &input.sql]
        .into_iter()
        .filter(|value| named(value))
        .count();
    if given != 1 {
        return Err(invalid("Give exactly one of id, table or sql."));
    }
    let card = match input.id.as_deref().filter(|id| !id.is_empty()) {
        Some(id) => Some(
            bot.with_sheet(|sheet| sheet.card(id).cloned())
                .ok_or_else(|| no_card(id))?,
        ),
        None => None,
    };
    let text = |card: &Value, key: &str| card.get(key).and_then(Value::as_str).map(str::to_owned);
    if input.format == "png" || input.format == "svg" {
        let Some(card) = card else {
            return Err(invalid("png and svg render a chart card: pass its id."));
        };
        let title = text(&card, "title").unwrap_or_default();
        resolve_export_path(export_roots, input.path.as_deref(), &title, &input.format)?;
        let drawn = card["kind"] == "chart"
            && card.get("vegaLite").is_some()
            && card.get("result").is_some();
        if !drawn {
            let id = text(&card, "id").unwrap_or_default();
            return Err(
                invalid(&format!("{id} is not a rendered chart card.")).with_hint(
                    "png and svg export a chart card; export data as csv, parquet or xlsx.",
                ),
            );
        }
        return Err(render_refused());
    }
    if input.format == "xlsx" {
        return Err(xlsx_refused());
    }
    let watch = &call.watch;
    bot.with_db(lane, roots, call, |database| {
        let (relation, stem) = match (&card, input.table.as_deref().filter(|t| !t.is_empty())) {
            (Some(card), _) => {
                let relation = match (text(card, "result"), text(card, "sql")) {
                    (Some(result), _) => {
                        format!("{DATA_RESULTS_SCHEMA}.{}", quote_identifier(&result))
                    }
                    (None, Some(sql)) => query_relation(&sql)?,
                    _ => {
                        let id = text(card, "id").unwrap_or_default();
                        return Err(invalid(&format!("{id} has no data to export.")));
                    }
                };
                (relation, text(card, "title").unwrap_or_default())
            }
            (None, Some(table)) => (database.resolve_table(table)?, table.to_owned()),
            (None, None) => {
                let sql = input.sql.as_deref().unwrap_or_default();
                if !matches!(
                    gate_sql(sql, false)?,
                    SqlClass::Read {
                        materialisable: true
                    }
                ) {
                    return Err(invalid("Export takes a SELECT.").with_sql(sql));
                }
                (query_relation(sql)?, "query".to_owned())
            }
        };
        let path = resolve_export_path(export_roots, input.path.as_deref(), &stem, &input.format)?;
        let _reserved = reserve(&path);
        copy_out(database, bot, &relation, &input.format, &path, watch)
    })
}

fn copy_out(
    database: &BotDb,
    bot: &Bot,
    relation: &str,
    format: &str,
    path: &Path,
    watch: &engine::Watch,
) -> Result<Value, DataError> {
    let staging_dir = bot.folder().join(DATA_TMP_DIR);
    std::fs::create_dir_all(&staging_dir)
        .map_err(|error| DataError::new("engine_unavailable", &error.to_string()))?;
    let staging = staging_dir.join(format!(
        "omb-export-{}.{format}",
        uuid::Uuid::new_v4().simple()
    ));
    let options = if format == "csv" {
        "FORMAT csv, HEADER true"
    } else {
        "FORMAT parquet"
    };
    let sql = format!(
        "COPY (SELECT * FROM {relation}) TO {} ({options})",
        quote_literal(&staging.to_string_lossy())
    );
    let label = format!(
        "COPY (SELECT * FROM {relation}) TO {} ({options})",
        quote_literal(&path.to_string_lossy())
    );
    let copied = database.statement(&sql, &label, 1, watch);
    let moved = copied.and_then(|copied| {
        if std::fs::rename(&staging, path).is_err() {
            std::fs::copy(&staging, path)
                .map_err(|error| DataError::new("engine_unavailable", &error.to_string()))?;
        }
        Ok(copied)
    });
    let _ = std::fs::remove_file(&staging);
    let copied = moved?;
    let bytes = std::fs::metadata(path).map_or(0, |meta| meta.len());
    let mut out = Map::new();
    out.insert("path".into(), json!(path.to_string_lossy()));
    out.insert("bytes".into(), json!(bytes));
    let count = copied.rows.first().and_then(|row| row.first());
    if let Some(count) = count.filter(|count| !count.is_null()) {
        out.insert("rowCount".into(), json!(engine::to_count(Some(count))));
    }
    Ok(Value::Object(out))
}
