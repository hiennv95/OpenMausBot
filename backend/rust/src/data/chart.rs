//! Pinned Node's `server/data/chart-compiler.ts`: a small chart spec becomes one statement that reduces the rows, and the
//! Vega-Lite spec that draws them. Output columns are named for their Vega-Lite channel, never the source column.

use std::cmp::Ordering;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use super::engine::Column;
use super::{DataError, quote_identifier};

pub const CHART_MAX_MARKS: usize = 10_000;
/// Exactly this many rows means the reduction overflowed.
pub const CHART_SQL_LIMIT: usize = CHART_MAX_MARKS + 1;
const TOP_N_DEFAULT: u64 = 20;
const BINS_DEFAULT: u64 = 30;
const TIME_BUCKETS_TARGET: u64 = 500;
const M4_WIDTH: u64 = 800;
const SAMPLE_SEED: u64 = 42;

const CHART_TYPES: [&str; 7] = [
    "bar",
    "line",
    "area",
    "scatter",
    "histogram",
    "pie",
    "heatmap",
];
const AGGS: [&str; 6] = ["count", "sum", "avg", "min", "max", "median"];
const SORTS: [&str; 4] = ["x", "-x", "y", "-y"];
const TIME_UNITS: [(&str, &str); 6] = [
    ("hour", "INTERVAL 1 HOUR"),
    ("day", "INTERVAL 1 DAY"),
    ("week", "INTERVAL 1 WEEK"),
    ("month", "INTERVAL 1 MONTH"),
    ("quarter", "INTERVAL 3 MONTH"),
    ("year", "INTERVAL 1 YEAR"),
];
const MONEY: &str = ",.4~g";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnClass {
    Numeric,
    Temporal,
    Categorical,
    Boolean,
}

/// `columnClass`.
pub fn column_class(ty: &str) -> ColumnClass {
    static NESTED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(STRUCT|MAP|LIST|UNION)\b").expect("nested type"));
    static NUMERIC: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(U?TINYINT|U?SMALLINT|U?INTEGER|U?INT\d*|U?BIGINT|U?HUGEINT|FLOAT|REAL|DOUBLE|DECIMAL|NUMERIC)\b")
            .expect("numeric type")
    });
    let t = super::engine::js_trim(ty).to_uppercase();
    if t.contains('[') || NESTED.is_match(&t) {
        ColumnClass::Categorical
    } else if t == "BOOLEAN" || t == "BOOL" {
        ColumnClass::Boolean
    } else if t.starts_with("DATE") || t.starts_with("TIMESTAMP") {
        ColumnClass::Temporal
    } else if NUMERIC.is_match(&t) {
        ColumnClass::Numeric
    } else {
        ColumnClass::Categorical
    }
}

pub struct Compiled {
    pub sql: String,
    pub vega_lite: Value,
    /// `method` and `note`.
    pub reduction: Map<String, Value>,
}

fn spec_invalid(message: &str) -> DataError {
    DataError::new("spec_invalid", message)
}

/// `Number.prototype.toLocaleString("en-US")` for a whole number.
pub fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// `String.prototype.localeCompare` under the default ICU collation, closely enough for column names: letters compare
/// without case first, then lower case before upper.
fn locale_compare(a: &str, b: &str) -> Ordering {
    let fold = |text: &str| -> Vec<(bool, char)> {
        text.chars()
            .map(|ch| {
                (
                    !ch.is_alphanumeric(),
                    ch.to_lowercase().next().unwrap_or(ch),
                )
            })
            .collect()
    };
    fold(a).cmp(&fold(b)).then_with(|| {
        let case = |text: &str| -> Vec<bool> { text.chars().map(char::is_uppercase).collect() };
        case(a).cmp(&case(b))
    })
}

fn candidates_for(name: &str, columns: &[Column]) -> Vec<String> {
    let needle = name.to_lowercase();
    let score = |column: &str| {
        let h = column.to_lowercase();
        if h == needle {
            0
        } else if h.contains(&needle) || needle.contains(&h) {
            1
        } else if h.chars().next() == needle.chars().next() {
            2
        } else {
            3
        }
    };
    let mut names: Vec<&str> = columns.iter().map(|column| column.name.as_str()).collect();
    names.sort_by(|a, b| score(a).cmp(&score(b)).then_with(|| locale_compare(a, b)));
    names.into_iter().take(8).map(str::to_owned).collect()
}

struct Resolved {
    name: String,
    ty: String,
    cls: ColumnClass,
    id: String,
}

