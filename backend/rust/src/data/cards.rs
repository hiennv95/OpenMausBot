//! Cards on the Data sheet, from `showCard` and `cancelCardRun` in pinned Node's `server/data/tools.ts`: table cards.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use serde_json::{Map, Value, json};

use super::service::{Bot, Call, Lane, Run, held};
use super::sheet::Sheet;
use super::sql::{SqlClass, gate_sql, query_relation};
use super::tools::{columns_value, to_data_error};
use super::{DataError, engine, limits, quote_identifier};

pub struct TableCard {
    pub id: Option<String>,
    pub title: Option<String>,
    pub sql: String,
    /// Keep the shown result until the new one is ready, and leave the card as it was when it fails.
    pub live: bool,
}

pub fn no_card(id: &str) -> DataError {
    DataError::new("card_not_found", &format!("No card {id} on the sheet."))
}

pub(super) fn unsaved(error: std::io::Error) -> DataError {
    DataError::new(
        "engine_unavailable",
        &format!("The Data sheet could not be saved: {}", error.kind()),
    )
}

fn fields(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(fields) => fields,
        _ => Map::new(),
    }
}

fn text<'a>(card: &'a Value, key: &str) -> Option<&'a str> {
    card.get(key).and_then(Value::as_str)
}

pub(super) fn cancel_run(bot: &Bot, id: &str) {
    if let Some(run) = held(&bot.runs).get(id) {
        run.call.cancel();
    }
}

/// `POST /cancel`: ends the card's run; a card left running by nobody is failed too.
pub(super) fn cancel_card(bot: &Bot, id: &str) -> Result<Value, DataError> {
    cancel_run(bot, id);
    bot.with_sheet(|sheet| {
        let card = sheet.card(id).ok_or_else(|| no_card(id))?;
        if text(card, "status") != Some("running") {
            return Ok(card.clone());
        }
        let patch = json!({
            "status": "failed",
            "error": {"code": "cancelled", "message": "Cancelled from the Data tab."},
        });
        sheet
            .update_card(id, fields(patch), &[])
            .map_err(unsaved)?
            .ok_or_else(|| no_card(id))
    })
}

pub(super) fn remove_card(bot: &Bot, roots: &[PathBuf], id: &str) -> Result<(), DataError> {
    cancel_run(bot, id);
    let card = bot
        .with_sheet(|sheet| sheet.remove_card(id))
        .map_err(unsaved)?
        .ok_or_else(|| no_card(id))?;
    if let Some(result) = text(&card, "result") {
        bot.forget_result(roots, result);
    }
    Ok(())
}

fn claim(bot: &Bot, id: &str, call: &Arc<Call>, card: Option<&Value>) {
    let mut runs = held(&bot.runs);
    let replaced = runs.remove(id);
    if let Some(run) = &replaced {
        run.call.cancel();
    }
    let previous = replaced
        .and_then(|run| run.previous)
        .or_else(|| card.cloned());
    let call = call.clone();
    runs.insert(id.to_owned(), Run { call, previous });
}

/// Works on the sheet while `call` still owns the card's run; `None` when a newer run or a delete took it.
fn while_current<T>(
    bot: &Bot,
    id: &str,
    call: &Arc<Call>,
    work: impl FnOnce(&mut Sheet) -> T,
) -> Option<T> {
    let runs = held(&bot.runs);
    if !runs.get(id).is_some_and(|run| Arc::ptr_eq(&run.call, call)) {
        return None;
    }
    bot.with_sheet(|sheet| sheet.card(id).is_some().then(|| work(sheet)))
}

fn replaced() -> DataError {
    DataError::new("cancelled", "A newer edit replaced this query.")
}

