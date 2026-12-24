//! The usage ledger under `<data dir>/usage/<YYYY-MM>.jsonl` and the open usage caps in `config.json`
//! → `usageCaps`, read and answered as pinned Node's `server/usage-ledger.ts`, `server/usage-caps.ts`,
//! `server/routes/usage.ts` and `server/routes/usage-caps.ts` do on a workspace of its own.

use jiff::Timestamp;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::path::Path;

const RANGE_ERROR: &str =
    "from and to must be YYYY-MM-DD, from no later than to, at most a year apart";
const GROUPINGS: [&str; 7] = [
    "bot",
    "model",
    "user",
    "day",
    "engine",
    "routine",
    "department",
];
const DAY_MS: i64 = 24 * 60 * 60_000;
const MAX_RANGE_DAYS: i64 = 366;
const WARN_PERCENT: f64 = 80.0;
/// `CAP_FIELDS` of pinned Node: field, period, unit, environment variable.
const CAP_FIELDS: [(&str, &str, &str, &str); 4] = [
    ("dailyUsd", "day", "usd", "OMB_USAGE_CAP_DAILY_USD"),
    ("monthlyUsd", "month", "usd", "OMB_USAGE_CAP_MONTHLY_USD"),
    ("dailyTokens", "day", "tokens", "OMB_USAGE_CAP_DAILY_TOKENS"),
    (
        "monthlyTokens",
        "month",
        "tokens",
        "OMB_USAGE_CAP_MONTHLY_TOKENS",
    ),
];
pub const CAPS_BODY_LIMIT: usize = 65_536;

/// A route's answer; `caps` is the `usageCaps` to save in `config.json` before answering.
pub struct Reply {
    pub status: u16,
    pub body: Value,
    pub csv: Option<(String, String)>,
    pub caps: Option<Value>,
}

fn reply(status: u16, body: Value) -> Reply {
    Reply {
        status,
        body,
        csv: None,
        caps: None,
    }
}

fn error(status: u16, text: impl Into<String>) -> Reply {
    reply(status, json!({ "error": text.into() }))
}

/// A JavaScript number as JSON: integral values without a fraction.
fn num(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
        json!(value as i64)
    } else {
        json!(value)
    }
}

/// `String(value)` of JavaScript for the numbers a ledger holds.
fn js_number(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e21 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

fn iso(ms: i64) -> String {
    Timestamp::from_millisecond(ms)
        .map(|at| at.strftime("%Y-%m-%dT%H:%M:%S.%3fZ").to_string())
        .unwrap_or_default()
}

fn parse_ms(text: &str) -> Option<i64> {
    text.parse::<Timestamp>().ok().map(|at| at.as_millisecond())
}

/// The UTC (year, month, day) of a time in milliseconds.
fn civil(ms: i64) -> (i64, i64, i64) {
    let days = ms.div_euclid(DAY_MS) + 719_468;
    let era = days.div_euclid(146_097);
    let of_era = days - era * 146_097;
    let year_of_era = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted = (5 * of_year + 2) / 153;
    let day = of_year - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 {
        shifted + 3
    } else {
        shifted - 9
    };
    (year_of_era + era * 400 + i64::from(month <= 2), month, day)
}

/// Midnight UTC of a calendar day, or None when the day does not exist.
fn utc_ms(year: i64, month: i64, day: i64) -> Option<i64> {
    if !(1..=12).contains(&month) || day < 1 {
        return None;
    }
    let year_of = if month <= 2 { year - 1 } else { year };
    let era = year_of.div_euclid(400);
    let year_of_era = year_of - era * 400;
    let shifted = if month > 2 { month - 3 } else { month + 9 };
    let of_year = (153 * shifted + 2) / 5 + day - 1;
    let of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + of_year;
    let ms = (era * 146_097 + of_era - 719_468) * DAY_MS;
    (civil(ms) == (year, month, day)).then_some(ms)
}

fn month_start(ms: i64, ahead: i64) -> i64 {
    let (year, month, _) = civil(ms);
    let months = year * 12 + month - 1 + ahead;
    utc_ms(months.div_euclid(12), months.rem_euclid(12) + 1, 1).unwrap_or(ms)
}

fn month_key(ms: i64) -> String {
    let (year, month, _) = civil(ms);
    format!("{year:04}-{month:02}")
}

fn day_key(ms: i64) -> String {
    iso(ms)[..10].to_owned()
}

/// `parseUsageRange` of pinned Node, in milliseconds.
pub fn parse_range(from: Option<&str>, to: Option<&str>, now: i64) -> Option<(i64, i64)> {
    let parse = |value: &str, end: bool| -> Option<i64> {
        let bytes = value.as_bytes();
        if bytes.len() != 10
            || bytes[4] != b'-'
            || bytes[7] != b'-'
            || !value
                .bytes()
                .enumerate()
                .all(|(at, byte)| at == 4 || at == 7 || byte.is_ascii_digit())
        {
            return None;
        }
        let year: i64 = value[..4].parse().ok()?;
        let month: i64 = value[5..7].parse().ok()?;
        let day: i64 = value[8..].parse().ok()?;
        let start = utc_ms(year, month, day)?;
        Some(if end { start + DAY_MS - 1 } else { start })
    };
    let start = match from.filter(|value| !value.is_empty()) {
        Some(value) => parse(value, false)?,
        None => month_start(now, 0),
    };
    let end = match to.filter(|value| !value.is_empty()) {
        Some(value) => parse(value, true)?,
        None => now,
    };
    (start <= end && end - start <= MAX_RANGE_DAYS * DAY_MS).then_some((start, end))
}

fn is_row(value: &Value) -> bool {
    value["at"].is_string()
        && value["botId"].is_string()
        && value["model"].is_string()
        && value["input"].is_number()
        && value["output"].is_number()
        && value["trigger"].is_object()
        && value["trigger"]["kind"].is_string()
}

fn month_rows(data_dir: &Path, key: &str) -> Vec<(Option<i64>, Value)> {
    let Ok(text) = std::fs::read(data_dir.join("usage").join(format!("{key}.jsonl"))) else {
        return Vec::new();
    };
    String::from_utf8_lossy(&text)
        .split('\n')
        .filter(|line| !line.is_empty())
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(is_row)
        .map(|row| (row["at"].as_str().and_then(parse_ms), row))
        .collect()
}

/// `readUsage` of pinned Node: the valid rows booked in the range, in file order.
pub fn read_usage(data_dir: &Path, (from, to): (i64, i64)) -> Vec<Value> {
    let mut rows = Vec::new();
    let mut cursor = month_start(from, 0);
    while cursor <= to {
        for (at, row) in month_rows(data_dir, &month_key(cursor)) {
            if at.is_some_and(|at| at >= from && at <= to) {
                rows.push(row);
            }
        }
        cursor = month_start(cursor, 1);
    }
    rows
}

fn clean(value: &Value) -> i64 {
    value
        .as_f64()
        .filter(|value| value.is_finite())
        .map_or(0, |value| value.trunc().max(0.0) as i64)
}

fn cost(row: &Value) -> Option<f64> {
    row["costUsd"]
        .as_f64()
        .filter(|value| value.is_finite() && *value >= 0.0)
}

fn text<'a>(row: &'a Value, key: &str) -> &'a str {
    row[key].as_str().unwrap_or("")
}