fn resolve(role: &str, value: &Value, columns: &[Column]) -> Result<Resolved, DataError> {
    let name = value
        .as_str()
        .filter(|name| !name.is_empty())
        .ok_or_else(|| spec_invalid(&format!("{role} must name a column")))?;
    let Some(column) = columns.iter().find(|column| column.name == name) else {
        let candidates = candidates_for(name, columns);
        let hint = if candidates.is_empty() {
            "The result has no columns".to_owned()
        } else {
            format!("Columns: {}", candidates.join(", "))
        };
        return Err(
            spec_invalid(&format!("Column \"{name}\" ({role}) is not in the result"))
                .with_hint(&hint)
                .with_candidates(candidates),
        );
    };
    Ok(Resolved {
        name: column.name.clone(),
        ty: column.ty.clone(),
        cls: column_class(&column.ty),
        id: format!("src.{}", quote_identifier(&column.name)),
    })
}

fn vega_type(c: &Resolved) -> &'static str {
    match c.cls {
        ColumnClass::Numeric => "quantitative",
        ColumnClass::Temporal => "temporal",
        _ => "nominal",
    }
}

fn time_axis() -> Value {
    json!({
        "formatType": "time",
        "format": {"year": "%Y", "quarter": "%b", "month": "%b", "week": "%b %-d", "date": "%b %-d", "hours": "%-I %p", "minutes": "%-I:%M %p", "seconds": "%-I:%M:%S", "milliseconds": "%-I:%M:%S.%L"},
    })
}

struct Cte {
    name: String,
    body: String,
}

struct Dimension {
    expr: String,
    end: Option<(String, String)>,
    cte: Option<Cte>,
    encoding: Value,
    end_encoding: Option<Value>,
    tooltip: Vec<Value>,
    reduction: (String, String),
}

/// The fields of a chart spec this compiler reads.
struct Spec<'a> {
    raw: &'a Map<String, Value>,
    sort: Option<&'a str>,
}

impl<'a> Spec<'a> {
    fn text(&self, key: &str) -> Option<&'a str> {
        self.raw.get(key).and_then(Value::as_str)
    }

    fn whole(&self, key: &str) -> Option<u64> {
        self.raw.get(key).and_then(Value::as_f64).map(|n| n as u64)
    }

    fn ty(&self) -> &'a str {
        self.text("type").unwrap_or_default()
    }
}

fn categorical(x: &Resolved, channel: &str, spec: &Spec) -> Dimension {
    let mut encoding = json!({"field": channel, "type": "nominal", "title": x.name});
    match spec.sort {
        Some("-x") => encoding["sort"] = json!("descending"),
        Some(sort @ ("y" | "-y")) => encoding["sort"] = json!(sort),
        _ => {}
    }
    Dimension {
        expr: format!("CAST({} AS VARCHAR)", x.id),
        end: None,
        cte: None,
        encoding,
        end_encoding: None,
        tooltip: vec![json!({"field": channel, "type": "nominal", "title": x.name})],
        reduction: ("group".into(), format!("grouped by {}", x.name)),
    }
}

fn binned(x: &Resolved, channel: &str, bins: u64, bars: bool) -> Dimension {
    static INTEGER_TYPE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^U?(TINYINT|SMALLINT|INTEGER|INT\d*|BIGINT|HUGEINT)$").expect("integer type")
    });
    let v = format!("CAST({} AS DOUBLE)", x.id);
    let whole = INTEGER_TYPE.is_match(&super::engine::js_trim(&x.ty).to_uppercase());
    let width = if whole {
        format!("greatest(1, ceil((max({v}) - min({v}) + 1) / {bins}))")
    } else {
        format!("CASE WHEN max({v}) = min({v}) THEN 1 ELSE (max({v}) - min({v})) / {bins} END")
    };
    let name = format!("bins_{channel}");
    let cte = Cte {
        body: format!(
            "\n  SELECT min({v}) AS lo,\n         {width} AS width\n  FROM src\n  WHERE isfinite({v})\n"
        ),
        name: name.clone(),
    };
    let bin = format!(
        "CASE WHEN isfinite({v}) THEN least(floor(({v} - {name}.lo) / {name}.width), {}) ELSE NULL END",
        bins - 1
    );
    let start = format!("{name}.lo + {bin} * {name}.width");
    let end = format!("{channel}2");
    let reduction = (
        "bins".to_owned(),
        format!("{bins} equal-width bins of {}", x.name),
    );
    if bars {
        let mut encoding =
            json!({"field": channel, "type": "quantitative", "title": x.name, "bin": "binned"});
        if whole {
            encoding["axis"] = json!({"format": "d"});
        }
        Dimension {
            expr: start,
            end: Some((
                end.clone(),
                format!("{name}.lo + ({bin} + 1) * {name}.width"),
            )),
            cte: Some(cte),
            encoding,
            end_encoding: Some(json!({"field": end})),
            tooltip: vec![
                json!({"field": channel, "type": "quantitative", "title": format!("{} from", x.name), "format": ".4~g"}),
                json!({"field": end, "type": "quantitative", "title": "to", "format": ".4~g"}),
            ],
            reduction,
        }
    } else {
        Dimension {
            expr: format!("{start} + {name}.width / 2"),
            end: None,
            cte: Some(cte),
            encoding: json!({"field": channel, "type": "quantitative", "title": x.name}),
            end_encoding: None,
            tooltip: vec![
                json!({"field": channel, "type": "quantitative", "title": x.name, "format": ".4~g"}),
            ],
            reduction,
        }
    }
}

