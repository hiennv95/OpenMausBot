//! What the Data tab reads of a table: a page, column statistics and a histogram, from pinned Node's
//! `server/data/engine.ts`.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use super::engine::{BotDb, Watch, close_names, js_string_of, to_count};
use super::{DataError, js_slice, limits, quote_identifier};

const HISTOGRAM_BINS: usize = 20;

pub struct Page {
    pub offset: u64,
    pub limit: u64,
    pub sort: Option<(String, bool)>,
    pub filter: Option<String>,
    pub filter_column: Option<String>,
}

fn name_of(column: &Map<String, Value>) -> &str {
    column["name"].as_str().unwrap_or_default()
}

fn named<'a>(columns: &'a [Map<String, Value>], wanted: &str) -> Option<&'a Map<String, Value>> {
    columns
        .iter()
        .find(|column| name_of(column) == wanted)
        .or_else(|| {
            columns
                .iter()
                .find(|column| name_of(column).to_lowercase() == wanted.to_lowercase())
        })
}

fn no_column(message: String, wanted: &str, columns: &[Map<String, Value>]) -> DataError {
    let names: Vec<String> = columns
        .iter()
        .map(|column| name_of(column).to_owned())
        .collect();
    DataError::new("invalid_input", &message).with_candidates(close_names(wanted, &names, 5))
}

/// `likePattern`, as a SQL literal.
fn like_literal(filter: &str) -> String {
    let mut pattern = String::from("%");
    for ch in filter.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            pattern.push('\\');
        }
        pattern.push(ch);
    }
    pattern.push('%');
    format!("'{}'", pattern.replace('\'', "''"))
}

/// `String(value)` for a JavaScript number.
fn number_text(value: f64) -> String {
    let size = value.abs();
    if size != 0.0 && !(1e-6..1e21).contains(&size) {
        let text = format!("{value:e}");
        return match text.split_once('e') {
            Some((digits, power)) if !power.starts_with('-') => format!("{digits}e+{power}"),
            _ => text,
        };
    }
    format!("{}", if value == 0.0 { 0.0 } else { value })
}

/// `formatNumber`: `Number(value.toPrecision(6))`, which rounds a tie away from zero.
fn format_number(value: f64) -> String {
    if value.fract() == 0.0 {
        return number_text(value);
    }
    let text = format!("{:.60e}", value.abs());
    let (digits, power) = text.split_once('e').expect("an exponent");
    let digits: String = digits.chars().filter(char::is_ascii_digit).collect();
    let mut kept: u64 = digits[..6].parse().expect("six digits");
    if digits.as_bytes()[6] >= b'5' {
        kept += 1;
    }
    let power: i32 = power.parse().expect("a power of ten");
    let rounded: f64 = format!("{kept}e{}", power - 5)
        .parse()
        .expect("a decimal number");
    number_text(rounded.copysign(value))
}

/// `formatEpoch`.
fn format_epoch(seconds: f64, date_only: bool) -> String {
    match jiff::Timestamp::from_millisecond((seconds * 1000.0).trunc() as i64) {
        Ok(at) if date_only => at.strftime("%Y-%m-%d").to_string(),
        Ok(at) => at.strftime("%Y-%m-%d %H:%M").to_string(),
        Err(_) => number_text(seconds),
    }
}

impl BotDb {
    /// `page`.
    pub fn page(&self, target: &str, page: &Page, watch: &Watch) -> Result<Value, DataError> {
        let entry = self.lookup(target)?;
        let from = self.qualified(&entry);
        let shown = Self::display_name(&entry);
        let columns = self.columns_of(&from, watch)?;
        let filtered: Vec<&Map<String, Value>> = match &page.filter_column {
            None => columns.iter().collect(),
            Some(wanted) => {
                let found = columns.iter().find(|column| name_of(column) == wanted);
                vec![found.ok_or_else(|| {
                    no_column(
                        format!("Cannot filter by \"{wanted}\": not a column of {shown}."),
                        wanted,
                        &columns,
                    )
                })?]
            }
        };
        let filter = page.filter.as_deref().map(super::engine::js_trim);
        let condition = match filter.filter(|filter| !filter.is_empty()) {
            None => String::new(),
            Some(filter) => {
                let pattern = like_literal(filter);
                let any = filtered
                    .iter()
                    .map(|column| {
                        format!(
                            "CAST({} AS VARCHAR) ILIKE {pattern} ESCAPE '\\'",
                            quote_identifier(name_of(column))
                        )
                    })
                    .collect::<Vec<_>>();
                format!(" WHERE {}", any.join(" OR "))
            }
        };
        let mut order = Vec::new();
        if let Some((wanted, descending)) = &page.sort {
            let column = named(&columns, wanted).ok_or_else(|| {
                no_column(
                    format!("Cannot sort by \"{wanted}\": not a column of {shown}."),
                    wanted,
                    &columns,
                )
            })?;
            order.push(format!(
                "{} {} NULLS LAST",
                quote_identifier(name_of(column)),
                if *descending { "DESC" } else { "ASC" }
            ));
        }
        // DuckDB scans in no fixed order with preserve_insertion_order off; a view has no rowid.
        if !entry.view {
            order.push("rowid".into());
        }
        let order = if order.is_empty() {
            String::new()
        } else {
            format!(" ORDER BY {}", order.join(", "))
        };
        let limit = page.limit.clamp(1, 10 * limits::PAGE_SIZE);
        let count_sql = format!("SELECT count(*) FROM {from}{condition}");
        let page_sql = format!(
            "SELECT * FROM {from}{condition}{order} LIMIT {limit} OFFSET {}",
            page.offset
        );
        let label = format!("{count_sql};\n{page_sql}");
        let count = self.statement(&count_sql, &label, 1, watch)?;
        let rows = self.statement(&page_sql, &label, usize::MAX, watch)?;
        Ok(json!({
            "columns": columns,
            "rows": rows.rows,
            "rowCount": to_count(count.rows.first().and_then(|row| row.first())),
            "offset": page.offset,
        }))
    }

