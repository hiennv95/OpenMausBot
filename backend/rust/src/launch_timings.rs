//! Pinned Node's `server/perf/launch-timings.ts`: the desktop app's main process and its page each hand in their part of
//! a launch; the parts become one record of numbers and fixed codes, kept with a histogram per day in
//! `launch-timings.json`, the file Node reads. Privacy invariant: only the checked fields of `parse_part` enter a
//! record, and only those of `parse_launch` leave the file.

use serde_json::{Map, Value, json};
use std::path::PathBuf;
use std::sync::Mutex;

pub const LAUNCH_FILE: &str = "launch-timings.json";
const RING_CAP: usize = 50;
const DAYS_KEPT: usize = 30;
pub const SETTLE_MS: u64 = 90_000;
const DAY: i64 = 86_400_000;
const MAX_MS: f64 = 600_000.0;
const CHILDREN_KEPT: usize = 16;

const MARKS: [&str; 20] = [
    "codeStart",
    "mainImported",
    "ready",
    "splashMade",
    "splashShown",
    "keysRead",
    "leaseTaken",
    "serverForked",
    "serverSpawned",
    "serverStarted",
    "serverListening",
    "serverReady",
    "windowMade",
    "windowNavigated",
    "windowShown",
    "pageResponse",
    "firstPaint",
    "sidebarDrawn",
    "chatDrawn",
    "lastLongTaskEnd",
];
const PAGE_MARKS: [&str; 5] = [
    "pageResponse",
    "firstPaint",
    "sidebarDrawn",
    "chatDrawn",
    "lastLongTaskEnd",
];
const SPANS: [&str; 3] = ["keychain", "lease", "serverBoot"];
const CHILDREN: [&str; 40] = [
    "sysctl",
    "ioreg",
    "scutil",
    "codesign",
    "spctl",
    "security",
    "open",
    "defaults",
    "osascript",
    "ps",
    "lsof",
    "launchctl",
    "sw_vers",
    "which",
    "where",
    "reg",
    "wmic",
    "powershell",
    "cmd",
    "tasklist",
    "xdg-mime",
    "xdg-settings",
    "gsettings",
    "dbus-send",
    "loginctl",
    "getent",
    "id",
    "cua-driver",
    "cloudflared",
    "tailscale",
    "git",
    "node",
    "claude",
    "codex",
    "opencode",
    "grok",
    "gemini",
    "pi",
    "cursor-agent",
    "other",
];
const HOSTS: [&str; 4] = ["accounts", "cloud", "updates", "other"];
const PHASES: [&str; 5] = [
    "splashShown",
    "windowShown",
    "chatDrawn",
    "forkToListening",
    "keychain",
];
const EDGES: [f64; 41] = [
    50.0,
    75.0,
    100.0,
    125.0,
    160.0,
    200.0,
    250.0,
    320.0,
    400.0,
    500.0,
    640.0,
    800.0,
    1_000.0,
    1_250.0,
    1_600.0,
    2_000.0,
    2_500.0,
    3_200.0,
    4_000.0,
    5_000.0,
    7_500.0,
    10_000.0,
    15_000.0,
    20_000.0,
    30_000.0,
    45_000.0,
    60_000.0,
    90_000.0,
    120_000.0,
    180_000.0,
    240_000.0,
    300_000.0,
    450_000.0,
    600_000.0,
    900_000.0,
    1_200_000.0,
    1_800_000.0,
    2_700_000.0,
    3_600_000.0,
    5_400_000.0,
    7_200_000.0,
];

/// `Math.round` of JavaScript.
fn js_round(value: f64) -> f64 {
    (value + 0.5).floor()
}

fn ms(value: Option<&Value>) -> Option<i64> {
    let value = value?.as_f64()?;
    (value.is_finite() && (0.0..=MAX_MS).contains(&value)).then(|| js_round(value) as i64)
}

