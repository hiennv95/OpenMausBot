use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub const CACHES_PATH: &str = "/api/caches";
pub const CACHES_CLEAR_PATH: &str = "/api/caches/clear";
pub const CACHE_SWEEP_STATE: &str = "cache-sweep.json";
pub const CACHE_SWEEP_SWITCH: &str = "OMB_CACHE_SWEEP";
pub const TOOL_CAP_ENV: &str = "OMB_CACHE_CAP_TOOLS";
pub const APP_CAP_ENV: &str = "OMB_CACHE_CAP_APP";
pub const CACHE_SWEEP_OFF_MESSAGE: &str =
    "The cache cap is off on this server (OMB_CACHE_SWEEP), so nothing is deleted.";

pub const GIB: f64 = 1_073_741_824.0;
pub const CAP_MAX_BYTES: u64 = 10 * 1_073_741_824;
pub const CAP_SHARE: f64 = 0.15;
pub const EMERGENCY_FULL: f64 = 0.95;
pub const EMERGENCY_TARGET: f64 = 0.9;
pub const RECENT_MS: u64 = 30 * 60_000;
pub const SWEEP_EVERY_MS: u64 = 60 * 60_000;
pub const TICK_EVERY_MS: u64 = 5 * 60_000;
pub const EMERGENCY_BACKOFF_MS: u64 = 30 * 60_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CacheScope {
    Tools,
    App,
    All,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Cleared {
    pub count: u64,
    pub bytes: u64,
    pub entries: u64,
    pub at: Option<f64>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Emergency {
    pub count: u64,
    pub bytes: u64,
    pub at: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RootSummary {
    pub group: CacheScope,
    pub bytes: u64,
    pub cap: u64,
    pub removed: u64,
    pub freed: u64,
    pub too_big: Vec<String>,
    pub busy: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LastSweep {
    pub at: f64,
    pub roots: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheSweepState {
    pub cleared: Cleared,
    pub emergency: Emergency,
    pub last_sweep: Option<LastSweep>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClearResult {
    pub dry_run: bool,
    pub bytes: u64,
    pub entries: u64,
    pub files: u64,
    pub recent: u64,
    pub busy: u64,
    pub partial: u64,
    pub refused_roots: Vec<RefusedRoot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unsupported: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RefusedRoot {
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClearRequest {
    pub dry_run: bool,
    pub scope: CacheScope,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CachesDecision {
    /// Node `PASS`: the route is not there.
    Pass,
    GetReport,
    PostClear,
}

pub fn cloud_role_from(role: Option<&str>) -> bool {
    matches!(role, Some("home" | "team"))
}

pub fn cache_sweep_on(cloud_role: bool, switch: Option<&str>) -> bool {
    cloud_role
        && switch
            .map(|v| {
                matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "1" | "on" | "true" | "yes"
                )
            })
            .unwrap_or(false)
}

/// Standalone: `CLOUD_HOME` is null and `DESKTOP_MANAGED` is true, so
/// `cloud_role` is false and availability is always off, whatever
/// `OMB_CACHE_SWEEP` says. This is the explicit handler decision.
pub fn standalone_cache_sweep_on(_switch: Option<&str>) -> bool {
    cache_sweep_on(false, _switch)
}

pub fn standalone_available() -> bool {
    standalone_cache_sweep_on(None)
}

pub fn parse_size(raw: Option<&str>) -> Option<u64> {
    let text = raw?.trim();
    // Node: /^(\d+(?:\.\d+)?)\s*([KMGT]?)i?B?$/i
    let bytes_end = text
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(text.len());
    let (num_part, rest) = text.split_at(bytes_end);
    if num_part.is_empty()
        || num_part.matches('.').count() > 1
        || !num_part.chars().all(|c| c.is_ascii_digit() || c == '.')
    {
        return None;
    }
    let rest = rest.trim_start();
    let suffix_len = rest
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .map(|c| c.len_utf8())
        .sum::<usize>();
    let suffix = &rest[..suffix_len];
    if suffix_len != rest.len() {
        return None;
    }
    let suffix_up = suffix.to_ascii_uppercase();
    let unit = match suffix_up.as_str() {
        "" | "B" | "IB" | "I" => Some(""),
        "K" | "KI" | "KB" | "KIB" => Some("K"),
        "M" | "MI" | "MB" | "MIB" => Some("M"),
        "G" | "GI" | "GB" | "GIB" => Some("G"),
        "T" | "TI" | "TB" | "TIB" => Some("T"),
        _ => return None,
    }?;
    let power = ["", "K", "M", "G", "T"].iter().position(|&u| u == unit)?;
    let value: f64 = num_part.parse().ok()?;
    let bytes = (value * 1024f64.powi(power as i32)).floor();
    if bytes.is_finite() && bytes >= 0.0 {
        Some(bytes as u64)
    } else {
        None
    }
}

pub fn cap_bytes(volume_bytes: u64, override_: Option<&str>) -> u64 {
    if let Some(v) = parse_size(override_) {
        return v;
    }
    let share = (CAP_SHARE * volume_bytes as f64).floor() as u64;
    CAP_MAX_BYTES.min(share)
}

fn record(value: &Value) -> Map<String, Value> {
    match value {
        Value::Object(m) => m.clone(),
        _ => Map::new(),
    }
}

fn count(value: Option<&Value>) -> u64 {
    match value {
        Some(Value::Number(n)) => {
            let f = n.as_f64().unwrap_or(f64::NAN);
            if f.is_finite() && f >= 0.0 {
                f as u64
            } else {
                0
            }
        }
        _ => 0,
    }
}

fn time_value(value: Option<&Value>) -> Option<f64> {
    match value {
        Some(Value::Number(n)) => {
            let f = n.as_f64()?;
            if f.is_finite() {
                Some(f)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn empty_state() -> CacheSweepState {
    CacheSweepState {
        cleared: Cleared {
            count: 0,
            bytes: 0,
            entries: 0,
            at: None,
            reason: None,
        },
        emergency: Emergency {
            count: 0,
            bytes: 0,
            at: None,
        },
        last_sweep: None,
    }
}

pub fn parse_state(text: &str) -> CacheSweepState {
    let raw: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(_) => return empty_state(),
    };
    let raw = record(&raw);
    let cleared = record(&raw.get("cleared").cloned().unwrap_or(Value::Null));
    let emergency = record(&raw.get("emergency").cloned().unwrap_or(Value::Null));
    let last = record(&raw.get("lastSweep").cloned().unwrap_or(Value::Null));
    let last_at = time_value(last.get("at"));
    CacheSweepState {
        cleared: Cleared {
            count: count(cleared.get("count")),
            bytes: count(cleared.get("bytes")),
            entries: count(cleared.get("entries")),
            at: time_value(cleared.get("at")),
            reason: match cleared.get("reason") {
                Some(Value::String(s)) => Some(s.clone()),
                _ => None,
            },
        },
        emergency: Emergency {
            count: count(emergency.get("count")),
            bytes: count(emergency.get("bytes")),
            at: time_value(emergency.get("at")),
        },
        last_sweep: last_at.map(|at| LastSweep {
            at,
            roots: record(&last.get("roots").cloned().unwrap_or(Value::Null)),
        }),
    }
}

/// Node route decision before any body is read.
pub fn decide(method: &str, path: &str, available: bool) -> CachesDecision {
    if path != CACHES_PATH && path != CACHES_CLEAR_PATH {
        return CachesDecision::Pass;
    }
    if !available {
        return CachesDecision::Pass;
    }
    if method == "GET" && path == CACHES_PATH {
        return CachesDecision::GetReport;
    }
    if method != "POST" || path != CACHES_CLEAR_PATH {
        return CachesDecision::Pass;
    }
    CachesDecision::PostClear
}

/// In standalone the sweeper is never available, so every caches path passes.
pub fn standalone_decide(method: &str, path: &str) -> CachesDecision {
    decide(method, path, standalone_available())
}

/// `None` models Node's `readBody(...).catch(() => null)`: a broken body is a dry run.
pub fn parse_clear_request(body: Option<&Value>) -> ClearRequest {
    let scope = match body.and_then(|b| b.get("scope")) {
        Some(Value::String(s)) if s == "tools" => CacheScope::Tools,
        Some(Value::String(s)) if s == "app" => CacheScope::App,
        Some(Value::String(s)) if s == "all" => CacheScope::All,
        _ => CacheScope::All,
    };
    let dry_run = !matches!(body.and_then(|b| b.get("dryRun")), Some(Value::Bool(false)));
    ClearRequest { dry_run, scope }
}

pub fn clear_off_error() -> (u16, Value) {
    (409, serde_json::json!({ "error": CACHE_SWEEP_OFF_MESSAGE }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cap_is_smaller_of_10gib_and_15_percent_unless_overridden() {
        assert_eq!(cap_bytes(10 * 1_073_741_824, None), (1.5 * GIB) as u64);
        assert_eq!(cap_bytes(80 * 1_073_741_824, None), 10 * 1_073_741_824);
        assert_eq!(cap_bytes(80 * 1_073_741_824, Some("4G")), 4 * 1_073_741_824);
        assert_eq!(
            cap_bytes(80 * 1_073_741_824, Some("nonsense")),
            10 * 1_073_741_824
        );
        assert_eq!(parse_size(Some("512M")), Some(512 * 1024 * 1024));
        assert_eq!(parse_size(Some("2000")), Some(2000));
        assert_eq!(parse_size(Some("1.5GiB")), Some((1.5 * GIB) as u64));
        assert_eq!(parse_size(Some("nonsense")), None);
        assert_eq!(parse_size(None), None);
    }

    #[test]
    fn switch_is_on_only_on_a_cloud_home_that_sets_it() {
        assert!(!cache_sweep_on(false, None));
        assert!(!cache_sweep_on(false, Some("on")));
        assert!(!cache_sweep_on(true, None));
        assert!(cache_sweep_on(true, Some("on")));
        assert!(cache_sweep_on(cloud_role_from(Some("team")), Some("1")));
        assert!(!cache_sweep_on(cloud_role_from(Some("home")), Some("off")));
        for on in ["1", "on", "true", "yes", " ON "] {
            assert!(cache_sweep_on(true, Some(on)), "{on}");
        }
    }

    #[test]
    fn standalone_availability_is_always_off() {
        // Oracle: cacheSweepOn({ OMB_CACHE_SWEEP: "on" }) == false without a Cloud role.
        assert!(!standalone_available());
        assert!(!standalone_cache_sweep_on(Some("on")));
        assert!(!standalone_cache_sweep_on(Some("1")));
        assert_eq!(standalone_decide("GET", CACHES_PATH), CachesDecision::Pass);
        assert_eq!(
            standalone_decide("POST", CACHES_CLEAR_PATH),
            CachesDecision::Pass
        );
    }

    #[test]
    fn any_state_shape_reads_as_counters_never_an_error() {
        for text in [
            r#"{"measured":null}"#,
            r#"{"cleared":null}"#,
            "[1,2]",
            "null",
            r#"{"emergency":{"at":"x"}}"#,
            "not json",
            "",
            r#"{"lastSweep":{"at":"x"}}"#,
            r#"{"cleared":{"count":-1,"bytes":"9"}}"#,
        ] {
            let state = parse_state(text);
            assert_eq!(
                state.cleared,
                Cleared {
                    count: 0,
                    bytes: 0,
                    entries: 0,
                    at: None,
                    reason: None
                },
                "{text}"
            );
            assert_eq!(state.emergency.at, None, "{text}");
            assert_eq!(state.last_sweep, None, "{text}");
        }
        let state = parse_state(
            r#"{"cleared":{"count":2,"bytes":5,"entries":1,"at":9,"reason":"r"},"lastSweep":{"at":4,"roots":{}}}"#,
        );
        assert_eq!(state.cleared.count, 2);
        assert_eq!(state.cleared.bytes, 5);
        assert_eq!(state.cleared.at, Some(9.0));
        assert_eq!(state.cleared.reason.as_deref(), Some("r"));
        assert_eq!(state.last_sweep.unwrap().at, 4.0);
    }

    #[test]
    fn routes_pass_when_unavailable_and_dispatch_when_available() {
        assert_eq!(decide("GET", CACHES_PATH, false), CachesDecision::Pass);
        assert_eq!(
            decide("POST", CACHES_CLEAR_PATH, false),
            CachesDecision::Pass
        );
        assert_eq!(decide("GET", "/api/other", true), CachesDecision::Pass);
        assert_eq!(decide("GET", CACHES_PATH, true), CachesDecision::GetReport);
        assert_eq!(
            decide("POST", CACHES_CLEAR_PATH, true),
            CachesDecision::PostClear
        );
        assert_eq!(decide("POST", CACHES_PATH, true), CachesDecision::Pass);
        assert_eq!(decide("GET", CACHES_CLEAR_PATH, true), CachesDecision::Pass);
    }

    #[test]
    fn post_is_a_dry_run_unless_body_says_dry_run_false() {
        // Oracle vectors from sweeper.test.ts "the admin API".
        let asked: Vec<ClearRequest> = [
            Some(json!({})),
            None,
            Some(json!({"dryRun": "false", "scope": "nope"})),
            Some(json!({"dryRun": false, "scope": "tools"})),
        ]
        .iter()
        .map(|b| parse_clear_request(b.as_ref()))
        .collect();
        assert_eq!(
            asked,
            vec![
                ClearRequest {
                    dry_run: true,
                    scope: CacheScope::All
                },
                ClearRequest {
                    dry_run: true,
                    scope: CacheScope::All
                },
                ClearRequest {
                    dry_run: true,
                    scope: CacheScope::All
                },
                ClearRequest {
                    dry_run: false,
                    scope: CacheScope::Tools
                },
            ]
        );
        assert_eq!(
            parse_clear_request(Some(&json!({"scope":"app"}))).scope,
            CacheScope::App
        );
    }

    #[test]
    fn clear_off_maps_to_409_with_exact_node_message() {
        let (status, body) = clear_off_error();
        assert_eq!(status, 409);
        assert_eq!(
            body,
            json!({"error": "The cache cap is off on this server (OMB_CACHE_SWEEP), so nothing is deleted."})
        );
    }
}
