//! The Data tab's HTTP routes, from pinned Node's `server/data/routes.ts`. Card pictures, raw Vega-Lite charts and xlsx
//! exports answer `engine_unavailable` and change nothing.
//!
//! Security: these routes check no session. They must be mounted behind the workspace's own gate, and only an admin may
//! reach more than `GET /data`, `POST /data/page` and a card's image (`server/request-auth.ts`).

use super::engine::ReadRoot;
use std::sync::{Arc, LazyLock};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Query, Request, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use regex::Regex;
use serde_json::{Map, Value, json};

use super::cards::{
    CardInput, cancel_card, no_card, raw_spec_refused, remove_card, show_card, unsaved,
};
use super::explore::Page;
use super::export::{ExportInput, export_data};
use super::load::LoadScope;
use super::requests::{self, Shape, is_card_id};
use super::service::{Bot, Call, DataService, Lane, supervised};
use super::{DATA_RESULTS_SCHEMA, DataError, quote_identifier};

const MAX_BODY_BYTES: usize = 256_000;

type PanelScope = Box<dyn Fn(&str) -> Option<LoadScope> + Send + Sync>;

struct Routes {
    data: Arc<DataService>,
    bot_exists: Box<dyn Fn(&str) -> bool + Send + Sync>,
    panel_scope: Option<PanelScope>,
}

pub fn router(
    data: Arc<DataService>,
    bot_exists: impl Fn(&str) -> bool + Send + Sync + 'static,
) -> Router {
    routes(data, bot_exists, None)
}

pub fn router_with_panel_scope(
    data: Arc<DataService>,
    bot_exists: impl Fn(&str) -> bool + Send + Sync + 'static,
    panel_scope: impl Fn(&str) -> Option<LoadScope> + Send + Sync + 'static,
) -> Router {
    routes(data, bot_exists, Some(Box::new(panel_scope)))
}

fn routes(
    data: Arc<DataService>,
    bot_exists: impl Fn(&str) -> bool + Send + Sync + 'static,
    panel_scope: Option<PanelScope>,
) -> Router {
    Router::new()
        .route("/api/bots/{id}/data", any(answer))
        .route("/api/bots/{id}/data/{*rest}", any(answer))
        .with_state(Arc::new(Routes {
            data,
            bot_exists: Box::new(bot_exists),
            panel_scope,
        }))
}

/// `dataErrorStatus`.
fn status_of(code: &str) -> StatusCode {
    match code {
        "invalid_input" => StatusCode::BAD_REQUEST,
        "card_not_found" | "table_not_found" | "source_not_found" => StatusCode::NOT_FOUND,
        "write_refused" | "cancelled" => StatusCode::CONFLICT,
        "engine_unavailable" | "timeout" => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::UNPROCESSABLE_ENTITY,
    }
}

fn reply(status: StatusCode, body: &Value) -> Response {
    let headers = [
        (header::CONTENT_TYPE, "application/json"),
        (header::CACHE_CONTROL, "no-store"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ];
    (status, headers, body.to_string()).into_response()
}

fn invalid(message: &str) -> DataError {
    DataError::new("invalid_input", message)
}

fn not_ported(what: &str) -> DataError {
    DataError::new(
        "engine_unavailable",
        &format!("{what} not been ported to the Rust backend, so nothing was run or changed."),
    )
}

async fn answer(State(routes): State<Arc<Routes>>, request: Request) -> Response {
    static ROUTE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^/api/bots/([0-9A-Za-z_-]+)/data(?:/(.+))?$").expect("Data route")
    });
    let path = request.uri().path().to_owned();
    let Some(matched) = ROUTE.captures(&path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let bot_id = &matched[1];
    let outcome = if (routes.bot_exists)(bot_id) {
        let rest = matched.get(2).map_or("", |rest| rest.as_str());
        handle(routes, bot_id, rest, request).await
    } else {
        Err(DataError::new("source_not_found", "no such bot"))
    };
    match outcome {
        Ok(body) => reply(StatusCode::OK, &body),
        Err(error) => reply(status_of(&error.code), &json!({"error": error.to_value()})),
    }
}

async fn read(body: Body, shape: &Shape) -> Result<Map<String, Value>, DataError> {
    let bytes = to_bytes(body, MAX_BODY_BYTES)
        .await
        .map_err(|_| invalid("body too large"))?;
    let parsed: Value = if bytes.is_empty() {
        json!({})
    } else {
        crate::json_input::from_slice(&bytes).map_err(|_| invalid("invalid JSON body"))?
    };
    match (requests::problem(shape, &parsed), parsed) {
        (None, Value::Object(fields)) => Ok(fields),
        (problem, _) => Err(invalid(&problem.unwrap_or_default())),
    }
}