fn trigger_key(trigger: &Value) -> String {
    let field = |key: &str| trigger[key].as_str();
    match field("kind").unwrap_or("") {
        "user" => {
            let who = field("email")
                .or(field("label"))
                .unwrap_or("")
                .to_lowercase();
            format!("user:{}", if who.is_empty() { "unknown" } else { &who })
        }
        "owner" => "owner".into(),
        "routine" => format!(
            "routine:{}",
            field("routineId").or(field("label")).unwrap_or("unknown")
        ),
        "helper" => "helper".into(),
        _ => "bot".into(),
    }
}

fn trigger_label(trigger: &Value) -> String {
    let field = |key: &str| trigger[key].as_str();
    match field("kind").unwrap_or("") {
        "user" => field("email")
            .or(field("label"))
            .unwrap_or("Signed-in user")
            .into(),
        "owner" => "This computer".into(),
        "routine" if field("routineId") == Some("private") => "Private routine".into(),
        "routine" => format!(
            "Routine: {}",
            field("label").or(field("routineId")).unwrap_or("unknown")
        ),
        "helper" => "Helper model".into(),
        _ => "Bot to bot".into(),
    }
}

fn group_of(row: &Value, group_by: &str) -> (String, String) {
    match group_by {
        "bot" => {
            let name = text(row, "botName");
            let label = if name.is_empty() {
                text(row, "botId")
            } else {
                name
            };
            (format!("bot:{}", text(row, "botId")), label.into())
        }
        "model" => (
            format!("model:{}/{}", text(row, "driverKind"), text(row, "model")),
            text(row, "model").into(),
        ),
        "user" => match row["trigger"]["email"]
            .as_str()
            .filter(|email| !email.is_empty())
        {
            Some(email) => (format!("user:{}", email.to_lowercase()), email.into()),
            None => (trigger_key(&row["trigger"]), trigger_label(&row["trigger"])),
        },
        "day" => {
            let day: String = text(row, "at").chars().take(10).collect();
            (format!("day:{day}"), day)
        }
        "routine" if row["trigger"]["kind"] == "routine" => {
            let trigger = &row["trigger"];
            let label = trigger["label"]
                .as_str()
                .or(trigger["routineId"].as_str())
                .unwrap_or("unknown");
            (trigger_key(trigger), label.into())
        }
        "routine" => ("manual".into(), "Not from a routine".into()),
        "department" => (
            format!("department:{}", text(row, "section")),
            text(row, "section").into(),
        ),
        _ => (
            format!("engine:{}", text(row, "driverKind")),
            text(row, "driverKind").into(),
        ),
    }
}

#[derive(Clone)]
struct Group {
    key: String,
    label: String,
    turns: i64,
    input: i64,
    output: i64,
    cached: i64,
    cost: Option<f64>,
    estimated: Option<f64>,
    unpriced: i64,
    bar: i64,
    seen: HashSet<String>,
    segments: Option<Vec<Group>>,
}

impl Group {
    fn new(key: String, label: String) -> Self {
        Self {
            key,
            label,
            turns: 0,
            input: 0,
            output: 0,
            cached: 0,
            cost: None,
            estimated: None,
            unpriced: 0,
            bar: 0,
            seen: HashSet::new(),
            segments: None,
        }
    }