fn time_bucketed(x: &Resolved, channel: &str, spec: &Spec, bars: bool) -> Dimension {
    let is_date = super::engine::js_trim(&x.ty).to_uppercase() == "DATE";
    let time_unit = spec.text("timeUnit");
    let (unit, cte) = match time_unit
        .and_then(|unit| TIME_UNITS.iter().find(|(name, _)| *name == unit))
    {
        Some((_, interval)) => ((*interval).to_owned(), None),
        None => {
            let name = format!("span_{channel}");
            let steps: [(&str, u64, u64); 5] = [
                ("INTERVAL 1 HOUR", 3600, 86400),
                ("INTERVAL 1 DAY", 86400, 7 * 86400),
                ("INTERVAL 1 WEEK", 604_800, 28 * 86400),
                ("INTERVAL 1 MONTH", 2_629_800, 89 * 86400),
                ("INTERVAL 3 MONTH", 7_889_400, 365 * 86400),
            ];
            let whens: Vec<String> = steps
                .iter()
                .filter(|(interval, _, _)| !(is_date && *interval == "INTERVAL 1 HOUR"))
                .map(|(interval, seconds, next)| {
                    format!(
                        "    WHEN span <= {} AND step < {next} THEN {interval}",
                        TIME_BUCKETS_TARGET * seconds
                    )
                })
                .collect();
            let body = format!(
                "\n  SELECT CASE\n{}\n    ELSE INTERVAL 1 YEAR END AS unit\n  FROM (\n    SELECT epoch(max(v) - min(v)) AS span, coalesce(min(gap), 0) AS step\n    FROM (\n      SELECT v, epoch(v - lag(v) OVER (ORDER BY v)) AS gap\n      FROM (SELECT DISTINCT CAST({id} AS TIMESTAMP) AS v FROM src WHERE {id} IS NOT NULL)\n    )\n  )\n",
                whens.join("\n"),
                id = x.id
            );
            (format!("{name}.unit"), Some(Cte { name, body }))
        }
    };
    let bucket = format!("time_bucket({unit}, {})", x.id);
    let end = format!("{channel}2");
    let unit_note = match time_unit {
        Some(unit) => format!("by {unit}"),
        None => format!(
            "by hour, day, week, month, quarter or year, whichever keeps under {TIME_BUCKETS_TARGET} buckets"
        ),
    };
    Dimension {
        end: bars.then(|| (end.clone(), format!("{bucket} + {unit}"))),
        end_encoding: bars.then(|| json!({"field": end})),
        expr: bucket,
        cte,
        encoding: json!({"field": channel, "type": "temporal", "title": x.name, "axis": time_axis()}),
        tooltip: vec![json!({"field": channel, "type": "temporal", "title": x.name})],
        reduction: (
            "timeBucket".into(),
            format!("{} bucketed {unit_note}", x.name),
        ),
    }
}

fn dimension(x: &Resolved, channel: &str, spec: &Spec, bars: bool) -> Dimension {
    match x.cls {
        ColumnClass::Numeric => {
            binned(x, channel, spec.whole("bins").unwrap_or(BINS_DEFAULT), bars)
        }
        ColumnClass::Temporal => time_bucketed(x, channel, spec, bars),
        _ => categorical(x, channel, spec),
    }
}

struct Measure {
    expr: String,
    title: String,
    ty: &'static str,
}

