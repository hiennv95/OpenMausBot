//! `sentinel`: an opt-in, read-only scan of a data dir for failed tool calls, stopped or timed-out turns, long queue
//! waits, expensive turns and retry loops, kept as issues outside the data dir. It runs only when asked.

mod detect;
mod normalize;
mod sources;
mod store;

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use store::{as_number, js_text, number};

pub const DEFAULT_QUEUE_WAIT_MS: f64 = 300_000.0;
pub const DEFAULT_COST_USD: f64 = 5.0;
/// Activity rows are rewritten when their tool finishes; reread this much.
pub const RESCAN_WINDOW_MS: f64 = 30.0 * 60_000.0;
pub const FIRST_SCAN_LOOKBACK_MS: f64 = 7.0 * 24.0 * 60.0 * 60_000.0;

pub struct ScanOptions<'a> {
    pub data_dir: &'a Path,
    pub out: &'a Path,
    pub now: f64,
    pub queue_wait_ms: Option<f64>,
    pub cost_usd: Option<f64>,
}

pub struct ScanSummary {
    scanned: bool,
    at: f64,
    records: [usize; 3],
    added: usize,
    touched: Vec<Value>,
    total_issues: usize,
}

impl ScanSummary {
    fn fields(&self) -> Map<String, Value> {
        let mut records = Map::new();
        records.insert("tool".into(), self.records[0].into());
        records.insert("turn".into(), self.records[1].into());
        records.insert("queue".into(), self.records[2].into());
        let mut out = Map::new();
        out.insert("scanned".into(), self.scanned.into());
        out.insert("at".into(), number(self.at));
        out.insert("records".into(), Value::Object(records));
        out.insert("added".into(), self.added.into());
        out.insert("touched".into(), Value::Array(self.touched.clone()));
        out.insert("totalIssues".into(), self.total_issues.into());
        out
    }
}