    /// `stats`.
    pub fn stats(&self, table: &str, watch: &Watch) -> Result<Value, DataError> {
        let entry = self.lookup(table)?;
        let from = self.qualified(&entry);
        let mut columns = self.columns_of(&from, watch)?;
        let row_count = self.aggregate(&from, &mut columns, watch)?;
        Ok(json!({
            "table": Self::display_name(&entry), "rowCount": row_count, "columns": columns,
        }))
    }

    /// `histogram`: equal-width bins for numbers and times, the most frequent values for the rest.
    pub fn histogram(
        &self,
        table: &str,
        wanted: &str,
        bins: Option<usize>,
        watch: &Watch,
    ) -> Result<Value, DataError> {
        static NUMERIC: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new("^(?:U?TINYINT|U?SMALLINT|U?INTEGER|U?BIGINT|U?HUGEINT|FLOAT|DOUBLE|REAL|DECIMAL\\(|BIGNUM)")
                .expect("numeric types")
        });
        let entry = self.lookup(table)?;
        let from = self.qualified(&entry);
        let shown = Self::display_name(&entry);
        let columns = self.columns_of(&from, watch)?;
        let column = named(&columns, wanted).ok_or_else(|| {
            no_column(
                format!("Column \"{wanted}\" is not in {shown}."),
                wanted,
                &columns,
            )
        })?;
        let bins = bins.unwrap_or(HISTOGRAM_BINS).clamp(1, 200);
        let id = quote_identifier(name_of(column));
        let ty = column["type"].as_str().unwrap_or_default();
        let numeric = NUMERIC.is_match(ty);
        let temporal = !numeric && (ty.starts_with("DATE") || ty.starts_with("TIMESTAMP"));
        let answer = |bins: Vec<Value>| {
            Ok(json!({ "table": shown, "column": name_of(column), "bins": bins }))
        };
        if !numeric && !temporal {
            let sql = format!(
                "SELECT CAST({id} AS VARCHAR) AS v, count(*) AS n FROM {from} WHERE {id} IS NOT NULL GROUP BY 1 ORDER BY n DESC, v LIMIT {bins}"
            );
            let found = self.statement(&sql, &sql, usize::MAX, watch)?;
            return answer(
                found
                    .rows
                    .iter()
                    .map(|row| {
                        let label = row.first().map(js_string_of).unwrap_or_default();
                        json!({
                            "label": js_slice(&label, 2 * limits::SAMPLE_CHARS),
                            "count": to_count(row.get(1)),
                        })
                    })
                    .collect(),
            );
        }
        let value = if numeric {
            format!("CAST(omb_source.{id} AS DOUBLE)")
        } else {
            format!("epoch(CAST(omb_source.{id} AS TIMESTAMP))")
        };
        let sql = format!(
            "WITH omb_range AS (SELECT min({value}) AS lo, max({value}) AS hi FROM {from} AS omb_source WHERE isfinite({value}))
SELECT LEAST(coalesce(floor(({value} - omb_range.lo) / nullif(omb_range.hi - omb_range.lo, 0) * {bins}), 0), {})::INTEGER AS bin, count(*) AS n, min(omb_range.lo), min(omb_range.hi)
FROM {from} AS omb_source, omb_range WHERE isfinite({value}) GROUP BY 1 ORDER BY bin",
            bins - 1
        );
        let found = self.statement(&sql, &sql, usize::MAX, watch)?;
        let Some(first) = found.rows.first() else {
            return answer(Vec::new());
        };
        let bound = |cell: Option<&Value>| cell.and_then(Value::as_f64).unwrap_or_default();
        let (low, high) = (bound(first.get(2)), bound(first.get(3)));
        let width = (high - low) / bins as f64;
        let counts: HashMap<usize, usize> = found
            .rows
            .iter()
            .map(|row| (to_count(row.first()), to_count(row.get(1))))
            .collect();
        let label = |index: usize| {
            let start = low + index as f64 * width;
            if temporal {
                format_epoch(start, ty.starts_with("DATE"))
            } else if width == 0.0 {
                format_number(low)
            } else {
                format!(
                    "{} – {}",
                    format_number(start),
                    format_number(start + width)
                )
            }
        };
        answer(
            (0..if width == 0.0 { 1 } else { bins })
                .map(|index| {
                    json!({
                        "label": label(index),
                        "count": counts.get(&index).copied().unwrap_or(0),
                    })
                })
                .collect(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_read_as_javascript_writes_them() {
        for (value, text) in [
            (0.0, "0"),
            (-0.0, "0"),
            (4.8125, "4.8125"),
            (100_000.5, "100001"),
            (-100_000.5, "-100001"),
            (1_234_567.891, "1234570"),
            (0.1 + 0.2, "0.3"),
            (1e-7, "1e-7"),
            (0.000_001_5, "0.0000015"),
            (999_999.96, "1000000"),
            (1e21, "1e+21"),
            (123_456_789.0, "123456789"),
        ] {
            assert_eq!(format_number(value), text, "{value}");
        }
    }
}