fn count(value: Option<&Value>, cap: i64) -> i64 {
    match value {
        Some(Value::Number(number)) => match number.as_f64() {
            Some(v) if v.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(&v) => {
                (v as i64).min(cap)
            }
            _ => 0,
        },
        _ => 0,
    }
}

fn epoch(value: Option<&Value>) -> Option<i64> {
    let value = value?.as_f64()?;
    (value.is_finite() && value > 1_500_000_000_000.0 && value < 10_000_000_000_000.0)
        .then(|| js_round(value) as i64)
}

fn fields(value: Option<&Value>) -> Map<String, Value> {
    value
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

fn children_of(raw: Option<&Value>, place: &str) -> Vec<Value> {
    let mut merged: Vec<(String, i64, i64)> = Vec::new();
    for entry in raw
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .take(200)
    {
        let one = fields(Some(entry));
        let Some(took) = ms(one.get("ms")) else {
            continue;
        };
        let name = one
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| CHILDREN.contains(name))
            .unwrap_or("other")
            .to_owned();
        let index = match merged.iter().position(|(kept, ..)| *kept == name) {
            Some(index) => index,
            None => {
                merged.push((name, 0, 0));
                merged.len() - 1
            }
        };
        merged[index].1 += count(one.get("n"), 1_000).max(1);
        merged[index].2 = (merged[index].2 + took).min(MAX_MS as i64);
    }
    merged.sort_by_key(|kept| std::cmp::Reverse(kept.2));
    merged
        .into_iter()
        .take(CHILDREN_KEPT)
        .map(|(name, n, ms)| json!({ "name": name, "where": place, "n": n, "ms": ms }))
        .collect()
}

fn net_of(raw: Option<&Value>) -> Map<String, Value> {
    let given = fields(raw);
    let mut out = Map::new();
    for host in HOSTS {
        let Some(one) = given.get(host) else {
            continue;
        };
        let one = fields(Some(one));
        let n = count(one.get("n"), 100_000);
        if n > 0 {
            out.insert(
                host.into(),
                json!({ "n": n, "ms": ms(one.get("ms")).unwrap_or(0) }),
            );
        }
    }
    out
}

fn add_net(into: &mut Map<String, Value>, from: &Map<String, Value>) {
    for host in HOSTS {
        let Some(one) = from.get(host) else {
            continue;
        };
        let n = into
            .get(host)
            .map_or(0, |held| held["n"].as_i64().unwrap_or(0))
            + one["n"].as_i64().unwrap_or(0);
        let took = (into
            .get(host)
            .map_or(0, |held| held["ms"].as_i64().unwrap_or(0))
            + one["ms"].as_i64().unwrap_or(0))
        .min(MAX_MS as i64);
        into.insert(host.into(), json!({ "n": n, "ms": took }));
    }
}

fn version_ok(text: &str) -> bool {
    static VERSION: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^\d{1,4}\.\d{1,4}\.\d{1,6}(?:-[a-z0-9.]{1,24})?$").expect("version")
    });
    VERSION.is_match(text)
}

