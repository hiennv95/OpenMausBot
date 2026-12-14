use super::{
    DecisionReads, Journal, PAGE_BYTES, SCAN_BYTES, Selection,
    csv::{self, Range},
    decision_response, error, journal_rows, positive_limit, retention,
};
use axum::{
    Extension,
    extract::State,
    http::{HeaderMap, StatusCode, Uri},
    response::Response,
};
use omb_backend::template_privacy::redact_credentials;
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};
use std::{fs::File, io};

const CATEGORY_ERROR: &str = "what must be all, approvals, decisions, config, people, session, webhook, mcp, engine, bot, budget or visibility";
const DATE_ERROR: &str =
    "from and to must be dates (YYYY-MM-DD), from no later than to, at most a year apart";

pub(super) async fn activity(
    State(reads): State<DecisionReads>,
    headers: HeaderMap,
    companion: Option<Extension<super::super::CompanionRead>>,
    uri: Uri,
) -> Response {
    if let Err(refusal) = reads.authorize(&headers, companion) {
        return crate::protocol::refusal_response(refusal);
    }
    let param = |key: &str| {
        url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.into_owned())
    };
    let from = param("from");
    let to = param("to");
    let what = param("what");
    let who = param("who").unwrap_or_default();
    let who = String::from_utf16_lossy(&who.encode_utf16().take(200).collect::<Vec<_>>());
    let limit = param("limit")
        .as_deref()
        .and_then(positive_limit)
        .unwrap_or(500)
        .min(5_000);
    let export = uri.path() == "/api/admin-activity.csv";
    let Ok(permit) = reads.slots.try_acquire_owned() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "activity history is busy");
    };
    tokio::task::spawn_blocking(move || {
        let range = match Range::parse_with_lookback(from.as_deref(), to.as_deref(), Some(29)) {
            Ok(Some(range)) => range,
            Ok(None) => return error(StatusCode::BAD_REQUEST, DATE_ERROR),
            Err(_) => return unavailable(),
        };
        let Some(filter) = Filter::parse(what.as_deref()) else {
            return error(StatusCode::BAD_REQUEST, CATEGORY_ERROR);
        };
        let workspace = &reads.audit.workspace;
        let result = entries(workspace, &range, filter, &who, export).and_then(|entries| {
            if export {
                Ok((encode_csv(entries)?, Some(range.disposition("activity"))))
            } else {
                Ok((json_page(workspace, &range, entries, limit)?, None))
            }
        });
        match result {
            Ok((page, disposition)) => decision_response(page, disposition, permit),
            Err(_) => unavailable(),
        }
    })
    .await
    .unwrap_or_else(|_| unavailable())
}

fn unavailable() -> Response {
    error(
        StatusCode::SERVICE_UNAVAILABLE,
        "activity history could not be read within its limits",
    )
}

enum Filter<'a> {
    All,
    Approvals,
    Decisions,
    Category(&'a str),
}

impl<'a> Filter<'a> {
    fn parse(value: Option<&'a str>) -> Option<Self> {
        match value {
            None | Some("" | "all") => Some(Self::All),
            Some("approvals") => Some(Self::Approvals),
            Some("decisions") => Some(Self::Decisions),
            Some(
                category @ ("config" | "people" | "session" | "webhook" | "bot-api" | "mcp"
                | "engine" | "bot" | "budget" | "visibility"),
            ) => Some(Self::Category(category)),
            _ => None,
        }
    }
}

struct Entry {
    data: Value,
    changes: Option<Changes>,
}

struct Changes {
    before: String,
    after: String,
}

#[derive(Deserialize)]
struct RawChanges<'a> {
    #[serde(borrow)]
    before: Option<&'a RawValue>,
    #[serde(borrow)]
    after: Option<&'a RawValue>,
}

fn entries(
    workspace: &File,
    range: &Range,
    filter: Filter<'_>,
    who: &str,
    export: bool,
) -> io::Result<Vec<Entry>> {
    let mut scan = SCAN_BYTES;
    let mut entries = Vec::new();
    if !matches!(filter, Filter::Category(_)) {
        for bytes in journal_rows(
            workspace,
            Journal::Decisions,
            Selection::Range(range),
            &mut scan,
        )?
        .into_iter()
        .rev()
        {
            let mut row: Value = serde_json::from_slice(&bytes)?;
            if matches!(filter, Filter::Decisions) || row["source"] == "user" {
                redact(&mut row, false);
                entries.push(Entry {
                    data: approval(&row),
                    changes: None,
                });
            }
        }
    }
    if matches!(filter, Filter::All | Filter::Category(_)) {
        for bytes in journal_rows(
            workspace,
            Journal::Settings,
            Selection::Range(range),
            &mut scan,
        )?
        .into_iter()
        .rev()
        {
            let row: Value = serde_json::from_slice(&bytes)?;
            if matches!(filter, Filter::Category(category) if row["category"] != category) {
                continue;
            }
            let changes = if export {
                let raw: RawChanges<'_> = serde_json::from_slice(&bytes)?;
                let compact = |value: Option<&RawValue>| {
                    value.map_or_else(
                        || Ok(String::new()),
                        |value| range.compact_json(value.get()),
                    )
                };
                Some(Changes {
                    before: compact(raw.before)?,
                    after: compact(raw.after)?,
                })
            } else {
                None
            };
            entries.push(Entry {
                data: admin(&row),
                changes,
            });
        }
    }
    let who = who.trim().to_lowercase();
    if !who.is_empty() {
        entries.retain(|entry| {
            entry.data["who"]
                .as_str()
                .is_some_and(|label| label.to_lowercase().contains(&who))
        });
    }
    entries.sort_by(|a, b| b.data["at"].as_str().cmp(&a.data["at"].as_str()));
    Ok(entries)
}