fn string(input: &Map<String, Value>, key: &str) -> Option<String> {
    input.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn whole(input: &Map<String, Value>, key: &str) -> u64 {
    input
        .get(key)
        .and_then(Value::as_f64)
        .map_or(0, |number| number as u64)
}

/// `decodeURIComponent`; `None` when it would throw.
fn decode(segment: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(segment.len());
    let mut rest = segment.as_bytes();
    while let Some((&byte, after)) = rest.split_first() {
        rest = after;
        if byte != b'%' {
            bytes.push(byte);
            continue;
        }
        let digits = rest.get(..2)?;
        if !digits.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        bytes.push(u8::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()?);
        rest = &rest[2..];
    }
    String::from_utf8(bytes).ok()
}

/// One request's work on one bot, off the async threads and cancelled when the client goes away.
struct Work {
    bot: Arc<Bot>,
    roots: Vec<ReadRoot>,
}

impl Work {
    async fn run(
        self,
        job: impl FnOnce(&Bot, &[ReadRoot], &Arc<Call>) -> Result<Value, DataError> + Send + 'static,
    ) -> Result<Value, DataError> {
        supervised(Arc::new(|| true), move |call| {
            job(&self.bot, &self.roots, call)
        })
        .await
        .unwrap_or_else(|error| Err(DataError::new("engine_unavailable", &error)))
    }
}

async fn handle(
    routes: Arc<Routes>,
    bot_id: &str,
    rest: &str,
    request: Request,
) -> Result<Value, DataError> {
    let data = &routes.data;
    let roots = data
        .scope(bot_id)
        .as_ref()
        .map(LoadScope::read_roots)
        .unwrap_or_default();
    let bot = data.bot(bot_id);
    let work = Work { bot, roots };
    let method = request.method().as_str().to_owned();
    let path = request.uri().path().to_owned();
    let query: Vec<(String, String)> =
        Query::try_from_uri(request.uri()).map_or_else(|_| Vec::new(), |Query(pairs)| pairs);
    let asked = |key: &str| {
        query
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.clone())
    };
    let segments: Vec<&str> = rest.split('/').collect();
    let second = segments.get(1).copied().unwrap_or_default();
    let third = segments.get(2).copied().unwrap_or_default();
    let body = request.into_body();
    match (method.as_str(), rest) {
        ("GET", "") => return work.run(overview).await,
        ("POST", "page") => {
            let input = read(body, &requests::PAGE).await?;
            return work
                .run(move |bot, roots, call| page(bot, roots, call, &input))
                .await;
        }
        ("POST", "run") => {
            let input = read(body, &requests::RUN).await?;
            let bot_id = bot_id.to_owned();
            return work
                .run(move |bot, roots, call| {
                    let scope = routes.panel_scope.as_ref().and_then(|scope| scope(&bot_id));
                    let files = scope.as_ref().map(|scope| {
                        scope
                            .roots
                            .iter()
                            .cloned()
                            .map(ReadRoot::File)
                            .collect::<Vec<_>>()
                    });
                    let admitted = if routes.panel_scope.is_some() {
                        files.as_deref().unwrap_or_default()
                    } else {
                        roots
                    };
                    run(bot, admitted, scope.as_ref(), call, &input)
                })
                .await;
        }
        ("POST", "cancel") => {
            let input = read(body, &requests::CANCEL).await?;
            let id = string(&input, "cardId").unwrap_or_default();
            return work
                .run(move |bot, _, _| Ok(json!({"card": cancel_card(bot, &id)?})))
                .await;
        }
        ("POST", "export") => {
            let input = read(body, &requests::EXPORT).await?;
            let input = ExportInput {
                id: string(&input, "cardId"),
                table: string(&input, "table"),
                sql: None,
                format: string(&input, "format").unwrap_or_default(),
                path: None,
            };
            let export_roots = data.export_roots(bot_id);
            return work
                .run(move |bot, roots, call| {
                    export_data(bot, roots, &export_roots, call, Lane::Panel, &input)
                })
                .await;
        }
        _ => {}
    }
    if segments[0] == "cards" && is_card_id(second) {
        let id = second.to_owned();
        let known = {
            let id = id.clone();
            let bot = work.bot.clone();
            Work {
                bot,
                roots: Vec::new(),
            }
            .run(move |bot, _, _| {
                bot.with_sheet(|sheet| sheet.card(&id).cloned())
                    .ok_or_else(|| no_card(&id))
            })
            .await?
        };
        match (method.as_str(), third) {
            ("PATCH", "") => {
                let patch = read(body, &requests::PATCH).await?;
                return work
                    .run(move |bot, _, _| {
                        let card = bot
                            .with_sheet(|sheet| sheet.update_card(&id, patch, &[]))
                            .map_err(unsaved)?;
                        Ok(json!({"card": card.ok_or_else(|| no_card(&id))?}))
                    })
                    .await;
            }
            ("DELETE", "") => {
                return work
                    .run(move |bot, roots, _| {
                        remove_card(bot, roots, &id)?;
                        Ok(json!({"ok": true}))
                    })
                    .await;
            }
            ("GET", "image")
                if known["kind"] == "chart"
                    && known.get("vegaLite").is_some()
                    && known.get("result").is_some() =>
            {
                return Err(not_ported("Chart pictures have"));
            }
            ("GET", "image") => {
                return Err(
                    invalid(&format!("{id} is not a rendered chart card.")).with_hint(
                        "png and svg export a chart card; export data as csv, parquet or xlsx.",
                    ),
                );
            }
            _ => {}
        }
    }
    if segments[0] == "tables" && !second.is_empty() && method == "GET" {
        let table =
            decode(second).ok_or_else(|| invalid("That table name is not valid percent-encoding."));
        if third == "stats" {
            let table = table?;
            return work
                .run(move |bot, roots, call| {
                    bot.with_db(Lane::Panel, roots, call, |database| {
                        database.stats(&table, &call.watch)
                    })
                })
                .await;
        }
        if third == "histogram" {
            let column = asked("column")
                .filter(|column| !column.is_empty())
                .ok_or_else(|| invalid("column is required."))?;
            let table = table?;
            let bins = asked("bins")
                .and_then(|bins| bins.trim().parse::<f64>().ok())
                .filter(|bins| bins.fract() == 0.0 && (2.0..=200.0).contains(bins))
                .map(|bins| bins as usize);
            return work
                .run(move |bot, roots, call| {
                    bot.with_db(Lane::Panel, roots, call, |database| {
                        database.histogram(&table, &column, bins, &call.watch)
                    })
                })
                .await;
        }
    }
    Err(invalid(&format!("No {method} {path} route.")))
}