fn launch_id_ok(text: &str) -> bool {
    (8..=64).contains(&text.len())
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn one_of(value: Option<&Value>, allowed: &[&str], check: impl Fn(&str) -> bool) -> Value {
    match value.and_then(Value::as_str) {
        Some(text) if (allowed.is_empty() || allowed.contains(&text)) && check(text) => json!(text),
        _ => Value::Null,
    }
}

#[derive(Clone)]
struct MainPart {
    launch_id: String,
    process_start: i64,
    marks: Map<String, Value>,
    spans: Map<String, Value>,
    children: Vec<Value>,
    net: Map<String, Value>,
    app_version: Value,
    platform: Value,
    arch: Value,
    hidden: bool,
}

#[derive(Clone)]
struct PagePart {
    time_origin: i64,
    marks: Map<String, Value>,
    net: Map<String, Value>,
}

enum Part {
    Main(Box<MainPart>),
    Page(PagePart),
}

/// `parseLaunchPart` of pinned Node.
fn parse_part(raw: &Value) -> Option<Part> {
    let body = fields(Some(raw));
    if body.get("from").and_then(Value::as_str) == Some("page") {
        let time_origin = epoch(body.get("timeOrigin"))?;
        let given = fields(body.get("marks"));
        let mut marks = Map::new();
        for mark in PAGE_MARKS {
            if let Some(at) = ms(given.get(mark)) {
                marks.insert(mark.into(), json!(at));
            }
        }
        return Some(Part::Page(PagePart {
            time_origin,
            marks,
            net: net_of(body.get("net")),
        }));
    }
    if body.get("from").and_then(Value::as_str) != Some("main") {
        return None;
    }
    let process_start = epoch(body.get("processStart"))?;
    let launch_id = body
        .get("launchId")
        .and_then(Value::as_str)
        .filter(|id| launch_id_ok(id))?
        .to_owned();
    let given = fields(body.get("marks"));
    let mut marks = Map::new();
    for mark in &MARKS[..MARKS
        .iter()
        .position(|mark| *mark == "pageResponse")
        .expect("mark")]
    {
        if *mark == "serverStarted" {
            continue;
        }
        if let Some(at) = ms(given.get(*mark)) {
            marks.insert((*mark).into(), json!(at));
        }
    }
    let given_spans = fields(body.get("spans"));
    let mut spans = Map::new();
    for span in ["keychain", "lease"] {
        if let Some(took) = ms(given_spans.get(span)) {
            spans.insert(span.into(), json!(took));
        }
    }
    Some(Part::Main(Box::new(MainPart {
        launch_id,
        process_start,
        marks,
        spans,
        children: children_of(body.get("children"), "main"),
        net: net_of(body.get("net")),
        app_version: one_of(body.get("appVersion"), &[], version_ok),
        platform: one_of(body.get("platform"), &["darwin", "win32", "linux"], |_| {
            true
        }),
        arch: one_of(body.get("arch"), &["arm64", "x64", "ia32"], |_| true),
        hidden: body.get("hidden") == Some(&Value::Bool(true)),
    })))
}

/// `parseLaunch` of pinned Node: a record read back from the file.
fn parse_launch(raw: &Value) -> Option<Value> {
    let body = fields(Some(raw));
    let at = epoch(body.get("at"))?;
    let given = fields(body.get("ms"));
    let mut marks = Map::new();
    for mark in MARKS {
        if let Some(value) = ms(given.get(mark)) {
            marks.insert(mark.into(), json!(value));
        }
    }
    let given_spans = fields(body.get("spans"));
    let mut spans = Map::new();
    for span in SPANS {
        if let Some(took) = ms(given_spans.get(span)) {
            spans.insert(span.into(), json!(took));
        }
    }
    let children: Vec<Value> = body
        .get("children")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(|entry| match entry.get("where").and_then(Value::as_str) {
            Some(place @ ("main" | "server")) => children_of(Some(&json!([entry])), place),
            _ => Vec::new(),
        })
        .take(CHILDREN_KEPT * 2)
        .collect();
    let parts: Vec<&str> = ["main", "page", "server"]
        .into_iter()
        .filter(|part| {
            body.get("parts")
                .and_then(Value::as_array)
                .is_some_and(|parts| parts.iter().any(|value| value == part))
        })
        .collect();
    Some(json!({
        "at": at,
        "appVersion": one_of(body.get("appVersion"), &[], version_ok),
        "platform": one_of(body.get("platform"), &["darwin", "win32", "linux"], |_| true),
        "arch": one_of(body.get("arch"), &["arm64", "x64", "ia32"], |_| true),
        "cold": body.get("cold").filter(|value| value.is_boolean()).cloned().unwrap_or(Value::Null),
        "hidden": body.get("hidden") == Some(&Value::Bool(true)),
        "bots": count(body.get("bots"), 1_000_000),
        "threads": count(body.get("threads"), 1_000_000),
        "ms": marks, "spans": spans, "children": children, "net": net_of(body.get("net")), "parts": parts,
    }))
}

#[derive(Clone)]
struct Histogram {
    counts: Vec<i64>,
    max: f64,
    sum: f64,
}

impl Histogram {
    fn empty() -> Self {
        Self {
            counts: vec![0; EDGES.len() + 1],
            max: 0.0,
            sum: 0.0,
        }
    }

    fn parse(value: Option<&Value>) -> Self {
        let counts: Option<Vec<i64>> = value
            .and_then(|value| value.get("counts"))
            .and_then(Value::as_array)
            .filter(|counts| counts.len() == EDGES.len() + 1)
            .and_then(|counts| {
                counts
                    .iter()
                    .map(|count| count.as_i64().filter(|count| *count >= 0))
                    .collect()
            });
        let Some(counts) = counts else {
            return Self::empty();
        };
        let finite = |key: &str| {
            value
                .and_then(|value| value.get(key))
                .and_then(Value::as_f64)
                .filter(|number| number.is_finite() && *number >= 0.0)
                .unwrap_or(0.0)
        };
        Self {
            counts,
            max: finite("max"),
            sum: finite("sum"),
        }
    }

    fn add(&mut self, ms: f64) {
        let value = js_round(ms).max(0.0);
        let bucket = EDGES
            .iter()
            .position(|edge| value <= *edge)
            .unwrap_or(EDGES.len());
        self.counts[bucket] += 1;
        self.max = self.max.max(value);
        self.sum += value;
    }

    fn to_json(&self) -> Value {
        json!({ "counts": self.counts, "max": num(self.max), "sum": num(self.sum) })
    }
}

fn num(value: f64) -> Value {
    if value.fract() == 0.0 {
        json!(value as i64)
    } else {
        json!(value)
    }
}

struct DaySlot {
    day: i64,
    launches: i64,
    cold: i64,
    phases: Vec<(String, Histogram)>,
}

struct State {
    ring: Vec<Value>,
    days: Vec<DaySlot>,
    last_launch_at: i64,
    main: Option<MainPart>,
    page: Option<PagePart>,
    recorded: bool,
    settling: bool,
}

/// What a record needs from the server it runs in.
pub struct LaunchContext {
    pub now: Box<dyn Fn() -> i64 + Send + Sync>,
    pub booted_at: Box<dyn Fn() -> Option<i64> + Send + Sync>,
    pub counts: Box<dyn Fn() -> (i64, i64) + Send + Sync>,
}

/// One server's launch timings.
pub struct LaunchTimings {
    file: PathBuf,
    launch_id: Option<String>,
    context: LaunchContext,
    state: Mutex<State>,
}

/// `{ ok, complete }` of a part handed in, and whether the record now waits `SETTLE_MS` for the page.
pub struct Noted {
    pub ok: bool,
    pub complete: bool,
    pub settle: bool,
}

impl LaunchTimings {
    /// `createLaunchTimings` with its saved ring and days read back from `file`.
    pub fn open(file: PathBuf, launch_id: Option<String>, context: LaunchContext) -> Self {
        let mut state = State {
            ring: Vec::new(),
            days: Vec::new(),
            last_launch_at: 0,
            main: None,
            page: None,
            recorded: false,
            settling: false,
        };
        if let Some(saved) = std::fs::read(&file)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .filter(|saved| saved.get("v").and_then(Value::as_f64) == Some(1.0))
        {
            let ring = saved
                .get("ring")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for raw in &ring[ring.len().saturating_sub(RING_CAP)..] {
                if let Some(launch) = parse_launch(raw) {
                    state.ring.push(launch);
                }
            }
            let days = saved
                .get("days")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for raw in &days[days.len().saturating_sub(DAYS_KEPT)..] {
                let one = fields(Some(raw));
                let Some(day) = one
                    .get("day")
                    .and_then(Value::as_i64)
                    .filter(|day| *day >= 0)
                else {
                    continue;
                };
                let given = fields(one.get("phases"));
                let phases = PHASES
                    .iter()
                    .filter(|phase| given.contains_key(**phase))
                    .map(|phase| ((*phase).to_owned(), Histogram::parse(given.get(*phase))))
                    .collect();
                let slot = DaySlot {
                    day,
                    launches: count(one.get("launches"), 1_000_000),
                    cold: count(one.get("cold"), 1_000_000),
                    phases,
                };
                state.days.retain(|held| held.day != day);
                state.days.push(slot);
            }
            state.last_launch_at = epoch(saved.get("lastLaunchAt")).unwrap_or(0);
        }
        Self {
            file,
            launch_id: launch_id.filter(|id| !id.is_empty()),
            context,
            state: Mutex::new(state),
        }
    }

    /// `note` of pinned Node.
    pub fn note(&self, raw: &Value) -> Noted {
        let mut state = self.state.lock().expect("launch timings");
        let Some(part) = parse_part(raw) else {
            return Noted {
                ok: false,
                complete: state.recorded,
                settle: false,
            };
        };
        if state.recorded {
            return Noted {
                ok: true,
                complete: true,
                settle: false,
            };
        }
        match part {
            Part::Main(main) => {
                if self
                    .launch_id
                    .as_ref()
                    .is_some_and(|id| *id != main.launch_id)
                {
                    return Noted {
                        ok: false,
                        complete: false,
                        settle: false,
                    };
                }
                if state
                    .ring
                    .iter()
                    .any(|launch| launch["at"] == main.process_start)
                {
                    state.recorded = true;
                    return Noted {
                        ok: true,
                        complete: true,
                        settle: false,
                    };
                }
                state.main = Some(*main);
            }
            Part::Page(page) => {
                if state.page.is_none() {
                    state.page = Some(page);
                }
            }
        }
        let ready = state
            .main
            .as_ref()
            .is_some_and(|main| state.page.is_some() || main.hidden);
        if ready {
            self.record(&mut state);
            return Noted {
                ok: true,
                complete: state.recorded,
                settle: false,
            };
        }
        let settle = !state.settling;
        state.settling = true;
        Noted {
            ok: true,
            complete: state.recorded,
            settle,
        }
    }

    /// Records the launch as it stands: the settle timer ran out, or the server stops.
    pub fn flush(&self) {
        let mut state = self.state.lock().expect("launch timings");
        self.record(&mut state);
    }

    fn record(&self, state: &mut State) {
        if state.recorded {
            return;
        }
        let Some(main) = state.main.clone() else {
            return;
        };
        state.recorded = true;
        let start = main.process_start;
        let mut marks = main.marks.clone();
        let spans = main.spans.clone();
        let mut net = Map::new();
        add_net(&mut net, &main.net);
        let mut parts = vec!["main"];
        let navigated = main.marks.get("windowNavigated").and_then(Value::as_i64);
        let ours = state.page.as_ref().filter(|page| {
            navigated
                .is_some_and(|navigated| (page.time_origin - (start + navigated)).abs() <= 5_000)
        });
        if let Some(page) = ours {
            for mark in PAGE_MARKS {
                if let Some(at) = page.marks.get(mark).and_then(Value::as_i64)
                    && let Some(offset) = ms(Some(&json!(page.time_origin + at - start)))
                {
                    marks.insert(mark.into(), json!(offset));
                }
            }
            add_net(&mut net, &page.net);
            parts.push("page");
        }
        let booted_at = (self.context.booted_at)();
        let (bots, threads) = (self.context.counts)();
        let cold = match booted_at {
            Some(booted) if state.last_launch_at > 0 && booted > 0 => {
                json!(state.last_launch_at < booted)
            }
            _ => Value::Null,
        };
        let launch = json!({
            "at": start, "appVersion": main.app_version, "platform": main.platform, "arch": main.arch,
            "cold": cold, "hidden": main.hidden, "bots": bots.max(0), "threads": threads.max(0),
            "ms": marks, "spans": spans, "children": main.children, "net": net, "parts": parts,
        });
        state.last_launch_at = state.last_launch_at.max(start);
        state.ring.push(launch.clone());
        if state.ring.len() > RING_CAP {
            let extra = state.ring.len() - RING_CAP;
            state.ring.drain(..extra);
        }
        let day = start.div_euclid(DAY);
        let index = match state.days.iter().position(|slot| slot.day == day) {
            Some(index) => index,
            None => {
                state.days.push(DaySlot {
                    day,
                    launches: 0,
                    cold: 0,
                    phases: Vec::new(),
                });
                state.days.len() - 1
            }
        };
        let slot = &mut state.days[index];
        slot.launches += 1;
        if launch["cold"] == true {
            slot.cold += 1;
        }
        for (phase, value) in phase_ms(&launch) {
            let position = match slot.phases.iter().position(|(name, _)| name == phase) {
                Some(position) => position,
                None => {
                    slot.phases.push((phase.to_owned(), Histogram::empty()));
                    slot.phases.len() - 1
                }
            };
            slot.phases[position].1.add(value as f64);
        }
        let mut order: Vec<i64> = state.days.iter().map(|slot| slot.day).collect();
        order.sort_unstable();
        for old in order
            .iter()
            .take(state.days.len().saturating_sub(DAYS_KEPT))
        {
            state.days.retain(|slot| slot.day != *old);
        }
        self.save(state);
    }

    fn save(&self, state: &State) {
        let days: Vec<Value> = state
            .days
            .iter()
            .map(|slot| {
                let mut phases = Map::new();
                for (phase, histogram) in &slot.phases {
                    phases.insert(phase.clone(), histogram.to_json());
                }
                json!({ "day": slot.day, "launches": slot.launches, "cold": slot.cold, "phases": phases })
            })
            .collect();
        let text = json!({ "v": 1, "lastLaunchAt": state.last_launch_at, "ring": state.ring, "days": days }).to_string();
        let Some(parent) = self.file.parent() else {
            return;
        };
        let temp = parent.join(format!(".launch-timings-{}", uuid::Uuid::new_v4()));
        let written = std::fs::write(&temp, text).and_then(|()| {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o600))?;
            std::fs::rename(&temp, &self.file)
        });
        if written.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
    }

    /// The saved launches, oldest first, as `recent()` of pinned Node gives them.
    pub fn recent(&self) -> Vec<Value> {
        self.state.lock().expect("launch timings").ring.clone()
    }
}