    fn add(&mut self, row: &Value) {
        if first_in_turn(&mut self.seen, row) {
            self.turns += 1;
        }
        let input = clean(&row["input"]);
        let output = clean(&row["output"]);
        let cached = clean(&row["cachedInput"]);
        self.input += input;
        self.output += output;
        self.cached += cached;
        self.bar += (input - cached.min(input)).max(0) + output;
        match cost(row) {
            None => self.unpriced += 1,
            Some(cost) => {
                self.cost = Some(self.cost.unwrap_or(0.0) + cost);
                if row["costSource"] == "estimated" {
                    self.estimated = Some(self.estimated.unwrap_or(0.0) + cost);
                }
            }
        }
    }

    fn to_json(&self) -> Value {
        let mut out = json!({
            "key": self.key, "label": self.label, "turns": self.turns, "input": self.input,
            "output": self.output, "cachedInput": self.cached, "costUsd": self.cost.map(num),
            "estimatedUsd": self.estimated.map(num), "unpriced": self.unpriced, "billableUsd": null,
            "barTokens": self.bar,
        });
        if let Some(segments) = &self.segments {
            out["segments"] = segments.iter().map(Group::to_json).collect();
        }
        out
    }
}

fn first_in_turn(seen: &mut HashSet<String>, row: &Value) -> bool {
    match row["turnId"].as_str().filter(|id| !id.is_empty()) {
        None => true,
        Some(turn) => seen.insert(format!("{}\0{turn}", text(row, "threadId"))),
    }
}

/// `summarizeUsage` of pinned Node with no price list: the groups in order and the total.
fn summarize(rows: &[Value], group_by: &str, split: Option<&str>) -> (Vec<Group>, Group) {
    let mut order: Vec<String> = Vec::new();
    let mut groups: HashMap<String, Group> = HashMap::new();
    let mut pieces: HashMap<String, (Vec<String>, HashMap<String, Group>)> = HashMap::new();
    let mut total = Group::new("total".into(), "total".into());
    for row in rows {
        let (key, label) = group_of(row, group_by);
        groups
            .entry(key.clone())
            .or_insert_with(|| {
                order.push(key.clone());
                Group::new(key.clone(), label)
            })
            .add(row);
        total.add(row);
        if let Some(split) = split {
            let (piece_order, inside) = pieces.entry(key).or_default();
            let (piece_key, piece_label) = group_of(row, split);
            inside
                .entry(piece_key.clone())
                .or_insert_with(|| {
                    piece_order.push(piece_key.clone());
                    Group::new(piece_key, piece_label)
                })
                .add(row);
        }
    }
    let mut ordered: Vec<Group> = order
        .iter()
        .map(|key| {
            let mut group = groups.remove(key).expect("grouped");
            if let Some((piece_order, mut inside)) = pieces.remove(key) {
                let mut segments: Vec<Group> = piece_order
                    .iter()
                    .map(|piece| inside.remove(piece).expect("piece"))
                    .collect();
                segments.sort_by_key(|segment| std::cmp::Reverse(segment.bar));
                group.segments = Some(segments);
            }
            group
        })
        .collect();
    if group_by == "day" {
        ordered.sort_by(|a, b| a.key.cmp(&b.key));
    } else {
        ordered.sort_by(|a, b| {
            let cost_a = a.cost.unwrap_or(f64::NEG_INFINITY);
            let cost_b = b.cost.unwrap_or(f64::NEG_INFINITY);
            let by_cost = cost_b - cost_a;
            if by_cost.is_nan() || by_cost == 0.0 {
                (b.input + b.output).cmp(&(a.input + a.output))
            } else if by_cost > 0.0 {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Less
            }
        });
    }
    (ordered, total)
}

/// `notBilledShare` of pinned Node. This server does not know an engine's sign-in, so a row
/// without recorded billing counts as billed.
fn not_billed(rows: &[Value]) -> Value {
    let (mut usd, mut turns, mut local_usd, mut local_turns) = (0.0, 0, 0.0, 0);
    let (mut counted, mut counted_local) = (HashSet::new(), HashSet::new());
    for row in rows {
        let Some(cost) = row["costUsd"].as_f64().filter(|cost| *cost > 0.0) else {
            continue;
        };
        let local = row["billing"] == "local";
        if !local && row["billing"] != "subscription" {
            continue;
        }
        usd += cost;
        if first_in_turn(&mut counted, row) {
            turns += 1;
        }
        if local {
            local_usd += cost;
            if first_in_turn(&mut counted_local, row) {
                local_turns += 1;
            }
        }
    }
    let mut out = json!({ "usd": num(usd), "turns": turns });
    if local_turns > 0 {
        out["localUsd"] = num(local_usd);
        out["localTurns"] = json!(local_turns);
    }
    out
}

fn csv_cell(value: &str) -> String {
    let safe = if value.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{value}")
    } else {
        value.to_owned()
    };
    if safe.contains(['"', ',', '\n', '\r']) {
        format!("\"{}\"", safe.replace('"', "\"\""))
    } else {
        safe
    }
}

/// `usageCsv` of pinned Node with no price list.
fn usage_csv(rows: &[Value]) -> String {
    let mut lines = vec!["time,bot,model,engine,triggered_by,input_tokens,output_tokens,cached_input_tokens,cost_usd,cost_source,thread,department,person".to_owned()];
    for row in rows {
        let name = text(row, "botName");
        let cost = cost(row);
        let source = match (cost, row["costSource"].as_str()) {
            (None, _) => "",
            (Some(_), Some("estimated")) => "estimated",
            _ => "reported",
        };
        let cells = [
            text(row, "at").to_owned(),
            if name.is_empty() {
                text(row, "botId")
            } else {
                name
            }
            .to_owned(),
            text(row, "model").to_owned(),
            text(row, "driverKind").to_owned(),
            trigger_label(&row["trigger"]),
            clean(&row["input"]).to_string(),
            clean(&row["output"]).to_string(),
            clean(&row["cachedInput"]).to_string(),
            cost.map(js_number).unwrap_or_default(),
            source.to_owned(),
            text(row, "threadId").to_owned(),
            text(row, "section").to_owned(),
            row["trigger"]["email"].as_str().unwrap_or("").to_owned(),
        ];
        lines.push(
            cells
                .iter()
                .map(|cell| csv_cell(cell))
                .collect::<Vec<_>>()
                .join(","),
        );
    }
    lines.join("\n") + "\n"
}

