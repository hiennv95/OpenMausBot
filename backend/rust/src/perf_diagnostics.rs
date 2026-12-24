use serde_json::{Value, json};

pub const PERF_DIAGNOSTICS_PATH: &str = "/api/diagnostics/performance";
pub const BOT_FOOTPRINT_PATH: &str = "/api/diagnostics/bots";
pub const STORAGE_PATH: &str = "/api/diagnostics/storage";
pub const STORAGE_MEASURE_PATH: &str = "/api/diagnostics/storage/measure";
pub const LAUNCH_PATH: &str = "/api/diagnostics/launch";
pub const MEMORY_PRESSURE_PATH: &str = "/api/diagnostics/memory-pressure";
pub const LAUNCH_BODY_MAX: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LaunchAnswer {
    pub ok: bool,
    pub complete: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MeasureAnswer {
    pub started: bool,
    pub running: bool,
    pub in_s: u64,
}

/// Resolved dependency values for one request. `None` mirrors a missing Node
/// dependency or one returning `null`; the route invents no perf data itself.
#[derive(Clone, Debug, Default)]
pub struct PerfDiagnosticsDeps {
    pub text: String,
    pub bots: Option<Value>,
    pub storage: Option<Value>,
    /// Outer `None`: no `storageNow` dependency. Inner `None`: it read `null`.
    pub storage_now: Option<Option<Value>>,
    pub storage_measure_in_s: Option<u64>,
    pub server_id: Option<String>,
    pub measure_answer: Option<MeasureAnswer>,
    pub launch_answer: Option<LaunchAnswer>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PerfDiagnosticsResponse {
    pub status: u16,
    pub body: Value,
    pub no_store: bool,
}

fn answered(status: u16, body: Value) -> Option<PerfDiagnosticsResponse> {
    Some(PerfDiagnosticsResponse {
        status,
        body,
        no_store: true,
    })
}

pub fn storage_body(deps: &PerfDiagnosticsDeps) -> Value {
    let Some(storage) = &deps.storage else {
        return json!({ "storage": null });
    };
    let Some(now) = &deps.storage_now else {
        return json!({ "storage": storage });
    };
    let mut body = json!({
        "storage": storage,
        "now": now,
        "measureInS": deps.storage_measure_in_s,
    });
    if let Some(server) = &deps.server_id {
        body["server"] = json!(server);
    }
    body
}

/// `None` is the Node route table's `PASS`.
pub fn perf_diagnostics_route(
    method: &str,
    path: &str,
    deps: &PerfDiagnosticsDeps,
) -> Option<PerfDiagnosticsResponse> {
    if method == "POST" && path == STORAGE_MEASURE_PATH {
        return match &deps.measure_answer {
            Some(answer) => answered(
                200,
                json!({ "started": answer.started, "running": answer.running, "inS": answer.in_s }),
            ),
            None => answered(404, json!({ "started": false, "running": false, "inS": 0 })),
        };
    }
    if method == "POST" && path == LAUNCH_PATH {
        return match &deps.launch_answer {
            Some(answer) => answered(200, json!({ "ok": answer.ok, "complete": answer.complete })),
            None => answered(404, json!({ "ok": false, "complete": false })),
        };
    }
    if method != "GET"
        || (path != PERF_DIAGNOSTICS_PATH
            && path != BOT_FOOTPRINT_PATH
            && path != STORAGE_PATH
            && path != MEMORY_PRESSURE_PATH)
    {
        return None;
    }
    if path == MEMORY_PRESSURE_PATH {
        return answered(200, json!({ "turns": null, "pressure": null }));
    }
    if path == BOT_FOOTPRINT_PATH {
        return answered(
            200,
            json!({ "bots": deps.bots.clone().unwrap_or(Value::Null) }),
        );
    }
    if path == STORAGE_PATH {
        return answered(200, storage_body(deps));
    }
    answered(200, json!({ "text": deps.text }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_deps() -> PerfDiagnosticsDeps {
        PerfDiagnosticsDeps {
            text: "## Performance\nLast hour: 0 turns".to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn performance_answers_text_and_passes_every_other_request() {
        let deps = base_deps();
        assert_eq!(
            perf_diagnostics_route("GET", "/api/limit-resets", &deps),
            None
        );
        assert_eq!(
            perf_diagnostics_route("POST", PERF_DIAGNOSTICS_PATH, &deps),
            None
        );
        let response = perf_diagnostics_route("GET", PERF_DIAGNOSTICS_PATH, &deps).unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(
            response.body,
            json!({ "text": "## Performance\nLast hour: 0 turns" })
        );
        assert!(response.no_store);
    }

    #[test]
    fn bots_answers_report_or_null_and_passes_post() {
        let report = json!({ "at": 1_800_000_000_000_i64, "bots": 0, "shown": [] });
        let mut deps = base_deps();
        deps.bots = Some(report.clone());
        assert_eq!(
            perf_diagnostics_route("POST", BOT_FOOTPRINT_PATH, &deps),
            None
        );
        let response = perf_diagnostics_route("GET", BOT_FOOTPRINT_PATH, &deps).unwrap();
        assert_eq!(
            (response.status, response.body),
            (200, json!({ "bots": report }))
        );
        assert!(response.no_store);

        let response = perf_diagnostics_route("GET", BOT_FOOTPRINT_PATH, &base_deps()).unwrap();
        assert_eq!(response.body, json!({ "bots": null }));
    }

    #[test]
    fn storage_answers_report_or_null_without_now_dependency() {
        let report = json!({ "v": 1, "at": 1_800_000_000_000_i64, "running": false });
        let mut deps = base_deps();
        deps.storage = Some(report.clone());
        let response = perf_diagnostics_route("GET", STORAGE_PATH, &deps).unwrap();
        assert_eq!(
            (response.status, response.body),
            (200, json!({ "storage": report }))
        );

        let response = perf_diagnostics_route("GET", STORAGE_PATH, &base_deps()).unwrap();
        assert_eq!(response.body, json!({ "storage": null }));
    }

    #[test]
    fn storage_carries_now_measure_and_server_only_beside_a_report() {
        let report = json!({ "v": 1, "at": 1_800_000_000_000_i64, "running": false });
        let volume = json!({ "totalBytes": 100, "freeBytes": 10, "usedBytes": 90 });
        let mut deps = base_deps();
        deps.storage = Some(report.clone());
        deps.storage_now = Some(Some(volume.clone()));
        deps.storage_measure_in_s = Some(0);
        let response = perf_diagnostics_route("GET", STORAGE_PATH, &deps).unwrap();
        assert_eq!(
            response.body,
            json!({ "storage": report, "now": volume, "measureInS": 0 })
        );

        deps.storage = None;
        let response = perf_diagnostics_route("GET", STORAGE_PATH, &deps).unwrap();
        assert_eq!(response.body, json!({ "storage": null }));

        deps.storage = Some(report.clone());
        deps.storage_now = Some(None);
        deps.server_id = Some("env-a".to_string());
        let response = perf_diagnostics_route("GET", STORAGE_PATH, &deps).unwrap();
        assert_eq!(
            response.body,
            json!({ "storage": report, "now": null, "measureInS": 0, "server": "env-a" })
        );
    }

    #[test]
    fn storage_measure_posts_answer_or_404_fallback() {
        let mut deps = base_deps();
        deps.measure_answer = Some(MeasureAnswer {
            started: true,
            running: true,
            in_s: 600,
        });
        let response = perf_diagnostics_route("POST", STORAGE_MEASURE_PATH, &deps).unwrap();
        assert_eq!(
            (response.status, response.body),
            (200, json!({ "started": true, "running": true, "inS": 600 }))
        );
        assert!(response.no_store);

        let response = perf_diagnostics_route("POST", STORAGE_MEASURE_PATH, &base_deps()).unwrap();
        assert_eq!(
            (response.status, response.body),
            (404, json!({ "started": false, "running": false, "inS": 0 }))
        );
    }

    #[test]
    fn launch_posts_answer_or_404_and_passes_get() {
        let mut deps = base_deps();
        deps.launch_answer = Some(LaunchAnswer {
            ok: true,
            complete: false,
        });
        let response = perf_diagnostics_route("POST", LAUNCH_PATH, &deps).unwrap();
        assert_eq!(
            (response.status, response.body),
            (200, json!({ "ok": true, "complete": false }))
        );

        deps.launch_answer = Some(LaunchAnswer {
            ok: true,
            complete: true,
        });
        let response = perf_diagnostics_route("POST", LAUNCH_PATH, &deps).unwrap();
        assert_eq!(response.body, json!({ "ok": true, "complete": true }));

        let response = perf_diagnostics_route("POST", LAUNCH_PATH, &base_deps()).unwrap();
        assert_eq!(
            (response.status, response.body),
            (404, json!({ "ok": false, "complete": false }))
        );
        assert_eq!(perf_diagnostics_route("GET", LAUNCH_PATH, &deps), None);
        assert_eq!(LAUNCH_BODY_MAX, 16_384);
    }
}
