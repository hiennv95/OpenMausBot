use super::{PAGE_BYTES, now_ms};
use axum::http::HeaderValue;
use omb_backend::template_privacy::redact_credentials;
use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;
use std::io;

const DAY_MS: i64 = 86_400_000;
const HEADER: &str =
    "time,decision,source,bot,tool,summary,rule,unattended,answered_by,thread,request\n";

pub(super) struct Range {
    db: Connection,
    first_day: String,
    last_day: String,
    start: i64,
    end: i64,
}

impl Range {
    pub(super) fn parse(from: Option<&str>, to: Option<&str>) -> io::Result<Option<Self>> {
        Self::parse_with_lookback(from, to, None)
    }

    pub(super) fn parse_with_lookback(
        from: Option<&str>,
        to: Option<&str>,
        lookback: Option<i64>,
    ) -> io::Result<Option<Self>> {
        let db = Connection::open_in_memory().map_err(io::Error::other)?;
        let now = now_ms()? as i64;
        let today: String = db
            .query_row("SELECT date(?1 / 1000.0, 'unixepoch')", [now], |row| {
                row.get(0)
            })
            .map_err(io::Error::other)?;
        let default_start = if let Some(days) = lookback {
            db.query_row(
                "SELECT date(?1 / 1000.0, 'unixepoch')",
                [now - days * DAY_MS],
                |row| row.get(0),
            )
            .map_err(io::Error::other)?
        } else {
            format!("{}-01", &today[..7])
        };
        let Some(first_day) = calendar_day(from, &default_start) else {
            return Ok(None);
        };
        let Some(last_day) = calendar_day(to, &today) else {
            return Ok(None);
        };
        let Some(start) = midnight(&db, &first_day)? else {
            return Ok(None);
        };
        let Some(last) = midnight(&db, &last_day)? else {
            return Ok(None);
        };
        let end = if to.is_some_and(|day| !day.is_empty()) {
            last + DAY_MS - 1
        } else {
            now
        };
        if end < start || end - start > 366 * DAY_MS {
            return Ok(None);
        }
        Ok(Some(Self {
            db,
            first_day,
            last_day,
            start,
            end,
        }))
    }

    pub(super) fn includes_time(&self, time: &str) -> io::Result<bool> {
        let mut statement = self
            .db
            .prepare_cached("SELECT CAST(round((julianday(?1) - 2440587.5) * 86400000) AS INTEGER)")
            .map_err(io::Error::other)?;
        let at: Option<i64> = statement
            .query_row([time], |row| row.get(0))
            .map_err(io::Error::other)?;
        Ok(at.is_some_and(|at| (self.start..=self.end).contains(&at)))
    }

    pub(super) fn includes_month(&self, month: &str) -> bool {
        (&self.first_day[..7]..=&self.last_day[..7]).contains(&month)
    }

    pub(super) fn disposition(&self, stem: &'static str) -> HeaderValue {
        HeaderValue::from_str(&format!(
            "attachment; filename=\"{stem}-{}-{}.csv\"",
            self.first_day, self.last_day
        ))
        .expect("ASCII calendar dates")
    }

    pub(super) fn compact_json(&self, input: &str) -> io::Result<String> {
        self.db
            .prepare_cached("SELECT json(?1)")
            .map_err(io::Error::other)?
            .query_row([input], |row| row.get(0))
            .map_err(io::Error::other)
    }

    pub(super) fn bounds(&self) -> io::Result<(String, String)> {
        self.db.query_row(
            "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', ?1 / 1000.0, 'unixepoch'), strftime('%Y-%m-%dT%H:%M:%fZ', ?2 / 1000.0, 'unixepoch')",
            [self.start, self.end], |row| Ok((row.get(0)?, row.get(1)?)),
        ).map_err(io::Error::other)
    }
}

fn calendar_day(day: Option<&str>, default: &str) -> Option<String> {
    let day = day.filter(|value| !value.is_empty()).unwrap_or(default);
    let ascii_date = day.len() == 10
        && day.bytes().enumerate().all(|(i, byte)| match i {
            4 | 7 => byte == b'-',
            _ => byte.is_ascii_digit(),
        });
    if !ascii_date {
        return None;
    }
    // Date.UTC maps years 0 through 99 to the years 1900 through 1999.
    Some(if let Some(year_and_day) = day.strip_prefix("00") {
        format!("19{year_and_day}")
    } else {
        day.to_owned()
    })
}

fn midnight(db: &Connection, day: &str) -> io::Result<Option<i64>> {
    db.query_row(
        "SELECT CAST(strftime('%s', ?1) AS INTEGER) * 1000 WHERE date(?1, '+0 days') = ?1",
        [day],
        |row| row.get(0),
    )
    .optional()
    .map_err(io::Error::other)
}

pub(super) fn encode(rows: Vec<Vec<u8>>) -> io::Result<Vec<u8>> {
    let mut csv = HEADER.to_owned();
    for bytes in rows.into_iter().rev() {
        let decision: Value = serde_json::from_slice(&bytes)?;
        let text = |key: &str| decision[key].as_str().unwrap_or_default();
        let actor = &decision["actor"];
        let who = match actor["kind"].as_str() {
            Some("loopback") => "This computer",
            Some("worker") => "Local service",
            _ => actor["email"]
                .as_str()
                .or_else(|| actor["label"].as_str())
                .unwrap_or_default(),
        };
        let answerer = match decision["via"].as_str().filter(|via| !via.is_empty()) {
            Some("call") => format!("{who} (by voice)"),
            Some(_) => format!("{who} (by reaction)"),
            None => who.to_owned(),
        };
        let bot = text("botName");
        let unattended = if decision["unattended"] == true {
            "yes"
        } else {
            ""
        };
        let cells = [
            text("at"),
            text("decision"),
            text("source"),
            if bot.is_empty() { text("botId") } else { bot },
            text("tool"),
            text("summary"),
            text("rule"),
            unattended,
            &answerer,
            text("threadId"),
            text("requestId"),
        ];
        append_row(
            &mut csv,
            cells.into_iter().map(|cell| redact_credentials(cell, &[])),
        )?;
    }
    Ok(csv.into_bytes())
}

pub(super) fn append_row<S: AsRef<str>>(
    csv: &mut String,
    cells: impl IntoIterator<Item = S>,
) -> io::Result<()> {
    for (i, cell) in cells.into_iter().enumerate() {
        if i != 0 {
            csv.push(',');
        }
        csv_cell(csv, cell.as_ref());
        if csv.len() >= PAGE_BYTES {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
    }
    csv.push('\n');
    Ok(())
}

fn csv_cell(out: &mut String, text: &str) {
    let quoted = text.contains(['"', ',', '\n', '\r']);
    if quoted {
        out.push('"');
    }
    if text.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        out.push('\'');
    }
    for part in text.split_inclusive('"') {
        out.push_str(part);
        if part.ends_with('"') {
            out.push('"');
        }
    }
    if quoted {
        out.push('"');
    }
}