/// `showCard` for a person's table card.
pub(super) fn show_table(
    bot: &Bot,
    roots: &[PathBuf],
    call: &Arc<Call>,
    input: &TableCard,
) -> Result<Value, DataError> {
    call.check()?;
    let card = match &input.id {
        Some(id) => Some(
            bot.with_sheet(|sheet| sheet.card(id).cloned())
                .ok_or_else(|| no_card(id))?,
        ),
        None => None,
    };
    let running = card
        .as_ref()
        .is_some_and(|card| text(card, "status") == Some("running"));
    if input.live
        && running
        && card
            .as_ref()
            .is_some_and(|card| text(card, "result").is_none())
    {
        return Err(DataError::new(
            "invalid_input",
            "Wait for this card's first result before editing its SQL.",
        ));
    }
    if let (Some(id), Some(card)) = (&input.id, &card) {
        claim(bot, id, call, Some(card));
        if input.live && running {
            restore(bot, id, card)?;
        }
    }
    let mut run = CardRun {
        bot,
        roots,
        call,
        input,
        started: Instant::now(),
        id: input.id.clone(),
        result: None,
    };
    let outcome = run
        .show(card.as_ref())
        .map_err(|error| to_data_error(error, Some(&input.sql)));
    run.settle(&outcome);
    outcome
}

/// A live edit over a card that is being refreshed: the card shows its last finished state again.
fn restore(bot: &Bot, id: &str, card: &Value) -> Result<(), DataError> {
    let previous = held(&bot.runs)
        .get(id)
        .and_then(|run| run.previous.clone())
        .unwrap_or_default();
    let failed = text(&previous, "status") == Some("failed");
    let mut patch = Map::new();
    patch.insert(
        "status".into(),
        json!(if failed { "failed" } else { "ready" }),
    );
    let by = previous.get("by").or_else(|| card.get("by"));
    patch.extend(by.map(|by| ("by".to_owned(), by.clone())));
    let error = previous.get("error").cloned();
    let dropped: &[&str] = if error.is_some() { &[] } else { &["error"] };
    patch.extend(error.map(|error| ("error".to_owned(), error)));
    bot.with_sheet(|sheet| sheet.update_card(id, patch, dropped))
        .map_err(unsaved)?;
    Ok(())
}

struct CardRun<'a> {
    bot: &'a Bot,
    roots: &'a [PathBuf],
    call: &'a Arc<Call>,
    input: &'a TableCard,
    started: Instant,
    id: Option<String>,
    /// The result table made and not yet shown.
    result: Option<String>,
}