pub fn run_scan(options: &ScanOptions) -> std::io::Result<ScanSummary> {
    let now = options.now;
    let config = detect::Config {
        queue_wait_ms: options.queue_wait_ms.unwrap_or(DEFAULT_QUEUE_WAIT_MS),
        cost_usd: options.cost_usd.unwrap_or(DEFAULT_COST_USD),
        retry_loop_min: 3,
    };
    let mut state = store::read_state(options.out);
    let fingerprint = source_fingerprint(options.data_dir, &config);
    let last_scan = state.get("lastScanAt").and_then(Value::as_f64);
    let due = state.get("queueDueAt").and_then(Value::as_f64);
    if state.get("fingerprint").and_then(Value::as_str) == Some(fingerprint.as_str())
        && last_scan.is_some()
        && due.is_none_or(|due| now <= due)
    {
        return Ok(ScanSummary {
            scanned: false,
            at: now,
            records: [0; 3],
            added: 0,
            touched: Vec::new(),
            total_issues: store::read_issues(options.out).len(),
        });
    }
    let since_at = last_scan.map_or(now - FIRST_SCAN_LOOKBACK_MS, |last| last - RESCAN_WINDOW_MS);
    let who = sources::read_thread_owners(options.data_dir);
    let tools =
        sources::read_tool_records(options.data_dir, since_at, &who).map_err(sources::io_error)?;
    let previous_logs = match state.get("logs") {
        Some(Value::Object(logs)) => logs.clone(),
        _ => Map::new(),
    };
    let turns = sources::read_turn_records(options.data_dir, &previous_logs, &who);
    let queue = sources::read_queue_records(options.data_dir, since_at, now, &who)
        .map_err(sources::io_error)?;
    let counts = [tools.len(), turns.records.len(), queue.len()];
    let next_due = next_queue_due(&queue, config.queue_wait_ms);
    let records: Vec<sources::Record> = tools
        .into_iter()
        .chain(turns.records)
        .chain(queue)
        .collect();
    let mut issues = store::read_issues(options.out);
    // A fresh state beside existing issues restarts its cursors: only what follows the newest counted occurrence is new.
    let counted = if last_scan.is_none() && !issues.is_empty() {
        issues
            .values()
            .map(|issue| as_number(issue.get("lastAt")))
            .fold(f64::NEG_INFINITY, store::js_max)
    } else {
        f64::NEG_INFINITY
    };
    let detected = detect::detect_all(&records, &config);
    store::mark_counted(&mut state, detected.iter().filter(|o| o.at <= counted));
    let (touched, added) = store::upsert_issues(
        &mut issues,
        &mut state,
        detected.iter().filter(|o| o.at > counted),
    );
    let logs: Map<String, Value> = turns
        .offsets
        .iter()
        .map(|(name, offset)| (name.clone(), offset.to_json()))
        .collect();
    state.insert("logs".into(), Value::Object(logs));
    state.insert("lastScanAt".into(), number(now));
    state.insert("fingerprint".into(), fingerprint.into());
    state.insert("queueDueAt".into(), next_due.map_or(Value::Null, number));
    store::prune_seen(&mut state, since_at.min(now - RESCAN_WINDOW_MS));
    store::write_sentinel_files(options.out, &issues, &state)?;
    let mut touched: Vec<Value> = touched
        .iter()
        .filter_map(|sig| issues.get(sig).cloned())
        .collect();
    touched.sort_by(|a, b| {
        (as_number(b.get("lastAt")) - as_number(a.get("lastAt")))
            .partial_cmp(&0.0)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    Ok(ScanSummary {
        scanned: true,
        at: now,
        records: counts,
        added,
        touched,
        total_issues: issues.len(),
    })
}

fn next_queue_due(records: &[sources::Record], queue_wait_ms: f64) -> Option<f64> {
    records
        .iter()
        .filter_map(|record| match record {
            sources::Record::Queue {
                at,
                wait_ms,
                started: false,
                ..
            } if *wait_ms <= queue_wait_ms => Some(at - wait_ms + queue_wait_ms),
            _ => None,
        })
        .reduce(f64::min)
}

/// `stat.mtimeMs` as Node computes it from the seconds and nanoseconds.
fn mtime_ms(meta: &std::fs::Metadata) -> f64 {
    meta.mtime() as f64 * 1e3 + meta.mtime_nsec() as f64 / 1e6
}

fn source_fingerprint(data_dir: &Path, config: &detect::Config) -> String {
    let mut parts = vec![format!(
        "[{},{},{}]",
        js_text(config.queue_wait_ms),
        js_text(config.cost_usd),
        config.retry_loop_min
    )];
    let mut add = |path: PathBuf, label: &str| match std::fs::metadata(path) {
        Ok(meta) => parts.push(format!(
            "{label}:{}:{}:{}",
            meta.ino(),
            meta.len(),
            js_text(mtime_ms(&meta))
        )),
        Err(_) => parts.push(format!("{label}:-")),
    };
    for name in [
        "messages.db",
        "messages.db-wal",
        "runtime.db",
        "runtime.db-wal",
        "bots.json",
        "registry.db",
        "registry.db-wal",
    ] {
        add(data_dir.join(name), name);
    }
    let mut logs: Vec<String> = std::fs::read_dir(data_dir.join("events"))
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter_map(|entry| entry.file_name().into_string().ok())
                .filter(|name| name.ends_with(".ndjson"))
                .collect()
        })
        .unwrap_or_default();
    logs.sort();
    for name in logs {
        add(
            data_dir.join("events").join(&name),
            &format!("events/{name}"),
        );
    }
    Sha256::digest(parts.join("\n").as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

const FOLDER: &str = "openmausbot-sentinel";

/// `path.resolve`: absolute against the working directory, with `.` and `..` folded away.
fn resolve(path: &Path) -> PathBuf {
    let joined = std::env::current_dir().unwrap_or_default().join(path);
    let mut out = PathBuf::from("/");
    for part in joined.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(name) => out.push(name),
            _ => {}
        }
    }
    out
}

fn default_out(data_dir: &Path, home: &Path, env: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    let base = if cfg!(target_os = "macos") {
        home.join("Library")
            .join("Application Support")
            .join(FOLDER)
    } else {
        let state = env("XDG_STATE_HOME")
            .filter(|state| state.starts_with('/'))
            .map_or_else(|| home.join(".local").join("state"), PathBuf::from);
        resolve(&state.join(FOLDER))
    };
    let base = resolve(&base);
    // two workspaces never count into one set of issues
    let resolved = resolve(data_dir);
    if resolved == resolve(&home.join(".openmausbot")) {
        return base;
    }
    let hash = Sha256::digest(resolved.as_os_str().as_encoded_bytes());
    let hex: String = hash[..6].iter().map(|b| format!("{b:02x}")).collect();
    base.join(format!("data-{hex}"))
}

/// A link into a repository or the data dir is judged by where it leads.
fn resolve_through_links(path: &Path) -> PathBuf {
    let mut missing = Vec::new();
    let mut current = resolve(path);
    loop {
        if let Ok(real) = std::fs::canonicalize(&current) {
            return missing
                .iter()
                .rev()
                .fold(real, |path: PathBuf, name: &OsString| path.join(name));
        }
        match (current.parent(), current.file_name()) {
            (Some(parent), Some(name)) => {
                missing.push(name.to_owned());
                current = parent.to_owned();
            }
            _ => return resolve(path),
        }
    }
}

fn enclosing_repo(dir: &Path) -> Option<PathBuf> {
    dir.ancestors()
        .find(|current| current.join(".git").exists())
        .map(Path::to_owned)
}