fn positive(value: &Value) -> f64 {
    value
        .as_f64()
        .filter(|value| value.is_finite() && *value > 0.0)
        .unwrap_or(0.0)
}

#[derive(Default, Clone, Copy)]
struct Used {
    usd: f64,
    tokens: f64,
}

#[derive(Default)]
struct Totals {
    server: [Used; 2],
    bots: HashMap<String, [Used; 2]>,
}

/// `usageTotals` of pinned Node: this UTC day's and month's use, read from the month's whole lines.
fn usage_totals(data_dir: &Path, now: i64) -> Totals {
    let mut totals = Totals::default();
    let Ok(bytes) = std::fs::read(
        data_dir
            .join("usage")
            .join(format!("{}.jsonl", month_key(now))),
    ) else {
        return totals;
    };
    let end = bytes
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |at| at + 1);
    let (month, day) = (iso(now)[..7].to_owned(), day_key(now));
    for line in String::from_utf8_lossy(&bytes[..end]).split('\n') {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if !is_row(&row) {
            continue;
        }
        let at = text(&row, "at");
        if !at.starts_with(&month) {
            continue;
        }
        let input = positive(&row["input"]);
        let entry = Used {
            usd: positive(&row["costUsd"]),
            tokens: (input - positive(&row["cachedInput"]).min(input)).max(0.0)
                + positive(&row["output"]),
        };
        let bot = totals
            .bots
            .entry(text(&row, "botId").to_owned())
            .or_default();
        let periods: &[usize] = if at.starts_with(&day) { &[1, 0] } else { &[1] };
        for &period in periods {
            for used in [&mut totals.server[period], &mut bot[period]] {
                used.usd += entry.usd;
                used.tokens += entry.tokens;
            }
        }
    }
    totals
}

fn number_from(raw: Option<&String>, whole: bool) -> Option<f64> {
    let raw = raw?;
    if raw.trim().is_empty() {
        return None;
    }
    let value: f64 = raw.trim().parse().ok()?;
    (value.is_finite() && value >= 0.0 && (!whole || value.fract() == 0.0)).then_some(value)
}

/// `capsFromEnv` of pinned Node.
fn caps_from_env(env: &HashMap<String, String>) -> (Option<&'static str>, Map<String, Value>) {
    let mut server = Map::new();
    for (field, _, unit, name) in CAP_FIELDS {
        if let Some(value) = number_from(env.get(name), unit == "tokens") {
            server.insert(field.into(), num(value));
        }
    }
    let stops = env
        .get("OMB_USAGE_CAP_STOPS")
        .map(|value| value.trim().to_lowercase())
        .and_then(|value| match value.as_str() {
            "unattended" => Some("unattended"),
            "everything" => Some("everything"),
            _ => None,
        });
    (stops, server)
}

/// `usageCaps` of `config.json` as pinned Node's config schema reads it, or None when absent or out of shape.
pub fn saved_caps(config: &Value) -> Option<Value> {
    let caps = config.get("usageCaps")?;
    let mut issues = Vec::new();
    caps_body(caps, &mut issues).filter(|_| issues.is_empty())
}

fn limits(value: &Value, path: &str, issues: &mut Vec<String>) -> Option<Map<String, Value>> {
    let Some(map) = value.as_object() else {
        issues.push(format!(
            "{path} Invalid input: expected object, received {}",
            received(value)
        ));
        return None;
    };
    let mut kept = Map::new();
    for (field, _, unit, _) in CAP_FIELDS {
        let Some(raw) = map.get(field) else {
            continue;
        };
        let at = format!("{path}.{field}");
        let Some(value) = raw.as_f64() else {
            issues.push(format!(
                "{at} Invalid input: expected number, received {}",
                received(raw)
            ));
            continue;
        };
        let max = if unit == "tokens" { 1e12 } else { 1e6 };
        if unit == "tokens" && value.fract() != 0.0 {
            issues.push(format!("{at} Invalid input: expected int, received number"));
        } else if value < 0.0 {
            issues.push(format!("{at} Too small: expected number to be >=0"));
        } else if value > max {
            issues.push(format!(
                "{at} Too big: expected number to be <={}",
                js_number(max)
            ));
        } else {
            kept.insert(field.into(), raw.clone());
        }
    }
    let unknown: Vec<String> = map
        .keys()
        .filter(|key| !CAP_FIELDS.iter().any(|(field, ..)| field == key))
        .map(|key| format!("\"{key}\""))
        .collect();
    unknown_keys(path, &unknown, issues);
    Some(kept)
}

fn unknown_keys(path: &str, unknown: &[String], issues: &mut Vec<String>) {
    let lead = if path.is_empty() {
        String::new()
    } else {
        format!("{path} ")
    };
    match unknown.len() {
        0 => (),
        1 => issues.push(format!("{lead}Unrecognized key: {}", unknown[0])),
        _ => issues.push(format!("{lead}Unrecognized keys: {}", unknown.join(", "))),
    }
}

