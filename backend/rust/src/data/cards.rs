//! Cards on the Data sheet, from `showCard` and `cancelCardRun` in pinned Node's `server/data/tools.ts`: tables, and
//! charts from the small spec.

use super::engine::ReadRoot;
use std::sync::Arc;
use std::time::Instant;

use serde_json::{Map, Value, json};

use super::chart::{CHART_MAX_MARKS, compile_chart, thousands};
use super::engine::BotDb;
use super::service::{Bot, Call, Lane, Run, held};
use super::sheet::Sheet;
use super::sql::{SqlClass, gate_sql, query_relation};
use super::tools::{columns_value, to_data_error};
use super::{DataError, engine, limits, quote_identifier};

/// `ShowInput`: a card for the person's Data tab or the bot's `data_show`.
pub struct CardInput {
    pub id: Option<String>,
    pub title: Option<String>,
    pub sql: Option<String>,
    pub table: Option<String>,
    pub kind: Option<String>,
    pub chart: Option<Value>,
    pub vega_lite: Option<Value>,
    pub limit: Option<f64>,
    /// Keep the shown result until the new one is ready, and leave the card as it was when it fails.
    pub live: bool,
    pub by: &'static str,
    pub lane: Lane,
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

pub(super) fn remove_card(bot: &Bot, roots: &[ReadRoot], id: &str) -> Result<(), DataError> {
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

/// Raw Vega-Lite specs need Vega-Lite's JSON schema and Vega to validate them, which the Rust backend does not have.
pub fn raw_spec_refused() -> DataError {
    DataError::new(
        "engine_unavailable",
        "Charts from a raw Vega-Lite spec have not been ported to the Rust backend, so nothing was run or changed. Use chart, the small spec.",
    )
}

/// `showCard`.
pub(super) fn show_card(
    bot: &Bot,
    roots: &[ReadRoot],
    scope: Option<&super::load::LoadScope>,
    call: &Arc<Call>,
    input: CardInput,
) -> Result<Value, DataError> {
    call.check()?;
    let card = match &input.id {
        Some(id) => Some(
            bot.with_sheet(|sheet| sheet.card(id).cloned())
                .ok_or_else(|| no_card(id))?,
        ),
        None => None,
    };
    let stored = |key: &str| {
        card.as_ref()
            .and_then(|card| card.get(key))
            .filter(|value| !value.is_null())
            .cloned()
    };
    let kind = input
        .kind
        .clone()
        .or_else(|| stored("kind").and_then(|kind| kind.as_str().map(str::to_owned)));
    let is_chart = kind.as_deref() == Some("chart");
    let chart = input.chart.clone().or_else(|| {
        (is_chart && input.vega_lite.is_none())
            .then(|| stored("chart"))
            .flatten()
    });
    let vega_lite = input.vega_lite.clone().or_else(|| {
        (is_chart && chart.is_none())
            .then(|| stored("vegaLite"))
            .flatten()
    });
    let has_result = card
        .as_ref()
        .is_some_and(|card| text(card, "result").is_some());
    let input = CardInput {
        chart,
        vega_lite,
        kind,
        live: input.live || (has_result && input.by == "bot"),
        ..input
    };
    let running = card
        .as_ref()
        .is_some_and(|card| text(card, "status") == Some("running"));
    if input.live && running && !has_result {
        return Err(DataError::new(
            "invalid_input",
            "Wait for this card's first result before editing its SQL.",
        ));
    }
    if is_chart && input.chart.is_none() && input.vega_lite.is_some() {
        return Err(raw_spec_refused());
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
        scope,
        call,
        input: &input,
        started: Instant::now(),
        id: input.id.clone(),
        result: None,
        sql: input.sql.clone(),
    };
    let outcome = run.show(card.as_ref());
    let outcome = outcome.map_err(|error| to_data_error(error, run.sql.as_deref()));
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
    roots: &'a [ReadRoot],
    scope: Option<&'a super::load::LoadScope>,
    call: &'a Arc<Call>,
    input: &'a CardInput,
    started: Instant,
    id: Option<String>,
    /// The result table made and not yet shown.
    result: Option<String>,
    /// The SQL the card shows, which a failure reports.
    sql: Option<String>,
}

const OUTPUT_TOO_LARGE_HINT: &str =
    "Aggregate or filter in SQL (GROUP BY, date_trunc, LIMIT) so the chart draws fewer marks.";

struct Shown {
    patch: Map<String, Value>,
    dropped: &'static [&'static str],
    warnings: Vec<String>,
}

impl CardRun<'_> {
    fn with_db<T>(
        &self,
        work: impl FnOnce(&BotDb) -> Result<T, DataError>,
    ) -> Result<T, DataError> {
        self.bot
            .with_db(self.input.lane, self.roots, self.call, work)
    }