fn out_refusal(out: &Path, data_dir: &Path) -> Option<String> {
    let target = resolve_through_links(out);
    if let Some(repo) = enclosing_repo(&target) {
        return Some(format!(
            "refusing to write issues inside the git repository at {}; pass --out with a folder outside it",
            repo.display()
        ));
    }
    if target.starts_with(resolve_through_links(data_dir)) {
        return Some(format!(
            "refusing to write issues inside the data dir {}; leave out --out for the default, or pass a folder outside it",
            data_dir.display()
        ));
    }
    None
}

pub const USAGE: &str = "openmausbot sentinel [--data-dir DIR] [--out DIR] [--once] [--json]
                     [--queue-wait SECONDS] [--cost USD]
openmausbot sentinel --check-install [--json]

Scans an OpenMausBot data dir, read-only, for failed tool calls, stopped or
timed-out turns, long queue waits, expensive turns and retry loops, and keeps
them as issues in issues.jsonl, outside the data dir: on macOS in
~/Library/Application Support/openmausbot-sentinel, on Linux in
$XDG_STATE_HOME/openmausbot-sentinel (~/.local/state/…), or in --out. Issues
point at the evidence by id and carry a normalized one-line title; they never
copy tool output or message text.

--out         where issues.jsonl and state.json go (not in the data dir or a repository)
--once        run one scan and exit (what every run does; for schedulers)
--json        print the summary as JSON
--queue-wait  flag delegated work queued longer than this (default 300)
--cost        flag a single turn costing more than this many dollars (default 5)
--check-install  check that the installed schedule (service install --sentinel)
              still points at a node and a script that exist";

struct Args {
    data_dir: PathBuf,
    out: PathBuf,
    json: bool,
    queue_wait_ms: Option<f64>,
    cost_usd: Option<f64>,
    help: bool,
    check_install: bool,
}

/// `Number(text)` for a decimal, hexadecimal, octal or binary literal.
fn js_number_of(text: &str) -> f64 {
    let text = text.trim_matches(normalize::is_js_space);
    let radix = |prefix: [&str; 2], radix: u32| {
        prefix
            .iter()
            .find_map(|p| text.strip_prefix(p))
            .map(|digits| u128::from_str_radix(digits, radix).map_or(f64::NAN, |n| n as f64))
    };
    if let Some(n) = radix(["0x", "0X"], 16)
        .or_else(|| radix(["0o", "0O"], 8))
        .or_else(|| radix(["0b", "0B"], 2))
    {
        return n;
    }
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    if unsigned == "Infinity" {
        return if text.starts_with('-') {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }
    let (mantissa, exponent) = unsigned.split_once(['e', 'E']).unwrap_or((unsigned, "0"));
    let exponent = exponent.strip_prefix(['+', '-']).unwrap_or(exponent);
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = |part: &str| part.bytes().all(|b| b.is_ascii_digit());
    if (whole.is_empty() && fraction.is_empty())
        || !digits(whole)
        || !digits(fraction)
        || exponent.is_empty()
        || !digits(exponent)
    {
        return f64::NAN;
    }
    text.parse().unwrap_or(f64::NAN)
}

fn parse_args(
    argv: &[String],
    env: &dyn Fn(&str) -> Option<String>,
    home: &Path,
) -> Result<Args, (String, bool)> {
    let json = argv.iter().any(|arg| arg == "--json");
    let mut data_dir = if argv.iter().any(|arg| arg == "--data-dir") {
        PathBuf::new()
    } else {
        env("OMB_DATA_DIR")
            .filter(|dir| !dir.is_empty())
            .map_or_else(|| home.join(".openmausbot"), PathBuf::from)
    };
    let mut out = None;
    let mut args = Args {
        data_dir: PathBuf::new(),
        out: PathBuf::new(),
        json,
        queue_wait_ms: None,
        cost_usd: None,
        help: false,
        check_install: false,
    };
    let mut at = 0;
    while at < argv.len() {
        let arg = argv[at].as_str();
        let mut value = || match argv.get(at + 1) {
            Some(value) if !value.starts_with("--") => {
                at += 1;
                Ok(value.clone())
            }
            _ => Err((format!("{arg} needs a value"), json)),
        };
        match arg {
            "--data-dir" => data_dir = resolve(Path::new(&value()?)),
            "--out" => out = Some(resolve(Path::new(&value()?))),
            "--once" | "--json" => {}
            "--help" | "-h" => args.help = true,
            "--check-install" => args.check_install = true,
            "--queue-wait" | "--cost" => {
                // an unset shell variable is "", which Number() would read as 0
                let operand = value()?;
                let n = if operand.trim_matches(normalize::is_js_space).is_empty() {
                    f64::NAN
                } else {
                    js_number_of(&operand)
                };
                let scaled = if arg == "--queue-wait" { n * 1000.0 } else { n };
                if !scaled.is_finite() || n < 0.0 {
                    return Err((format!("{arg} takes a number of 0 or more"), json));
                }
                if arg == "--queue-wait" {
                    args.queue_wait_ms = Some(scaled);
                } else {
                    args.cost_usd = Some(scaled);
                }
            }
            _ => {
                return Err((
                    format!("unknown argument \"{arg}\"; see openmausbot sentinel --help"),
                    json,
                ));
            }
        }
        at += 1;
    }
    args.out = out.unwrap_or_else(|| default_out(&data_dir, home, env));
    args.data_dir = data_dir;
    Ok(args)
}

fn pad(text: &str, width: usize) -> String {
    let used = text.encode_utf16().count();
    format!("{text}{}", " ".repeat(width.saturating_sub(used)))
}

fn shown(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        Value::Number(n) => Some(n.as_f64().map_or_else(|| n.to_string(), js_text)),
        other => Some(other.to_string()),
    }
}