impl CardRun<'_> {
    fn show(&mut self, card: Option<&Value>) -> Result<Value, DataError> {
        let (bot, input) = (self.bot, self.input);
        let invalid = |message: &str| DataError::new("invalid_input", message);
        if input.live && input.id.is_none() {
            return Err(invalid("A live edit needs an existing card."));
        }
        if input.sql.is_empty() {
            return Err(invalid("Give exactly one of sql or table."));
        }
        if !matches!(
            gate_sql(&input.sql, false)?,
            SqlClass::Read {
                materialisable: true
            }
        ) {
            return Err(invalid("A card shows a SELECT's result."));
        }
        let from = query_relation(&input.sql)?;
        self.call.check()?;
        let title = input
            .title
            .as_deref()
            .or_else(|| card.and_then(|card| text(card, "title")))
            .unwrap_or("Query")
            .to_owned();
        let id = match &input.id {
            Some(id) => {
                if !input.live {
                    let patch = fields(json!({"status": "running", "by": "person"}));
                    while_current(bot, id, self.call, |sheet| {
                        sheet.update_card(id, patch, &["error"])
                    })
                    .ok_or_else(replaced)?
                    .map_err(unsaved)?;
                }
                id.clone()
            }
            None => {
                let new = fields(json!({
                    "kind": "table", "title": title, "sql": input.sql, "by": "person",
                }));
                let (id, dropped) = bot
                    .with_sheet(|sheet| sheet.add_card(new))
                    .map_err(unsaved)?;
                claim(bot, &id, self.call, None);
                self.id = Some(id.clone());
                for result in dropped {
                    bot.forget_result(self.roots, &result);
                }
                id
            }
        };
        self.call.check()?;
        let name = match &input.id {
            Some(_) => format!("{id}_{}", uuid::Uuid::new_v4().simple()),
            None => id.clone(),
        };
        self.result = Some(name.clone());
        let (columns, row_count, truncated) = self.materialise(&from, &name)?;
        self.call.check()?;
        let mut warnings = Vec::new();
        if truncated {
            warnings.push("The card keeps the first 1,000,000 rows.");
        }
        let (previous, ready, outline) = while_current(bot, &id, self.call, |sheet| {
            let shown = sheet.card(&id).cloned().unwrap_or_default();
            let title = input
                .title
                .as_deref()
                .or_else(|| text(&shown, "title"))
                .unwrap_or(&title);
            let patch = fields(json!({
                "result": name, "columns": columns_value(&columns), "rowCount": row_count, "truncated": truncated,
                "kind": "table", "title": title, "sql": input.sql, "by": "person", "status": "ready",
                "elapsedMs": engine::elapsed_ms(self.started),
            }));
            let ready = sheet.update_card(&id, patch, &["chart", "vegaLite", "reduction", "error"])?;
            let previous = text(&shown, "result").map(str::to_owned);
            Ok((previous, ready.unwrap_or_default(), sheet.outline()))
        })
        .ok_or_else(replaced)?
        .map_err(unsaved)?;
        self.result = None;
        if let Some(previous) = previous.filter(|previous| *previous != name) {
            bot.forget_result(self.roots, &previous);
        }
        let mut result = fields(json!({ "id": id, "sheet": outline, "rowCount": row_count }));
        if truncated {
            result.insert("truncated".into(), json!(true));
        }
        result.insert("warnings".into(), json!(warnings));
        result.insert("elapsedMs".into(), json!(engine::elapsed_ms(self.started)));
        Ok(json!({ "card": ready, "result": result }))
    }

    fn materialise(
        &self,
        from: &str,
        name: &str,
    ) -> Result<(Vec<engine::Column>, usize, bool), DataError> {
        let watch = &self.call.watch;
        let limit = limits::SHOW_TABLE_ROWS_MAX;
        self.bot
            .with_db(Lane::Panel, self.roots, self.call, |database| {
                let sql = format!("SELECT * FROM {from} LIMIT {}", limit + 1);
                let (table, columns, row_count) = database.materialise(&sql, name, watch)?;
                if row_count <= limit {
                    return Ok((columns, row_count, false));
                }
                // The aliases keep a source column named rowid from hiding DuckDB's own, which holds the rows' order.
                let aliases: Vec<String> = (0..columns.len())
                    .map(|index| format!("omb_col_{index}"))
                    .collect();
                let selected: Vec<String> = columns
                    .iter()
                    .zip(&aliases)
                    .map(|(column, alias)| format!("{alias} AS {}", quote_identifier(&column.name)))
                    .collect();
                let sql = format!(
                    "SELECT {} FROM {table} AS omb_limited({}) ORDER BY omb_limited.rowid LIMIT {limit}",
                    selected.join(", "),
                    aliases.join(", ")
                );
                let (_, columns, row_count) = database.materialise(&sql, name, watch)?;
                Ok((columns, row_count, true))
            })
    }

    fn settle(&mut self, outcome: &Result<Value, DataError>) {
        if let Some(id) = &self.id {
            if let Err(error) = outcome
                && !self.input.live
            {
                let patch = fields(json!({
                    "status": "failed", "error": error.to_value(), "elapsedMs": engine::elapsed_ms(self.started),
                }));
                if let Some(Err(error)) = while_current(self.bot, id, self.call, |sheet| {
                    sheet.update_card(id, patch, &[])
                }) {
                    eprintln!("data sheet for {}: {error}", self.bot.id);
                }
            }
            let mut runs = held(&self.bot.runs);
            if runs
                .get(id)
                .is_some_and(|run| Arc::ptr_eq(&run.call, self.call))
            {
                runs.remove(id);
            }
        }
        if let Some(result) = self.result.take() {
            self.bot.forget_result(self.roots, &result);
        }
    }
}