fn json_page(
    workspace: &File,
    range: &Range,
    entries: Vec<Entry>,
    limit: usize,
) -> io::Result<Vec<u8>> {
    let total = entries.len();
    let entries: Vec<Value> = entries
        .into_iter()
        .take(limit)
        .map(|entry| entry.data)
        .collect();
    let (from, to) = range.bounds()?;
    let page = serde_json::to_vec(&json!({
        "entries": entries, "total": total, "from": from, "to": to,
        "recording": false, "retentionDays": retention::days(workspace),
    }))?;
    if page.len() > PAGE_BYTES {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    Ok(page)
}

fn encode_csv(entries: Vec<Entry>) -> io::Result<Vec<u8>> {
    let mut csv = String::from(
        "time,type,who,what,action,target,changed,before,after,bot,tool,summary,thread\n",
    );
    for Entry { data, changes } in entries {
        let text = |key: &str| data[key].as_str().unwrap_or_default();
        let base = [text("at"), text("type"), text("who"), text("what")];
        if let Some(Changes { before, after }) = changes {
            let target = ["name", "id", "kind"]
                .into_iter()
                .find_map(|field| data["target"][field].as_str())
                .unwrap_or_default();
            let changed = data["changed"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|value| value.as_str().unwrap_or_default())
                .collect::<Vec<_>>()
                .join(" ");
            csv::append_row(
                &mut csv,
                base.into_iter().chain([
                    text("action"),
                    target,
                    &changed,
                    &before,
                    &after,
                    "",
                    "",
                    "",
                    "",
                ]),
            )?;
        } else {
            csv::append_row(
                &mut csv,
                base.into_iter().chain([
                    text("source"),
                    "",
                    "",
                    "",
                    "",
                    text("bot"),
                    text("tool"),
                    text("summary"),
                    text("threadId"),
                ]),
            )?;
        }
    }
    Ok(csv.into_bytes())
}

fn actor_label(row: &Value) -> &str {
    match row["kind"].as_str() {
        Some("loopback") => "This computer",
        Some("worker") => "Local service",
        Some("cli") => "Command line",
        _ => row["email"]
            .as_str()
            .or_else(|| row["label"].as_str())
            .unwrap_or_default(),
    }
}

fn approval(row: &Value) -> Value {
    let mut entry = json!({
        "type": "approval", "at": row["at"], "who": actor_label(&row["actor"]),
        "what": row["decision"], "source": row["source"], "threadId": row["threadId"],
    });
    let text = |key: &str| row[key].as_str().filter(|text| !text.is_empty());
    if let Some(bot) = text("botName").or_else(|| text("botId")) {
        entry["bot"] = json!(bot);
    }
    for field in ["tool", "summary", "requestId"] {
        if let Some(value) = text(field) {
            entry[field] = json!(value);
        }
    }
    if text("summary").is_some() {
        for field in ["summaryCode", "summaryParams"] {
            if let Some(value) = row.get(field) {
                entry[field] = value.clone();
            }
        }
    }
    entry
}

fn admin(row: &Value) -> Value {
    let mut entry = json!({
        "type": "admin", "at": row["at"], "who": actor_label(&row["actor"]),
        "what": row["category"], "action": row["action"],
    });
    for field in ["target", "changed", "before", "after"] {
        if let Some(value) = row.get(field).filter(|value| !value.is_null()) {
            entry[field] = value.clone();
        }
    }
    entry
}

fn redact(value: &mut Value, secret: bool) {
    match value {
        Value::String(text) => {
            let masked = text
                .strip_prefix("«redacted ")
                .and_then(|value| value.strip_suffix(" chars»"))
                .is_some_and(|digits| {
                    !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
                });
            *text = if secret && !masked {
                format!("«redacted {} chars»", text.encode_utf16().count())
            } else {
                redact_credentials(text, &[])
            };
        }
        Value::Array(items) => {
            for item in items {
                if item["name"].as_str().is_some_and(secret_name)
                    && let Some(value) = item.get_mut("value").filter(|value| value.is_string())
                {
                    redact(value, true);
                }
                redact(item, false);
            }
        }
        Value::Object(object) => {
            for (key, value) in object {
                redact(value, secret_name(key));
            }
        }
        _ => (),
    }
}

fn secret_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [
        "token",
        "secret",
        "password",
        "passwd",
        "apikey",
        "api_key",
        "authorization",
    ]
    .iter()
    .any(|part| name.contains(part))
        || matches!(name.rsplit(['_', '.', '-']).next(), Some("key" | "keys"))
        || matches!(name.as_str(), "omb_gate_upstream" | "omb_remote_mcp_server")
        || name.starts_with("omb_remote_mcp_config_")
}