fn measure(spec: &Spec, y: Option<&Resolved>) -> Result<Measure, DataError> {
    let agg = spec
        .text("agg")
        .unwrap_or(if y.is_some() { "sum" } else { "count" });
    if agg == "count" {
        return Ok(match y {
            Some(y) => Measure {
                expr: format!("count({})", y.id),
                title: format!("count of {}", y.name),
                ty: "quantitative",
            },
            None => Measure {
                expr: "count(*)".into(),
                title: "count".into(),
                ty: "quantitative",
            },
        });
    }
    let Some(y) = y else {
        return Err(spec_invalid(&format!("agg \"{agg}\" needs y"))
            .with_hint("Name the column to aggregate in y, or drop agg to count rows"));
    };
    if agg == "min" || agg == "max" {
        if y.cls != ColumnClass::Numeric && y.cls != ColumnClass::Temporal {
            return Err(spec_invalid(&format!(
                "agg \"{agg}\" needs a numeric or date y; \"{}\" is {}",
                y.name, y.ty
            ))
            .with_hint("Use count, or pick a numeric or date column"));
        }
        return Ok(Measure {
            expr: format!("{agg}({})", y.id),
            title: format!("{agg}({})", y.name),
            ty: vega_type(y),
        });
    }
    if y.cls != ColumnClass::Numeric {
        return Err(spec_invalid(&format!(
            "agg \"{agg}\" needs a numeric y; \"{}\" is {}",
            y.name, y.ty
        ))
        .with_hint("Use count, min or max, or pick a numeric column"));
    }
    Ok(Measure {
        expr: format!("{agg}({})", y.id),
        title: format!("{agg}({})", y.name),
        ty: "quantitative",
    })
}

fn color_encoding(color: &Resolved) -> Value {
    json!({"field": "color", "type": vega_type(color), "title": color.name})
}

struct Plan {
    ctes: Vec<Cte>,
    body: String,
    vega_lite: Value,
    reduction: (String, String),
}

fn vega_lite_spec(mark: &str, mut encoding: Map<String, Value>, tooltip: Vec<Value>) -> Value {
    let ranged = mark == "bar" && encoding.contains_key("x2");
    encoding.insert("tooltip".into(), Value::Array(tooltip));
    json!({
        "$schema": "https://vega.github.io/schema/vega-lite/v6.json",
        "width": "container",
        "height": 280,
        "data": {"name": "table"},
        "mark": if ranged { json!({"type": mark, "orient": "vertical"}) } else { json!({"type": mark}) },
        "encoding": encoding,
    })
}

fn check_spec(raw: &Map<String, Value>) -> Result<(), DataError> {
    let listed = |names: &[&str]| names.join(", ");
    let one_of = |key: &str, allowed: &[&str]| match raw.get(key) {
        None => true,
        Some(value) => value.as_str().is_some_and(|text| allowed.contains(&text)),
    };
    if !raw
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|ty| CHART_TYPES.contains(&ty))
    {
        return Err(spec_invalid(&format!(
            "chart.type must be one of {}",
            listed(&CHART_TYPES)
        )));
    }
    if !one_of("agg", &AGGS) {
        return Err(spec_invalid(&format!(
            "chart.agg must be one of {}",
            listed(&AGGS)
        )));
    }
    if !one_of("sort", &SORTS) {
        return Err(spec_invalid(&format!(
            "chart.sort must be one of {}",
            listed(&SORTS)
        )));
    }
    let units: Vec<&str> = TIME_UNITS.iter().map(|(name, _)| *name).collect();
    if !one_of("timeUnit", &units) {
        return Err(spec_invalid(&format!(
            "chart.timeUnit must be one of {}",
            listed(&units)
        )));
    }
    for key in ["limit", "bins"] {
        if let Some(value) = raw.get(key) {
            let fits = value
                .as_f64()
                .is_some_and(|n| n.fract() == 0.0 && (1.0..=CHART_MAX_MARKS as f64).contains(&n));
            if !fits {
                return Err(spec_invalid(&format!(
                    "chart.{key} must be a whole number from 1 to {CHART_MAX_MARKS}"
                )));
            }
        }
    }
    if raw.get("stack").is_some_and(|stack| !stack.is_boolean()) {
        return Err(spec_invalid("chart.stack must be true or false"));
    }
    Ok(())
}

fn top_n_ctes(x_expr: &str, measure_expr: &str, n: u64) -> Vec<Cte> {
    vec![
        Cte {
            name: "kept".into(),
            body: format!(
                "\n  SELECT {x_expr} AS x\n  FROM src\n  GROUP BY ALL\n  ORDER BY {measure_expr} DESC NULLS LAST, x\n  LIMIT {n}\n"
            ),
        },
        Cte {
            name: "other_bucket".into(),
            body: format!(
                "\n  SELECT label\n  FROM (\n    SELECT i, CASE WHEN i = 0 THEN 'other' ELSE 'other (' || CAST(i + 1 AS VARCHAR) || ')' END AS label\n    FROM range({}) candidates(i)\n  ) labels\n  WHERE NOT EXISTS (SELECT 1 FROM kept WHERE x = label)\n  ORDER BY i\n  LIMIT 1\n",
                n + 1
            ),
        },
    ]
}