fn format_summary(summary: &ScanSummary, out: &Path) -> Vec<String> {
    let issues = out.join(store::ISSUES_FILE);
    if !summary.scanned {
        return vec![format!(
            "sentinel: nothing changed since the last scan ({} issues in {})",
            summary.total_issues,
            issues.display()
        )];
    }
    let [tool, turn, queue] = summary.records;
    let mut lines = vec![format!(
        "sentinel: read {tool} failed tool calls, {turn} finished turns, {queue} queue waits; {} new occurrences in {} issues ({} total)",
        summary.added,
        summary.touched.len(),
        summary.total_issues
    )];
    for issue in summary.touched.iter().take(10) {
        let text = |key| shown(issue.get(key)).unwrap_or_else(|| "undefined".to_owned());
        let wasted = as_number(issue.get("wastedTurns"));
        let turns = if wasted != 0.0 && !wasted.is_nan() {
            format!(", {} turns", js_text(wasted))
        } else {
            String::new()
        };
        lines.push(format!(
            "  {} {} {} {} ×{}{turns}: {}",
            pad(&text("severity"), 6),
            pad(&text("kind"), 12),
            pad(&text("origin"), 8),
            shown(issue.get("tool")).unwrap_or_else(|| "-".to_owned()),
            text("count"),
            shown(issue.get("title")).unwrap_or_else(|| text("sig")),
        ));
    }
    if summary.touched.len() > 10 {
        lines.push(format!("  … and {} more", summary.touched.len() - 10));
    }
    lines.push(format!("issues: {}", issues.display()));
    lines
}

/// The `sentinel` command line; returns the exit code.
pub fn run_cli(argv: &[String]) -> i32 {
    let env = |name: &str| std::env::var(name).ok();
    let home = PathBuf::from(env("HOME").unwrap_or_default());
    let mut stdout = std::io::stdout().lock();
    let mut stderr = std::io::stderr().lock();
    let mut fail = |message: String, json: bool, code: i32| {
        if json {
            let mut body = Map::new();
            body.insert("ok".into(), false.into());
            body.insert("error".into(), message.into());
            let _ = writeln!(stdout, "{}", Value::Object(body));
        } else {
            let _ = writeln!(stderr, "sentinel: {message}");
        }
        code
    };
    let args = match parse_args(argv, &env, &home) {
        Ok(args) => args,
        Err((message, json)) => return fail(message, json, 2),
    };
    if args.help {
        println!("{USAGE}");
        return 0;
    }
    if args.check_install {
        return fail(
            "this backend installs no Sentinel schedule, so there is none to check".to_owned(),
            args.json,
            1,
        );
    }
    if !args.data_dir.is_dir() {
        return fail(
            format!(
                "no OpenMausBot data dir at {}; pass --data-dir with the folder that holds messages.db",
                args.data_dir.display()
            ),
            args.json,
            1,
        );
    }
    if let Some(refusal) = out_refusal(&args.out, &args.data_dir) {
        return fail(refusal, args.json, 1);
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_millis() as f64);
    let options = ScanOptions {
        data_dir: &args.data_dir,
        out: &args.out,
        now,
        queue_wait_ms: args.queue_wait_ms,
        cost_usd: args.cost_usd,
    };
    let summary = match run_scan(&options) {
        Ok(summary) => summary,
        Err(error) => {
            return fail(
                format!("scan of {} failed: {error}", args.data_dir.display()),
                args.json,
                1,
            );
        }
    };
    if args.json {
        let mut body = Map::new();
        body.insert("ok".into(), true.into());
        body.insert("out".into(), args.out.display().to_string().into());
        body.extend(summary.fields());
        println!("{}", Value::Object(body));
    } else {
        for line in format_summary(&summary, &args.out) {
            println!("{line}");
        }
    }
    0
}

#[cfg(test)]
mod tests;