fn received(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// `usageCapsSchema` of pinned Node, each problem in `schemaIssue`'s words.
fn caps_body(value: &Value, issues: &mut Vec<String>) -> Option<Value> {
    let Some(map) = value.as_object() else {
        issues.push(format!(
            "Invalid input: expected object, received {}",
            received(value)
        ));
        return None;
    };
    let mut kept = Map::new();
    if let Some(stops) = map.get("stops") {
        match stops.as_str() {
            Some("unattended" | "everything") => {
                kept.insert("stops".into(), stops.clone());
            }
            _ => issues
                .push("stops Invalid option: expected one of \"unattended\"|\"everything\"".into()),
        }
    }
    if let Some(server) = map.get("server")
        && let Some(server) = limits(server, "server", issues)
    {
        kept.insert("server".into(), Value::Object(server));
    }
    if let Some(bots) = map.get("bots") {
        match bots.as_object() {
            Some(bots) => {
                let mut out = Map::new();
                for (id, value) in bots {
                    if id.is_empty() || id.encode_utf16().count() > 128 {
                        issues.push(format!("bots.{id} Invalid key in record"));
                        continue;
                    }
                    if let Some(limits) = limits(value, &format!("bots.{id}"), issues) {
                        out.insert(id.clone(), Value::Object(limits));
                    }
                }
                kept.insert("bots".into(), Value::Object(out));
            }
            None => issues.push(format!(
                "bots Invalid input: expected record, received {}",
                received(bots)
            )),
        }
    }
    let unknown: Vec<String> = map
        .keys()
        .filter(|key| !["stops", "server", "bots"].contains(&key.as_str()))
        .map(|key| format!("\"{key}\""))
        .collect();
    unknown_keys("", &unknown, issues);
    Some(Value::Object(kept))
}

fn set_limits(limits: &Value) -> Map<String, Value> {
    let mut kept = Map::new();
    for (field, ..) in CAP_FIELDS {
        if let Some(value) = limits
            .get(field)
            .filter(|value| value.as_f64().is_some_and(|v| v > 0.0))
        {
            kept.insert(field.into(), value.clone());
        }
    }
    kept
}

fn period_end(period: &str, now: i64) -> i64 {
    if period == "day" {
        now.div_euclid(DAY_MS) * DAY_MS + DAY_MS
    } else {
        month_start(now, 1)
    }
}

fn states_of(
    scope: &str,
    bot: Option<&str>,
    limits: &Value,
    used: Option<&[Used; 2]>,
    now: i64,
    out: &mut Vec<Value>,
) {
    for (field, period, unit, _) in CAP_FIELDS {
        let Some(limit) = limits
            .get(field)
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0)
        else {
            continue;
        };
        let index = usize::from(period == "month");
        let spent = used.map_or(0.0, |used| {
            if unit == "usd" {
                used[index].usd
            } else {
                used[index].tokens
            }
        });
        let percent = ((spent / limit) * 100.0).round().min(999.0);
        let id = match bot {
            Some(bot) => format!("bot:{bot}:{period}:{unit}"),
            None => format!("server:{period}:{unit}"),
        };
        let mut state = json!({ "id": id, "scope": scope });
        if let Some(bot) = bot {
            state["botId"] = json!(bot);
        }
        for (key, value) in [
            ("period", json!(period)),
            ("unit", json!(unit)),
            ("limit", num(limit)),
            ("used", num(spent)),
            ("percent", num(percent)),
            ("warn", json!(percent >= WARN_PERCENT)),
            ("reached", json!(spent >= limit)),
            (
                "periodKey",
                json!(if period == "day" {
                    day_key(now)
                } else {
                    month_key(now)
                }),
            ),
            ("resetsAt", json!(period_end(period, now))),
        ] {
            state[key] = value;
        }
        out.push(state);
    }
}

/// `UsageCapGate.view()` of pinned Node.
pub fn caps_view(
    data_dir: &Path,
    saved: Option<&Value>,
    env: &HashMap<String, String>,
    now: i64,
) -> Value {
    let (env_stops, env_server) = caps_from_env(env);
    let saved_stops = saved
        .and_then(|caps| caps["stops"].as_str())
        .unwrap_or("unattended");
    let saved_server = saved
        .and_then(|caps| caps.get("server"))
        .cloned()
        .unwrap_or(json!({}));
    let bots = saved
        .and_then(|caps| caps.get("bots"))
        .cloned()
        .unwrap_or(json!({}));
    let mut server = saved_server.as_object().cloned().unwrap_or_default();
    for (field, value) in &env_server {
        server.insert(field.clone(), value.clone());
    }
    let server = Value::Object(server);
    let mut caps = Vec::new();
    let bot_caps = bots.as_object().cloned().unwrap_or_default();
    let any = !bot_caps.is_empty()
        || CAP_FIELDS
            .iter()
            .any(|(field, ..)| server[*field].as_f64().unwrap_or(0.0) > 0.0);
    if any {
        let totals = usage_totals(data_dir, now);
        states_of(
            "server",
            None,
            &server,
            Some(&totals.server),
            now,
            &mut caps,
        );
        for (id, limits) in &bot_caps {
            states_of("bot", Some(id), limits, totals.bots.get(id), now, &mut caps);
        }
    }
    let mut values = json!({});
    if let Some(stops) = env_stops {
        values["stops"] = json!(stops);
    }
    values["server"] = Value::Object(env_server.clone());
    json!({
        "stops": env_stops.unwrap_or(saved_stops), "savedStops": saved_stops,
        "server": saved_server, "bots": bots,
        "env": {
            "stops": env_stops.is_some(),
            "server": CAP_FIELDS.iter().filter(|(field, ..)| env_server.contains_key(*field)).map(|(field, ..)| *field).collect::<Vec<_>>(),
            "values": values,
        },
        "caps": caps,
    })
}

