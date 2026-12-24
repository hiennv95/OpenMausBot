use super::Workspace;
use crate::desktop::Desktop;
use axum::Json;
use axum::Router;
use axum::body::to_bytes;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use omb_backend::launch_timings::{
    LAUNCH_FILE, LaunchContext, LaunchTimings, SETTLE_MS, booted_at,
};
use omb_backend::perf_diagnostics::{
    BOT_FOOTPRINT_PATH, LAUNCH_BODY_MAX, LAUNCH_PATH, LaunchAnswer, MEMORY_PRESSURE_PATH,
    PerfDiagnosticsDeps, STORAGE_MEASURE_PATH, STORAGE_PATH, perf_diagnostics_route,
};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;

#[derive(Clone)]
struct Diagnostics {
    desktop: Arc<Desktop>,
    launches: Arc<LaunchTimings>,
}

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// Every bot's footprint before the first sample, as pinned Node reports it; this server never samples.
fn unsampled() -> Value {
    json!({
        "at": null, "bots": 0, "shown": [],
        "shared": { "procs": 0, "threads": 0, "rssMB": 0, "cpuS": 0, "cpuPct": 0, "engines": 0, "browsers": 0 },
        "cap": { "mb": null, "mode": null, "rung": "none", "offered": [], "stops": 0, "flagged": 0, "events": [] },
    })
}

pub(super) fn router(
    desktop: Arc<Desktop>,
    data_dir: &Path,
    workspace: Option<Arc<Workspace>>,
) -> Router {
    let counts = move || {
        let Some(workspace) = &workspace else {
            return (0, 0);
        };
        let state = workspace.state.lock().expect("workspace lock");
        let bots = state
            .snapshot
            .get("bots")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let threads = bots
            .iter()
            .map(|bot| bot["tasks"].as_array().map_or(0, Vec::len) as i64)
            .sum();
        (bots.len() as i64, threads)
    };
    let launches = Arc::new(LaunchTimings::open(
        data_dir.join(LAUNCH_FILE),
        std::env::var("OMB_DESKTOP_LAUNCH_ID").ok(),
        LaunchContext {
            now: Box::new(now_ms),
            booted_at: Box::new(|| booted_at(now_ms())),
            counts: Box::new(counts),
        },
    ));
    Router::new()
        .route(BOT_FOOTPRINT_PATH, get(answer))
        .route(STORAGE_PATH, get(answer))
        .route(MEMORY_PRESSURE_PATH, get(answer))
        .route(STORAGE_MEASURE_PATH, post(answer))
        .route(LAUNCH_PATH, post(answer))
        .with_state(Diagnostics { desktop, launches })
}

async fn answer(State(diagnostics): State<Diagnostics>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let allowed = if parts.method == Method::GET {
        diagnostics
            .desktop
            .authorize_read(&parts.headers)
            .map(|_| ())
    } else {
        diagnostics.desktop.authorize_write(&parts.headers)
    };
    if let Err(refusal) = allowed {
        return crate::protocol::refusal_response(refusal);
    }
    let path = parts.uri.path().to_owned();
    let mut deps = PerfDiagnosticsDeps {
        bots: Some(unsampled()),
        ..PerfDiagnosticsDeps::default()
    };
    if path == LAUNCH_PATH {
        let raw = match to_bytes(body, LAUNCH_BODY_MAX).await {
            Ok(bytes) => {
                omb_backend::json_input::from_slice::<Value>(&bytes).unwrap_or(Value::Null)
            }
            Err(_) => Value::Null,
        };
        let noted = diagnostics.launches.note(&raw);
        if noted.settle {
            let launches = diagnostics.launches.clone();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(SETTLE_MS)).await;
                launches.flush();
            });
        }
        deps.launch_answer = Some(LaunchAnswer {
            ok: noted.ok,
            complete: noted.complete,
        });
    }
    let Some(answered) = perf_diagnostics_route(parts.method.as_str(), &path, &deps) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let status = StatusCode::from_u16(answered.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Json(answered.body),
    )
        .into_response()
}