fn fold_to_other(x_expr: &str) -> String {
    format!(
        "CASE WHEN {x_expr} IN (SELECT x FROM kept) THEN {x_expr} ELSE (SELECT label FROM other_bucket) END"
    )
}

fn is_categorical(c: &Resolved) -> bool {
    matches!(c.cls, ColumnClass::Categorical | ColumnClass::Boolean)
}

fn with_format(mut tooltip: Value, ty: &str) -> Value {
    if ty == "quantitative" {
        tooltip["format"] = json!(MONEY);
    }
    tooltip
}

fn plan_cartesian(
    spec: &Spec,
    x: &Resolved,
    y: Option<&Resolved>,
    color: Option<&Resolved>,
) -> Result<Plan, DataError> {
    let ty = spec.ty();
    let bars = ty == "bar" || ty == "histogram";
    let mark = if bars { "bar" } else { ty };
    if let Some(y) = y
        && !bars
        && x.cls == ColumnClass::Temporal
        && y.cls == ColumnClass::Numeric
        && !spec.raw.contains_key("agg")
        && !spec.raw.contains_key("timeUnit")
    {
        return Ok(plan_m4(x, y, color, mark));
    }
    let m = measure(spec, y)?;
    let dim = dimension(x, "x", spec, bars);
    let mut ctes: Vec<Cte> = Vec::new();
    let cte_name = dim.cte.as_ref().map(|cte| cte.name.clone());
    if let Some(cte) = dim.cte {
        ctes.push(cte);
    }
    let mut x_expr = dim.expr.clone();
    let mut reduction = dim.reduction.clone();
    if is_categorical(x) {
        let n = spec.whole("limit").unwrap_or(TOP_N_DEFAULT);
        ctes.extend(top_n_ctes(&x_expr, &m.expr, n));
        x_expr = fold_to_other(&x_expr);
        reduction = (
            "topN".into(),
            format!(
                "top {n} of {} by {}, the rest grouped separately",
                x.name, m.title
            ),
        );
    }
    let mut selects = vec![format!("{x_expr} AS x")];
    if let Some((channel, expr)) = &dim.end {
        selects.push(format!("{expr} AS {channel}"));
    }
    if let Some(color) = color {
        selects.push(format!("CAST({} AS VARCHAR) AS color", color.id));
    }
    selects.push(format!("{} AS y", m.expr));
    let from = match &cte_name {
        Some(name) => format!("src, {name}"),
        None => "src".into(),
    };
    let order_by = match spec.sort {
        Some("-y") => "y DESC",
        Some("y") => "y",
        Some("-x") => "x DESC",
        _ => "x",
    };
    let body = format!(
        "SELECT {}\nFROM {from}\nGROUP BY ALL\nORDER BY {order_by}",
        selects.join(",\n       ")
    );
    let mut y_encoding = json!({"field": "y", "type": m.ty, "title": m.title});
    let mut encoding = Map::new();
    encoding.insert("x".into(), dim.encoding.clone());
    encoding.insert("y".into(), Value::Null);
    if let Some(end) = &dim.end_encoding {
        encoding.insert("x2".into(), end.clone());
    }
    let mut tooltip = dim.tooltip.clone();
    if let Some(color) = color {
        encoding.insert(
            "color".into(),
            json!({"field": "color", "type": "nominal", "title": color.name}),
        );
        tooltip.push(json!({"field": "color", "type": "nominal", "title": color.name}));
        if spec.raw.get("stack") == Some(&Value::Bool(false)) {
            y_encoding["stack"] = Value::Null;
            if bars && is_categorical(x) {
                encoding.insert("xOffset".into(), json!({"field": "color"}));
            } else if mark != "line" {
                encoding.insert("opacity".into(), json!({"value": 0.6}));
            }
        }
        reduction.1 = format!("{}, by {}", reduction.1, color.name);
    }
    encoding.insert("y".into(), y_encoding);
    tooltip.push(with_format(
        json!({"field": "y", "type": m.ty, "title": m.title}),
        m.ty,
    ));
    Ok(Plan {
        ctes,
        body,
        vega_lite: vega_lite_spec(mark, encoding, tooltip),
        reduction,
    })
}