/// What a usage route reads besides the ledger.
pub struct Context<'a> {
    pub data_dir: &'a Path,
    pub saved: Option<Value>,
    pub env: &'a HashMap<String, String>,
    pub now: i64,
    pub bot_exists: &'a dyn Fn(&str) -> bool,
}

/// Whether `path` is one of the usage routes this module answers for `method`.
pub fn owns(method: &str, path: &str) -> bool {
    matches!(
        (method, path),
        (
            "GET",
            "/api/usage" | "/api/usage.csv" | "/api/usage/insights"
        ) | ("GET" | "PUT", "/api/usage/caps")
    )
}

/// Pinned Node's `createUsageRoutes` (summary and CSV) and `createUsageCapRoutes` for the owner.
pub fn handle(
    context: &Context<'_>,
    method: &str,
    path: &str,
    query: &[(String, String)],
    body: Option<&Value>,
) -> Reply {
    let param = |name: &str| {
        query
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    };
    if path == "/api/usage/caps" {
        if method == "GET" {
            return reply(
                200,
                caps_view(
                    context.data_dir,
                    context.saved.as_ref(),
                    context.env,
                    context.now,
                ),
            );
        }
        let mut issues = Vec::new();
        let parsed = body.and_then(|body| caps_body(body, &mut issues));
        let Some(parsed) = parsed.filter(|_| issues.is_empty()) else {
            let issue = issues
                .into_iter()
                .next()
                .unwrap_or_else(|| "Invalid input: expected object, received null".into());
            return error(400, issue);
        };
        let bots = parsed["bots"].as_object().cloned().unwrap_or_default();
        if let Some(unknown) = bots.keys().find(|id| !(context.bot_exists)(id)) {
            return error(404, format!("No such bot: {unknown}"));
        }
        let kept: Map<String, Value> = bots
            .iter()
            .map(|(id, limits)| (id.clone(), set_limits(limits)))
            .filter(|(_, limits)| !limits.is_empty())
            .map(|(id, limits)| (id, Value::Object(limits)))
            .collect();
        let caps = json!({
            "stops": parsed["stops"].as_str().unwrap_or("unattended"),
            "server": set_limits(&parsed["server"]),
            "bots": kept,
        });
        let view = caps_view(context.data_dir, Some(&caps), context.env, context.now);
        return Reply {
            caps: Some(caps),
            ..reply(200, view)
        };
    }
    if path == "/api/usage/insights" {
        return insights_route(context, param("from"), param("to"), param("tz"));
    }
    let Some(range) = parse_range(param("from"), param("to"), context.now) else {
        return error(400, RANGE_ERROR);
    };
    let rows = read_usage(context.data_dir, range);
    if path == "/api/usage.csv" {
        let name = format!(
            "attachment; filename=\"usage-{}-{}.csv\"",
            &iso(range.0)[..10],
            &iso(range.1)[..10]
        );
        return Reply {
            csv: Some((name, usage_csv(&rows))),
            ..reply(200, Value::Null)
        };
    }
    let group_by = param("groupBy").unwrap_or("bot");
    if !GROUPINGS.contains(&group_by) {
        return error(
            400,
            format!("groupBy must be one of {}", GROUPINGS.join(", ")),
        );
    }
    let split = param("splitBy");
    if split.is_some_and(|split| split != "model") {
        return error(400, "splitBy must be one of model");
    }
    let split = split.filter(|split| *split != group_by);
    let (groups, total) = summarize(&rows, group_by, split);
    reply(
        200,
        json!({
            "from": iso(range.0), "to": iso(range.1), "groupBy": group_by, "splitBy": split,
            "groups": groups.iter().map(Group::to_json).collect::<Vec<_>>(),
            "total": total.to_json(), "budget": null,
            "caps": caps_view(context.data_dir, context.saved.as_ref(), context.env, context.now),
            "notBilled": not_billed(&rows), "billing": null,
        }),
    )
}

/// The zone names Intl answers differently from the tzdb, generated with
/// `verification/time-zone-names-oracle.mjs`: ICU keeps CLDR's older canonical names (Node 26.13).
static ZONE_NAMES: std::sync::LazyLock<HashMap<String, String>> = std::sync::LazyLock::new(|| {
    serde_json::from_str(include_str!("usage/time-zone-names.json")).expect("zone names")
});

/// `validTimeZone` of pinned Node: the name Intl gives the zone, or None when Intl has no such zone.
pub fn time_zone_name(zone: &str) -> Option<(String, jiff::tz::TimeZone)> {
    if zone.is_empty() || zone.encode_utf16().count() > 64 {
        return None;
    }
    let found = jiff::tz::TimeZone::get(zone).ok()?;
    let name = found.iana_name()?.to_owned();
    if name.eq_ignore_ascii_case("Factory") {
        return None;
    }
    let name = ZONE_NAMES.get(&name).cloned().unwrap_or(name);
    Some((name, found))
}

