use super::{CompanionRead, folder, now_ms, provider_settings, workspace_grant};
use crate::desktop::Desktop;
use axum::extract::{Extension, RawQuery, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::{Json, Router};
use omb_backend::engine::provider_fleet::{ProviderFleet, provider_fleet};
use omb_backend::workspace_lease::WorkspaceLease;
use serde::Deserialize;
use serde::de::{MapAccess, Visitor};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::Mutex;

const MAX_HOLDS_BYTES: usize = 1024 * 1024;
const POLL_MS: u64 = 5 * 60_000;
const RECHECK_MS: u64 = 30_000;

#[derive(Clone)]
struct LimitResets {
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
    checked_at: Arc<AtomicU64>,
}

pub(super) fn router(desktop: Arc<Desktop>, lease: Arc<Mutex<WorkspaceLease>>) -> Router {
    Router::new()
        .route("/api/limit-resets", any(get_report))
        .with_state(LimitResets {
            desktop,
            lease,
            checked_at: Arc::new(AtomicU64::new(0)),
        })
}

async fn get_report(
    State(state): State<LimitResets>,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    method: Method,
    RawQuery(query): RawQuery,
) -> Response {
    let grant = match workspace_grant(&state.desktop, &headers, true, companion) {
        Ok(grant) => grant,
        Err(refusal) => return *refusal,
    };
    if method != Method::GET {
        return grant.response(
            (
                StatusCode::NOT_FOUND,
                Json(json!({"error": format!("no route: {method} /api/limit-resets")})),
            )
                .into_response(),
        );
    }
    let recheck = url::form_urlencoded::parse(query.as_deref().unwrap_or("").as_bytes())
        .find(|(key, _)| key == "refresh")
        .is_some_and(|(_, value)| value == "1");
    let report = {
        let lease = state.lease.lock().await;
        lease
            .ensure_current()
            .and_then(|()| lease.open_root())
            .and_then(|root| load_report(&root, now_ms()?, &state.checked_at, recheck))
    };
    let response = match report {
        Ok(report) => ([(header::CACHE_CONTROL, "no-store")], Json(report)).into_response(),
        Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({"error": "Limit resets could not be read"})),
        )
            .into_response(),
    };
    grant.response(response)
}

fn load_report(root: &File, now: u64, checked_at: &AtomicU64, recheck: bool) -> io::Result<Value> {
    let bytes = match folder::read(root, "limit-holds.json", MAX_HOLDS_BYTES) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error),
    };
    let fleet = provider_fleet(&provider_settings::read_config(root)?)?;
    let holds = serde_json::from_slice(&bytes).unwrap_or_default();
    Ok(report(holds, &fleet, now, checked_at, recheck))
}

fn report(
    holds: SavedHolds,
    fleet: &ProviderFleet,
    now: u64,
    checked_at: &AtomicU64,
    recheck: bool,
) -> Value {
    let accounts: HashMap<_, _> = fleet
        .instances
        .iter()
        .filter_map(|instance| {
            let (driver, product) = match instance.driver.as_str() {
                "claudeAgent" => ("claude", "Claude"),
                "codex" => ("codex", "Codex"),
                "opencodeGo" => ("opencode", "OpenCode"),
                _ => return None,
            };
            let name = instance
                .saved_display_name()
                .map(omb_backend::js_data::trim)
                .filter(|name| !name.is_empty())
                .unwrap_or(if instance.id == "chatgpt" && driver == "codex" {
                    "ChatGPT plan"
                } else {
                    product
                });
            Some((instance.id.as_str(), (driver, name)))
        })
        .collect();
    let engines: Vec<_> = holds
        .0
        .into_iter()
        .filter_map(|(engine, hold)| {
            let until = hold.get("until")?.as_number()?;
            if until.as_f64()? <= now as f64 {
                return None;
            }
            let guessed = hold.get("guessed") == Some(&Value::Bool(true));
            let (driver, name) = accounts
                .get(engine.as_str())
                .copied()
                .unwrap_or(("claude", &engine));
            Some(json!({
                "engine": engine, "name": name, "driver": driver, "window": null,
                "usedPercent": 100, "resetsAt": if guessed { Value::Null } else { json!(until) },
                "blocked": true, "held": true,
            }))
        })
        .collect();
    let checked_at = if accounts.is_empty() {
        let last = checked_at.load(Ordering::Relaxed);
        let max_age = if recheck { RECHECK_MS } else { POLL_MS };
        if last == 0 || now.saturating_sub(last) >= max_age {
            checked_at.store(now, Ordering::Relaxed);
            now
        } else {
            last
        }
    } else {
        0
    };
    json!({ "checkedAt": checked_at, "engines": engines })
}

#[derive(Default)]
struct SavedHolds(Vec<(String, Value)>);

impl<'de> Deserialize<'de> for SavedHolds {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Holds;

        impl<'de> Visitor<'de> for Holds {
            type Value = SavedHolds;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a saved limit hold map")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut entries: A) -> Result<Self::Value, A::Error> {
                let mut holds = HashMap::new();
                while let Some((engine, hold)) = entries.next_entry::<String, Value>()? {
                    let position = holds.len();
                    holds.entry(engine).or_insert((position, Value::Null)).1 = hold;
                }
                let mut ordered: Vec<_> = holds.into_iter().collect();
                // JavaScript Object.entries puts canonical array indices first.
                ordered.sort_unstable_by_key(|(engine, (position, _))| {
                    let index = engine
                        .parse::<u32>()
                        .ok()
                        .filter(|index| index.to_string() == *engine)
                        .unwrap_or(u32::MAX);
                    (index, *position)
                });
                Ok(SavedHolds(
                    ordered
                        .into_iter()
                        .map(|(engine, (_, hold))| (engine, hold))
                        .collect(),
                ))
            }
        }

        deserializer.deserialize_map(Holds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_account_checks_cache_and_refresh_at_the_pinned_intervals() {
        let fleet = provider_fleet(br#"{"instances":{"custom":{"driver":"grok"}}}"#).unwrap();
        let checked_at = AtomicU64::new(0);
        let first = 1_000;
        let read = |now, recheck| report(SavedHolds::default(), &fleet, now, &checked_at, recheck);
        assert_eq!(
            read(first, false),
            json!({"checkedAt": first, "engines": []})
        );
        assert_eq!(read(first + RECHECK_MS - 1, true)["checkedAt"], first);
        let checked_again = first + RECHECK_MS;
        assert_eq!(read(checked_again, true)["checkedAt"], checked_again);
        assert_eq!(
            read(checked_again + POLL_MS - 1, false)["checkedAt"],
            checked_again
        );
        assert_eq!(
            read(checked_again + POLL_MS, false)["checkedAt"],
            checked_again + POLL_MS
        );
    }
}