fn plan_m4(x: &Resolved, y: &Resolved, color: Option<&Resolved>, mark: &str) -> Plan {
    let t = format!("epoch_ms(CAST({} AS TIMESTAMP))", x.id);
    let partition = if color.is_some() { "px, color" } else { "px" };
    let mut selects = vec![
        format!("{} AS x", x.id),
        format!("CAST({} AS DOUBLE) AS y", y.id),
    ];
    if let Some(color) = color {
        selects.push(format!("CAST({} AS VARCHAR) AS color", color.id));
    }
    let ctes = vec![
        Cte {
            name: "span".into(),
            body: format!(
                "\n  SELECT min({t}) AS t0, max({t}) AS t1\n  FROM src\n  WHERE {} IS NOT NULL AND {} IS NOT NULL\n",
                x.id, y.id
            ),
        },
        Cte {
            name: "px".into(),
            body: format!(
                "\n  SELECT least(floor({M4_WIDTH} * ({t} - span.t0) / greatest(span.t1 - span.t0, 1)), {}) AS px,\n         {}\n  FROM src, span\n  WHERE {} IS NOT NULL AND {} IS NOT NULL\n",
                M4_WIDTH - 1,
                selects.join(",\n         "),
                x.id,
                y.id
            ),
        },
    ];
    let windows: Vec<String> = [
        "ORDER BY x",
        "ORDER BY x DESC",
        "ORDER BY y, x",
        "ORDER BY y DESC, x",
    ]
    .iter()
    .map(|order| format!("row_number() OVER (PARTITION BY {partition} {order}) = 1"))
    .collect();
    let body = format!(
        "SELECT x, y{}\nFROM px\nQUALIFY {}\nORDER BY {}",
        if color.is_some() { ", color" } else { "" },
        windows.join("\n     OR "),
        if color.is_some() { "color, x" } else { "x" }
    );
    let mut y_encoding = json!({"field": "y", "type": "quantitative", "title": y.name});
    if mark == "area" {
        y_encoding["stack"] = Value::Null;
    }
    let mut encoding = Map::new();
    encoding.insert(
        "x".into(),
        json!({"field": "x", "type": "temporal", "title": x.name, "axis": time_axis()}),
    );
    encoding.insert("y".into(), y_encoding);
    let mut tooltip = vec![
        json!({"field": "x", "type": "temporal", "title": x.name}),
        json!({"field": "y", "type": "quantitative", "title": y.name, "format": MONEY}),
    ];
    if let Some(color) = color {
        encoding.insert("color".into(), color_encoding(color));
        tooltip.push(json!({"field": "color", "type": "nominal", "title": color.name}));
    }
    let by = color.map_or_else(String::new, |color| format!(", by {}", color.name));
    Plan {
        ctes,
        body,
        vega_lite: vega_lite_spec(mark, encoding, tooltip),
        reduction: (
            "m4".into(),
            format!(
                "M4: first, last, lowest and highest {} per pixel column at {M4_WIDTH} px{by}",
                y.name
            ),
        ),
    }
}

fn plan_pie(spec: &Spec, x: &Resolved, y: Option<&Resolved>) -> Result<Plan, DataError> {
    let m = measure(spec, y)?;
    let n = spec.whole("limit").unwrap_or(TOP_N_DEFAULT);
    let x_expr = format!("CAST({} AS VARCHAR)", x.id);
    let ctes = top_n_ctes(&x_expr, &m.expr, n);
    let folded = fold_to_other(&x_expr);
    let order_by = match spec.sort {
        Some("y") => "y",
        Some("-x") => "x DESC",
        Some("x") => "x",
        _ => "y DESC",
    };
    let category_order = matches!(spec.sort, Some("x" | "-x"));
    let body = format!(
        "SELECT {folded} AS x,\n       {} AS y\nFROM src\nGROUP BY ALL\nORDER BY {order_by}",
        m.expr
    );
    let mut encoding = Map::new();
    encoding.insert(
        "theta".into(),
        json!({"field": "y", "type": "quantitative", "title": m.title}),
    );
    encoding.insert(
        "color".into(),
        json!({"field": "x", "type": "nominal", "title": x.name}),
    );
    encoding.insert(
        "order".into(),
        json!({
            "field": if category_order { "x" } else { "y" },
            "type": if category_order { "nominal" } else { "quantitative" },
            "sort": if matches!(spec.sort, Some("x" | "y")) { "ascending" } else { "descending" },
        }),
    );
    let tooltip = vec![
        json!({"field": "x", "type": "nominal", "title": x.name}),
        json!({"field": "y", "type": "quantitative", "title": m.title, "format": MONEY}),
    ];
    Ok(Plan {
        ctes,
        body,
        vega_lite: vega_lite_spec("arc", encoding, tooltip),
        reduction: (
            "topN".into(),
            format!(
                "top {n} of {} by {}, the rest grouped separately",
                x.name, m.title
            ),
        ),
    })
}