    fn show(&mut self, card: Option<&Value>) -> Result<Value, DataError> {
        let (bot, input) = (self.bot, self.input);
        let invalid = |message: &str| DataError::new("invalid_input", message);
        let kind = match input.kind.as_deref() {
            Some(kind @ ("table" | "chart")) => kind,
            _ => return Err(invalid("A new result needs kind \"table\" or \"chart\".")),
        };
        if input.live && input.id.is_none() {
            return Err(invalid("A live edit needs an existing card."));
        }
        let sql = input.sql.as_deref().filter(|sql| !sql.is_empty());
        let table = input.table.as_deref().filter(|table| !table.is_empty());
        if sql.is_some() == table.is_some() {
            return Err(invalid("Give exactly one of sql or table."));
        }
        if kind == "chart" && input.chart.is_some() == input.vega_lite.is_some() {
            return Err(invalid(
                "A chart card takes chart (the small spec) or vegaLite, not both and not neither.",
            ));
        }
        if kind == "table" && (input.chart.is_some() || input.vega_lite.is_some()) {
            return Err(invalid(
                "A table card takes no chart spec; use kind \"chart\".",
            ));
        }
        let from = match (sql, table) {
            (Some(sql), _) => {
                if !matches!(
                    gate_sql(sql, false)?,
                    SqlClass::Read {
                        materialisable: true
                    }
                ) {
                    return Err(invalid("A card shows a SELECT's result.").with_sql(sql));
                }
                if let Some(scope) = self.scope.filter(|scope| !scope.roots.is_empty()) {
                    let resolved =
                        self.with_db(|database| Ok(database.resolve_panel_sql(sql, scope)))?;
                    query_relation(resolved.as_deref().unwrap_or(sql))?
                } else {
                    query_relation(sql)?
                }
            }
            (None, table) => {
                let table = table.unwrap_or_default().to_owned();
                let from = self.with_db(|database| database.resolve_table(&table))?;
                self.sql = Some(format!("SELECT * FROM {from}"));
                from
            }
        };
        self.call.check()?;
        let card_sql = self.sql.clone().unwrap_or_default();
        let chart = input.chart.as_ref();
        let title = input
            .title
            .clone()
            .or_else(|| card.and_then(|card| text(card, "title")).map(str::to_owned))
            .unwrap_or_else(|| match (table, chart) {
                (Some(table), _) => table.to_owned(),
                (None, Some(chart)) => format!(
                    "{} of {} by {}",
                    chart["type"].as_str().unwrap_or_default(),
                    chart.get("y").and_then(Value::as_str).unwrap_or("count"),
                    chart["x"].as_str().unwrap_or_default()
                ),
                _ if kind == "chart" => "Chart".to_owned(),
                _ => "Query".to_owned(),
            });
        let id = match &input.id {
            Some(id) => {
                if !input.live {
                    let patch = fields(json!({"status": "running", "by": input.by}));
                    while_current(bot, id, self.call, |sheet| {
                        sheet.update_card(id, patch, &["error"])
                    })
                    .ok_or_else(replaced)?
                    .map_err(unsaved)?;
                }
                id.clone()
            }
            None => {
                let mut new = fields(json!({"kind": kind, "title": title, "sql": card_sql}));
                if let Some(chart) = chart {
                    new.insert("chart".into(), chart.clone());
                }
                new.insert("by".into(), json!(input.by));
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
        while_current(bot, &id, self.call, |_| ()).ok_or_else(replaced)?;
        let name = match &input.id {
            Some(_) => format!("{id}_{}", uuid::Uuid::new_v4().simple()),
            None => id.clone(),
        };
        self.result = Some(name.clone());
        let shown = match chart {
            None => self.table_result(&from, &name)?,
            Some(chart) => self.chart_result(chart, &from, &name)?,
        };
        self.call.check()?;
        let (previous, ready, outline) = while_current(bot, &id, self.call, |sheet| {
            let current = sheet.card(&id).cloned().unwrap_or_default();
            let title = input
                .title
                .as_deref()
                .or_else(|| text(&current, "title"))
                .unwrap_or(&title);
            let mut patch = shown.patch.clone();
            patch.extend(fields(json!({
                "kind": kind, "title": title, "sql": card_sql, "by": input.by, "status": "ready",
                "elapsedMs": engine::elapsed_ms(self.started),
            })));
            let mut dropped = shown.dropped.to_vec();
            dropped.push("error");
            let ready = sheet.update_card(&id, patch, &dropped)?;
            let previous = text(&current, "result").map(str::to_owned);
            Ok((previous, ready.unwrap_or_default(), sheet.outline()))
        })
        .ok_or_else(replaced)?
        .map_err(unsaved)?;
        self.result = None;
        if let Some(previous) = previous.filter(|previous| *previous != name) {
            bot.forget_result(self.roots, &previous);
        }
        let mut result = fields(
            json!({ "id": id, "sheet": outline, "rowCount": ready.get("rowCount").cloned().unwrap_or(json!(0)) }),
        );
        if ready.get("truncated") == Some(&Value::Bool(true)) {
            result.insert("truncated".into(), json!(true));
        }
        if let Some(reduction) = ready.get("reduction") {
            result.insert("reduction".into(), reduction.clone());
        }
        result.insert("warnings".into(), json!(shown.warnings));
        result.insert("elapsedMs".into(), json!(engine::elapsed_ms(self.started)));
        Ok(json!({ "card": ready, "result": result }))
    }

    fn table_result(&self, from: &str, name: &str) -> Result<Shown, DataError> {
        let limit = self
            .input
            .limit
            .map_or(limits::SHOW_TABLE_ROWS_MAX, |limit| {
                (limit.trunc().max(1.0) as usize).min(limits::SHOW_TABLE_ROWS_MAX)
            });
        let (columns, row_count, truncated) = self.materialise(from, name, limit)?;
        let mut warnings = Vec::new();
        if truncated {
            warnings.push(format!(
                "The card keeps the first {} rows.",
                thousands(limit)
            ));
        }
        Ok(Shown {
            patch: fields(json!({
                "result": name, "columns": columns_value(&columns), "rowCount": row_count, "truncated": truncated,
            })),
            dropped: &["chart", "vegaLite", "reduction"],
            warnings,
        })
    }

    fn chart_result(&self, chart: &Value, from: &str, name: &str) -> Result<Shown, DataError> {
        let watch = &self.call.watch;
        let (compiled, row_count, columns, input_rows) = self.with_db(|database| {
            let probe = format!("SELECT * FROM {from} LIMIT 0");
            let probed = database.statement(&probe, &probe, 0, watch)?;
            let compiled = compile_chart(chart, &probed.columns, from)?;
            let (_, columns, row_count) = database
                .materialise(&compiled.sql, name, watch)
                .map_err(|error| to_data_error(error, Some(&compiled.sql)))?;
            if row_count > CHART_MAX_MARKS {
                return Err(DataError::new(
                    "output_too_large",
                    &format!(
                        "The chart would draw {} marks; the limit is {}.",
                        thousands(row_count),
                        thousands(CHART_MAX_MARKS)
                    ),
                )
                .with_sql(&compiled.sql)
                .with_hint(OUTPUT_TOO_LARGE_HINT));
            }
            let count = format!("SELECT count(*) FROM {from}");
            let counted = database.statement(&count, &count, 1, watch)?;
            let input_rows = engine::to_count(counted.rows.first().and_then(|row| row.first()));
            Ok((compiled, row_count, columns, input_rows))
        })?;
        let mut reduction = compiled.reduction;
        if input_rows == row_count {
            reduction.insert("method".into(), json!("none"));
        }
        reduction.insert("inputRows".into(), json!(input_rows));
        reduction.insert("outputRows".into(), json!(row_count));
        Ok(Shown {
            patch: fields(json!({
                "result": name, "columns": columns_value(&columns), "rowCount": row_count, "truncated": false,
                "chart": chart, "vegaLite": compiled.vega_lite, "reduction": reduction,
            })),
            dropped: &[],
            warnings: Vec::new(),
        })
    }

    fn materialise(
        &self,
        from: &str,
        name: &str,
        limit: usize,
    ) -> Result<(Vec<engine::Column>, usize, bool), DataError> {
        let watch = &self.call.watch;
        self.with_db(|database| {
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