fn phase_ms(launch: &Value) -> Vec<(&'static str, i64)> {
    let mark = |name: &str| launch["ms"][name].as_i64();
    let mut out = Vec::new();
    for (phase, value) in [
        ("splashShown", mark("splashShown")),
        ("windowShown", mark("windowShown")),
        ("chatDrawn", mark("chatDrawn")),
        (
            "forkToListening",
            match (mark("serverForked"), mark("serverListening")) {
                (Some(forked), Some(listening)) if listening >= forked => Some(listening - forked),
                _ => None,
            },
        ),
        ("keychain", launch["spans"]["keychain"].as_i64()),
    ] {
        if let Some(value) = value {
            out.push((phase, value));
        }
    }
    out
}

/// When the computer started, epoch ms, as `now - os.uptime()` gives it.
pub fn booted_at(now: i64) -> Option<i64> {
    #[cfg(target_os = "macos")]
    {
        let _ = now;
        let output = std::process::Command::new("/usr/sbin/sysctl")
            .args(["-n", "kern.boottime"])
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&output.stdout);
        let seconds: i64 = text
            .split("sec = ")
            .nth(1)?
            .split(',')
            .next()?
            .trim()
            .parse()
            .ok()?;
        Some(seconds * 1000)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let uptime: f64 = std::fs::read_to_string("/proc/uptime")
            .ok()?
            .split_whitespace()
            .next()?
            .parse()
            .ok()?;
        Some(now - (uptime * 1000.0) as i64)
    }
}