fn plan_scatter(
    x: &Resolved,
    y: Option<&Resolved>,
    color: Option<&Resolved>,
    size: Option<&Resolved>,
) -> Result<Plan, DataError> {
    let y = y.ok_or_else(|| {
        spec_invalid("scatter needs y").with_hint("Name the column for the y axis")
    })?;
    if let Some(size) = size
        && size.cls != ColumnClass::Numeric
    {
        return Err(spec_invalid(&format!(
            "size needs a numeric column; \"{}\" is {}",
            size.name, size.ty
        )));
    }
    let mut selects = vec![format!("{} AS x", x.id), format!("{} AS y", y.id)];
    if let Some(color) = color {
        selects.push(format!("{} AS color", color.id));
    }
    if let Some(size) = size {
        selects.push(format!("{} AS size", size.id));
    }
    let required: Vec<String> = [x, y]
        .iter()
        .filter(|axis| matches!(axis.cls, ColumnClass::Numeric | ColumnClass::Temporal))
        .map(|axis| format!("{} IS NOT NULL", axis.id))
        .collect();
    let source = if required.is_empty() {
        "src".to_owned()
    } else {
        format!(
            "(SELECT * FROM src WHERE {}) AS src",
            required.join(" AND ")
        )
    };
    let body = format!(
        "SELECT {}\nFROM {source} USING SAMPLE reservoir({CHART_MAX_MARKS} ROWS) REPEATABLE ({SAMPLE_SEED})",
        selects.join(",\n       ")
    );
    let mut encoding = Map::new();
    encoding.insert(
        "x".into(),
        json!({"field": "x", "type": vega_type(x), "title": x.name}),
    );
    encoding.insert(
        "y".into(),
        json!({"field": "y", "type": vega_type(y), "title": y.name}),
    );
    let mut tooltip = vec![
        json!({"field": "x", "type": vega_type(x), "title": x.name}),
        json!({"field": "y", "type": vega_type(y), "title": y.name}),
    ];
    if let Some(color) = color {
        encoding.insert("color".into(), color_encoding(color));
        tooltip.push(json!({"field": "color", "type": vega_type(color), "title": color.name}));
    }
    if let Some(size) = size {
        encoding.insert(
            "size".into(),
            json!({"field": "size", "type": "quantitative", "title": size.name}),
        );
        tooltip.push(json!({"field": "size", "type": "quantitative", "title": size.name}));
    }
    Ok(Plan {
        ctes: Vec::new(),
        body,
        vega_lite: vega_lite_spec("point", encoding, tooltip),
        reduction: (
            "sample".into(),
            format!(
                "reservoir sample of up to {} rows (seed {SAMPLE_SEED})",
                thousands(CHART_MAX_MARKS)
            ),
        ),
    })
}

fn plan_heatmap(
    spec: &Spec,
    x: &Resolved,
    y: Option<&Resolved>,
    color: Option<&Resolved>,
) -> Result<Plan, DataError> {
    let color = color.ok_or_else(|| {
        spec_invalid("heatmap needs color: the column for the second axis")
            .with_hint("x and color are the two axes; y (or count) colours the cells")
    })?;
    let m = measure(spec, y)?;
    let unsorted = Spec {
        raw: spec.raw,
        sort: None,
    };
    let dx = dimension(x, "x", &unsorted, true);
    let dy = dimension(color, "y", &unsorted, true);
    let mut selects = vec![format!("{} AS x", dx.expr)];
    if let Some((channel, expr)) = &dx.end {
        selects.push(format!("{expr} AS {channel}"));
    }
    selects.push(format!("{} AS y", dy.expr));
    if let Some((channel, expr)) = &dy.end {
        selects.push(format!("{expr} AS {channel}"));
    }
    selects.push(format!("{} AS color", m.expr));
    let ctes: Vec<Cte> = [dx.cte, dy.cte].into_iter().flatten().collect();
    let mut from = vec!["src".to_owned()];
    from.extend(ctes.iter().map(|cte| cte.name.clone()));
    let body = format!(
        "SELECT {}\nFROM {}\nGROUP BY ALL\nORDER BY x, y",
        selects.join(",\n       "),
        from.join(", ")
    );
    let mut encoding = Map::new();
    encoding.insert("x".into(), dx.encoding);
    encoding.insert("y".into(), dy.encoding);
    encoding.insert(
        "color".into(),
        json!({"field": "color", "type": m.ty, "title": m.title}),
    );
    if let Some(end) = dx.end_encoding {
        encoding.insert("x2".into(), end);
    }
    if let Some(end) = dy.end_encoding {
        encoding.insert("y2".into(), end);
    }
    let mut tooltip = dx.tooltip;
    tooltip.extend(dy.tooltip);
    tooltip.push(with_format(
        json!({"field": "color", "type": m.ty, "title": m.title}),
        m.ty,
    ));
    Ok(Plan {
        ctes,
        body,
        vega_lite: vega_lite_spec("rect", encoding, tooltip),
        reduction: (
            "group".into(),
            format!("{} by {} and {}", m.title, x.name, color.name),
        ),
    })
}