struct Local {
    day: String,
    weekday: usize,
    hour: usize,
}

fn local_time(zone: &jiff::tz::TimeZone, ms: i64) -> Local {
    let at = zone.to_datetime(Timestamp::from_millisecond(ms).unwrap_or(Timestamp::UNIX_EPOCH));
    Local {
        day: format!("{:04}-{:02}-{:02}", at.year(), at.month(), at.day()),
        weekday: at.weekday().to_sunday_zero_offset() as usize,
        hour: at.hour() as usize,
    }
}

fn day_ms(day: &str) -> i64 {
    parse_range(Some(day), Some(day), 0).map_or(0, |(start, _)| start)
}

fn shift_day(day: &str, by: i64) -> String {
    day_key(day_ms(day) + by * DAY_MS)
}

fn days_between(from: &str, to: &str) -> Vec<String> {
    let mut days = Vec::new();
    let mut at = day_ms(from);
    while at <= day_ms(to) {
        days.push(day_key(at));
        at += DAY_MS;
    }
    days
}

fn fresh_input(row: &Value) -> i64 {
    let input = clean(&row["input"]);
    (input - clean(&row["cachedInput"]).min(input)).max(0)
}

fn duration(row: &Value) -> Option<i64> {
    let started = parse_ms(row["startedAt"].as_str().filter(|text| !text.is_empty())?)?;
    let ended = parse_ms(row["endedAt"].as_str().filter(|text| !text.is_empty())?)?;
    (ended >= started).then_some(ended - started)
}

/// One set of insight sums: totals, an entry or a bucket.
#[derive(Default)]
struct Sums {
    input: i64,
    cached: i64,
    output: i64,
    reasoning: i64,
    turns: i64,
    cost: Option<f64>,
    billed: Option<f64>,
    plan: f64,
    local: f64,
    unpriced: i64,
    errors: i64,
    tools: i64,
    duration: i64,
    timed: i64,
    seen: HashSet<String>,
}

impl Sums {
    fn add_amounts(&mut self, row: &Value, bucket: bool) {
        self.input += fresh_input(row);
        self.cached += clean(&row["cachedInput"]).min(clean(&row["input"]));
        self.output += clean(&row["output"]);
        self.reasoning += clean(&row["reasoning"]);
        match cost(row) {
            None => self.unpriced += 1,
            Some(cost) => {
                self.cost = Some(self.cost.unwrap_or(0.0) + cost);
                if row["billing"] == "local" {
                    self.local += cost;
                    self.billed.get_or_insert(0.0);
                } else if row["billing"] == "subscription" {
                    self.plan += cost;
                    if !bucket {
                        self.billed.get_or_insert(0.0);
                    }
                } else {
                    self.billed = Some(self.billed.unwrap_or(0.0) + cost);
                }
            }
        }
    }

    fn add_turn(&mut self, row: &Value) {
        self.turns += 1;
        if row["outcome"]["status"] == "error" {
            self.errors += 1;
        }
        self.tools += clean(&row["tools"]);
        if let Some(span) = duration(row) {
            self.duration += span;
            self.timed += 1;
        }
    }

    fn add(&mut self, row: &Value) {
        self.add_amounts(row, false);
        if first_in_turn(&mut self.seen, row) {
            self.add_turn(row);
        }
    }
}

/// One hour's or day's sums, with tokens and dollars by model.
#[derive(Default)]
struct Bucket {
    sums: Sums,
    models: Map<String, Value>,
    model_costs: Map<String, Value>,
}

fn opt(value: Option<f64>) -> Value {
    value.map_or(Value::Null, num)
}

fn totals_json(rows: &[(&Value, Local)], days: usize) -> Value {
    let mut sums = Sums::default();
    let mut active = HashSet::new();
    for (row, local) in rows {
        sums.add(row);
        active.insert(local.day.clone());
    }
    json!({
        "input": sums.input, "cachedInput": sums.cached, "output": sums.output, "reasoning": sums.reasoning,
        "turns": sums.turns, "costUsd": opt(sums.cost), "billedCostUsd": opt(sums.billed),
        "planCostUsd": num(sums.plan), "localCostUsd": num(sums.local), "unpriced": sums.unpriced,
        "errors": sums.errors, "tools": sums.tools, "durationMs": sums.duration, "timedTurns": sums.timed,
        "activeDays": active.len(), "days": days,
    })
}

fn entries_json(rows: &[&Value], group_by: &str, with_driver: bool) -> Value {
    let mut order: Vec<(String, String, String)> = Vec::new();
    let mut found: HashMap<String, Sums> = HashMap::new();
    for row in rows {
        let (key, label) = group_of(row, group_by);
        found
            .entry(key.clone())
            .or_insert_with(|| {
                order.push((key, label, text(row, "driverKind").to_owned()));
                Sums::default()
            })
            .add(row);
    }
    let mut out: Vec<(Option<f64>, i64, Value)> = order
        .into_iter()
        .map(|(key, label, driver)| {
            let sums = &found[&key];
            let mut entry = json!({
                "key": key, "label": label, "input": sums.input, "cachedInput": sums.cached,
                "output": sums.output, "reasoning": sums.reasoning, "turns": sums.turns,
                "costUsd": opt(sums.cost), "billedCostUsd": opt(sums.billed), "planCostUsd": num(sums.plan),
                "localCostUsd": num(sums.local), "errors": sums.errors, "durationMs": sums.duration,
                "timedTurns": sums.timed,
            });
            if with_driver && !driver.is_empty() {
                entry["driverKind"] = json!(driver);
            }
            (sums.cost, sums.input + sums.output, entry)
        })
        .collect();
    out.sort_by(|a, b| {
        let by_cost = b.0.unwrap_or(-1.0) - a.0.unwrap_or(-1.0);
        if by_cost == 0.0 || by_cost.is_nan() {
            b.1.cmp(&a.1)
        } else if by_cost > 0.0 {
            std::cmp::Ordering::Greater
        } else {
            std::cmp::Ordering::Less
        }
    });
    out.into_iter().map(|(_, _, entry)| entry).collect()
}