fn overview(bot: &Bot, roots: &[ReadRoot], call: &Arc<Call>) -> Result<Value, DataError> {
    let sheet = bot.with_sheet(|sheet| sheet.view());
    let tables = bot.with_db(Lane::Panel, roots, call, |database| {
        let columns = database.table_columns()?;
        let tables = database.list_tables()?;
        Ok(tables
            .into_iter()
            .map(|(name, sql_name, row_count)| {
                let columns = columns.iter().find(|(table, _)| *table == name);
                json!({
                    "columns": super::tools::columns_value(columns.map_or(&[], |(_, columns)| columns)),
                    "name": name, "sqlName": sql_name, "rowCount": row_count,
                })
            })
            .collect::<Vec<_>>())
    })?;
    Ok(json!({"sheet": sheet, "tables": tables}))
}

fn page(
    bot: &Bot,
    roots: &[ReadRoot],
    call: &Arc<Call>,
    input: &Map<String, Value>,
) -> Result<Value, DataError> {
    let target = match (string(input, "table"), string(input, "cardId")) {
        (Some(table), None) => table,
        (None, Some(id)) => {
            let card = bot
                .with_sheet(|sheet| sheet.card(&id).cloned())
                .ok_or_else(|| no_card(&id))?;
            match card["result"].as_str() {
                Some(result) => format!("{DATA_RESULTS_SCHEMA}.{}", quote_identifier(result)),
                None => {
                    let why = card["error"]["message"]
                        .as_str()
                        .map_or_else(|| ".".to_owned(), |message| format!(": {message}"));
                    return Err(invalid(&format!("{id} has no result to page{why}")));
                }
            }
        }
        _ => return Err(invalid("Give exactly one of table or cardId.")),
    };
    let page = Page {
        offset: whole(input, "offset"),
        limit: whole(input, "limit"),
        sort: input.get("sort").map(|sort| {
            (
                sort["column"].as_str().unwrap_or_default().to_owned(),
                sort["direction"] == "desc",
            )
        }),
        filter: string(input, "filter"),
        filter_column: string(input, "filterColumn"),
    };
    bot.with_db(Lane::Panel, roots, call, |database| {
        database.page(&target, &page, &call.watch)
    })
}

fn run(
    bot: &Bot,
    roots: &[ReadRoot],
    scope: Option<&LoadScope>,
    call: &Arc<Call>,
    input: &Map<String, Value>,
) -> Result<Value, DataError> {
    let id = string(input, "cardId");
    let existing = id
        .as_ref()
        .and_then(|id| bot.with_sheet(|sheet| sheet.card(id).cloned()))
        .unwrap_or_default();
    let stored = |key: &str| existing.get(key).filter(|value| !value.is_null()).cloned();
    let chart = input.get("chart").cloned().or_else(|| {
        (!input.contains_key("vegaLite"))
            .then(|| stored("chart"))
            .flatten()
    });
    let vega_lite = input
        .get("vegaLite")
        .cloned()
        .or_else(|| chart.is_none().then(|| stored("vegaLite")).flatten());
    if chart.is_none() && vega_lite.is_some() {
        return Err(raw_spec_refused());
    }
    let kind = if chart.is_some() || vega_lite.is_some() {
        "chart"
    } else {
        "table"
    };
    let input = CardInput {
        id,
        title: string(input, "title"),
        sql: string(input, "sql"),
        table: None,
        kind: Some(kind.to_owned()),
        chart,
        vega_lite,
        limit: None,
        live: input.get("live") == Some(&Value::Bool(true)),
        by: "person",
        lane: Lane::Panel,
    };
    show_card(bot, roots, scope, call, input)
}