/// `compileChart`: `spec_invalid` for a spec that names missing columns or mixes encodings that do not fit.
pub fn compile_chart(spec: &Value, columns: &[Column], from: &str) -> Result<Compiled, DataError> {
    static IDENTIFIER: &str = r#"(?:"(?:[^"]|"")+"|[A-Za-z_][A-Za-z0-9_$]*)"#;
    static FROM_TARGET: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"^(?:\((?s:.+)\)|{IDENTIFIER}(?:\.{IDENTIFIER}){{0,2}})$"
        ))
        .expect("from target")
    });
    let raw = spec
        .as_object()
        .ok_or_else(|| spec_invalid("chart must be an object"))?;
    check_spec(raw)?;
    let source = super::engine::js_trim(from);
    if !FROM_TARGET.is_match(source) {
        return Err(DataError::new(
            "invalid_input",
            "from must be a table name or a parenthesised subquery",
        ));
    }
    let spec = Spec {
        raw,
        sort: raw.get("sort").and_then(Value::as_str),
    };
    let x = resolve("x", raw.get("x").unwrap_or(&Value::Null), columns)?;
    let optional = |role: &str| -> Result<Option<Resolved>, DataError> {
        raw.get(role)
            .map(|value| resolve(role, value, columns))
            .transpose()
    };
    let y = optional("y")?;
    let color = optional("color")?;
    let size = optional("size")?;
    let ty = spec.ty();
    if size.is_some() && ty != "scatter" {
        return Err(spec_invalid(&format!(
            "size applies to scatter only, not {ty}"
        )));
    }
    if ty == "pie" && color.is_some() {
        return Err(
            spec_invalid("pie takes x (slices) and y (size) only; drop color")
                .with_hint("For a series per colour use bar"),
        );
    }
    let plan = match ty {
        "pie" => plan_pie(&spec, &x, y.as_ref())?,
        "scatter" => plan_scatter(&x, y.as_ref(), color.as_ref(), size.as_ref())?,
        "heatmap" => plan_heatmap(&spec, &x, y.as_ref(), color.as_ref())?,
        _ => plan_cartesian(&spec, &x, y.as_ref(), color.as_ref())?,
    };
    let mut ctes = vec![format!("src AS (SELECT * FROM {source})")];
    ctes.extend(
        plan.ctes
            .iter()
            .map(|cte| format!("{} AS ({})", cte.name, cte.body)),
    );
    let sql = format!(
        "WITH {}\n{}\nLIMIT {CHART_SQL_LIMIT}",
        ctes.join(",\n"),
        plan.body
    );
    let mut reduction = Map::new();
    reduction.insert("method".into(), json!(plan.reduction.0));
    reduction.insert("note".into(), json!(plan.reduction.1));
    Ok(Compiled {
        sql,
        vega_lite: plan.vega_lite,
        reduction,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn column_types_fall_into_the_four_classes() {
        assert_eq!(column_class("DECIMAL(10,2)"), ColumnClass::Numeric);
        assert_eq!(
            column_class("TIMESTAMP WITH TIME ZONE"),
            ColumnClass::Temporal
        );
        assert_eq!(column_class("INTEGER[]"), ColumnClass::Categorical);
        assert_eq!(column_class("BOOLEAN"), ColumnClass::Boolean);
        assert_eq!(column_class("INTERVAL"), ColumnClass::Categorical);
    }

    #[test]
    fn whole_numbers_get_thousands_separators() {
        assert_eq!(thousands(7), "7");
        assert_eq!(thousands(10_000), "10,000");
        assert_eq!(thousands(1_234_567), "1,234,567");
    }
}