/// `summarizeInsights` of pinned Node for rows read by `insightReadRange`.
fn insights(
    rows: &[Value],
    from: &str,
    to: &str,
    zone_name: &str,
    zone: &jiff::tz::TimeZone,
) -> Value {
    let day_list = days_between(from, to);
    let previous_from = shift_day(from, -(day_list.len() as i64));
    let previous_to = shift_day(from, -1);
    let mut current: Vec<(&Value, Local)> = Vec::new();
    let mut before: Vec<(&Value, Local)> = Vec::new();
    for row in rows {
        let Some(at) = row["at"].as_str().and_then(parse_ms) else {
            continue;
        };
        let started = row["startedAt"]
            .as_str()
            .filter(|text| !text.is_empty())
            .and_then(parse_ms);
        let local = local_time(zone, started.unwrap_or(at));
        if local.day.as_str() >= from && local.day.as_str() <= to {
            current.push((row, local));
        } else if local.day >= previous_from && local.day <= previous_to {
            before.push((row, local));
        }
    }
    let hourly = day_list.len() == 1;
    let starts: Vec<String> = if hourly {
        (0..24).map(|hour| format!("{from}T{hour:02}")).collect()
    } else {
        day_list.clone()
    };
    let mut buckets: Vec<Bucket> = starts.iter().map(|_| Bucket::default()).collect();
    let mut bucket_seen = HashSet::new();
    let mut hours = vec![vec![0_i64; 24]; 7];
    for (row, local) in &current {
        let start = if hourly {
            format!("{}T{:02}", local.day, local.hour)
        } else {
            local.day.clone()
        };
        let Some(index) = starts.iter().position(|value| *value == start) else {
            continue;
        };
        let Bucket {
            sums,
            models,
            model_costs,
        } = &mut buckets[index];
        sums.add_amounts(row, true);
        if first_in_turn(&mut bucket_seen, row) {
            sums.add_turn(row);
            hours[local.weekday][local.hour] += 1;
        }
        let model = group_of(row, "model").0;
        let tokens = fresh_input(row) + clean(&row["output"]);
        let held = models.get(&model).and_then(Value::as_i64).unwrap_or(0);
        models.insert(model.clone(), json!(held + tokens));
        let spent = model_costs
            .get(&model)
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        model_costs.insert(model, num(spent + cost(row).unwrap_or(0.0)));
    }
    let buckets: Vec<Value> = starts
        .iter()
        .zip(buckets)
        .map(|(start, Bucket { sums, models, model_costs })| {
            json!({
                "start": start, "input": sums.input, "cachedInput": sums.cached, "output": sums.output,
                "reasoning": sums.reasoning, "turns": sums.turns, "costUsd": num(sums.cost.unwrap_or(0.0)),
                "billedCostUsd": num(sums.billed.unwrap_or(0.0)), "planCostUsd": num(sums.plan),
                "localCostUsd": num(sums.local), "unpriced": sums.unpriced, "errors": sums.errors,
                "durationMs": sums.duration, "timedTurns": sums.timed, "models": models, "modelCosts": model_costs,
            })
        })
        .collect();
    let rows_now: Vec<&Value> = current.iter().map(|(row, _)| *row).collect();
    json!({
        "from": from, "to": to, "timeZone": zone_name,
        "totals": totals_json(&current, day_list.len()),
        "previous": totals_json(&before, day_list.len()),
        "unit": if hourly { "hour" } else { "day" },
        "buckets": buckets, "hours": hours,
        "models": entries_json(&rows_now, "model", true),
        "bots": entries_json(&rows_now, "bot", false),
        "engines": entries_json(&rows_now, "engine", false),
        "people": entries_json(&rows_now, "user", false),
        "routines": entries_json(&rows_now, "routine", false),
        "departments": entries_json(&rows_now, "department", false),
    })
}

/// `GET /api/usage/insights` of pinned Node.
fn insights_route(
    context: &Context<'_>,
    from: Option<&str>,
    to: Option<&str>,
    tz: Option<&str>,
) -> Reply {
    let (Some(from), Some(to)) = (from.filter(|v| !v.is_empty()), to.filter(|v| !v.is_empty()))
    else {
        return error(400, RANGE_ERROR);
    };
    if parse_range(Some(from), Some(to), context.now).is_none() {
        return error(400, RANGE_ERROR);
    }
    let Some((name, zone)) = time_zone_name(tz.unwrap_or("UTC")) else {
        return error(400, "tz must be an IANA time zone");
    };
    let length = days_between(from, to).len() as i64;
    let read_from = day_ms(&shift_day(from, -length - 1));
    let read_to = day_ms(&shift_day(to, 1)) + DAY_MS - 1;
    let rows = read_usage(context.data_dir, (read_from, read_to));
    reply(200, insights(&rows, from, to, &name, &zone))
}
