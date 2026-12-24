use super::text::{is_js_space, slice_utf16, trim};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::sync::LazyLock;

/// A pattern as JavaScript reads it: `\b` is ASCII-only there.
fn js(pattern: &str) -> Regex {
    Regex::new(&format!("(?i){}", pattern.replace(r"\b", r"(?-u:\b)"))).expect("pattern")
}

macro_rules! re {
    ($pattern:expr) => {{
        static PATTERN: LazyLock<Regex> = LazyLock::new(|| js($pattern));
        &*PATTERN
    }};
}

/// `USAGE_LIMIT`: a subscription's usage running out. Its look-ahead (`(?!rate\\b)`) is done by hand.
fn is_usage_limit(text: &str) -> bool {
    let plain = re!(
        r"\busage limit\b|\breached your (?:specified )?(?:API )?usage limits\b|\b(?:weekly|daily|monthly|subscription|usage|session|5-hour) limit reached\b|\bout of (?:usage(?: credits)?|extra usage|credits)\b"
    );
    if plain.is_match(text) {
        return true;
    }
    let hit = re!(r"\bhit your ((?:[A-Za-z0-9_'’-]+ ){0,3})(?:limit|budget)\b");
    hit.captures_iter(text).any(|found| {
        !found[1].split(' ').any(|word| {
            word.strip_prefix("rate").is_some_and(|rest| {
                !rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
            })
        })
    })
}

fn invalid_encrypted_content_text(text: &str) -> bool {
    re!(r"\binvalid_encrypted_content\b|encrypted content[^\n]{0,120}could not be (?:verified|decrypted)").is_match(text)
}

pub(super) fn provider_safety_block(text: &str) -> bool {
    re!(r"\bblocked by (?:our|the provider['’]s) safety systems\b|\bsafety monitoring\b.{0,100}\b(?:paused|ended|blocked)\b|\b(?:safety_check_failed|safety_policy_violation)\b").is_match(text)
}

#[derive(Debug, PartialEq, Eq, Clone)]
pub(super) struct Verdict {
    pub transient: bool,
    pub reason: &'static str,
}

const fn verdict(transient: bool, reason: &'static str) -> Verdict {
    Verdict { transient, reason }
}

fn transient_entity_not_found(text: &str, status: Option<u32>) -> bool {
    (status == Some(404) || (status.is_none() && re!(r"\b404\b").is_match(text)))
        && re!(r"\brequested entity was not found\b").is_match(text)
        && Regex::new(r"(?-u:\b)NOT_FOUND(?-u:\b)|(?-u:\b)had a temporary server problem(?-u:\b)")
            .expect("pattern")
            .is_match(text)
        && !re!(r"\b(?:invalid|unknown)\s+(?:endpoint|url|route|path)\b|\b(?:endpoint|route)\s+not\s+found\b|\bno\s+endpoints?\s+found\b").is_match(text)
}

fn http_status() -> &'static Regex {
    re!(r"\(status ([0-9]{3})\b[^)]*\)|\bHTTP ([0-9]{3})\b|\bAPI Error:? ([0-9]{3})\b")
}

fn status_of(found: &regex::Captures<'_>) -> u32 {
    (1..=3)
        .find_map(|group| found.get(group))
        .and_then(|digits| digits.as_str().parse().ok())
        .unwrap_or(0)
}

fn terminal_pattern_text(text: &str) -> String {
    let status_digits =
        re!(r"\(status ([0-9]{3})\b|\bHTTP ([0-9]{3})\b|\bAPI Error:? ([0-9]{3})\b");
    let offsets: Vec<usize> = status_digits
        .captures_iter(text)
        .filter_map(|found| {
            (1..=3)
                .find_map(|group| found.get(group))
                .map(|digits| digits.start())
        })
        .collect();
    if offsets.is_empty() {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for found in re!(r"\b(?:40[0-4]|422)\b").find_iter(text) {
        out.push_str(&text[last..found.start()]);
        out.push_str(if offsets.contains(&found.start()) {
            found.as_str()
        } else {
            "?"
        });
        last = found.end();
    }
    out.push_str(&text[last..]);
    out
}

fn opens_own_report(
    text: &str,
    at: usize,
    gap_start: usize,
    line_start: usize,
    line_has_match: bool,
) -> bool {
    let gap = &text[gap_start..at];
    if let Some(cause) = gap.rfind("Error: ") {
        let rest = &gap[cause + "Error: ".len()..];
        let tail =
            rest.trim_start_matches(|c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        if tail.chars().all(is_js_space) {
            return true;
        }
    }
    if line_has_match {
        return false;
    }
    let prefix = trim(&text[line_start..at]);
    let mut chars = prefix.chars();
    prefix.is_empty()
        || (chars.next().is_some_and(|c| c.is_ascii_alphabetic())
            && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')))
}

fn transient_status_verdict(status: u32, body: &str) -> Option<Verdict> {
    match status {
        429 => Some(verdict(true, "rate_limited")),
        408 => Some(verdict(true, "timeout")),
        404 if transient_entity_not_found(body, Some(404)) => Some(verdict(true, "server_error")),
        500..=599 => Some(verdict(
            true,
            if re!(r"\boverloaded\b|\bcapacity\b").is_match(body) {
                "overloaded"
            } else {
                "server_error"
            },
        )),
        _ => None,
    }
}

fn http_status_verdict(text: &str) -> Option<Verdict> {
    let first = http_status().captures(text)?;
    let status = status_of(&first);
    match status {
        429 => return Some(verdict(true, "rate_limited")),
        408 => return Some(verdict(true, "timeout")),
        404 if transient_entity_not_found(text, None) => {
            return Some(verdict(true, "server_error"));
        }
        400..=499 => {}
        _ => return None,
    }
    let whole = first.get(0).expect("whole match");
    let mut prev_end = whole.end();
    let mut line_start = text[..whole.start()].rfind('\n').map_or(0, |at| at + 1);
    let mut line_has_match = true;
    let mut next_newline = text[prev_end..].find('\n').map(|at| at + prev_end);
    let mut from = whole.end();
    while let Some(later) = http_status().captures_at(text, from) {
        let found = later.get(0).expect("whole match");
        if next_newline.is_some_and(|at| at < prev_end) {
            next_newline = text[prev_end..].find('\n').map(|at| at + prev_end);
        }
        while let Some(newline) = next_newline.filter(|at| *at < found.start()) {
            line_start = newline + 1;
            line_has_match = false;
            next_newline = text[line_start..].find('\n').map(|at| at + line_start);
        }
        if opens_own_report(text, found.start(), prev_end, line_start, line_has_match) {
            let line_end = text[found.end()..].find('\n').map(|at| at + found.end());
            let next_line_end =
                line_end.and_then(|at| text[at + 1..].find('\n').map(|n| n + at + 1));
            let body = &text[found.start()..next_line_end.unwrap_or(text.len())];
            if let Some(decided) = transient_status_verdict(status_of(&later), body) {
                return Some(decided);
            }
        }
        prev_end = found.end();
        line_has_match = true;
        from = found.end();
    }
    Some(verdict(false, "invalid_request"))
}

fn terminal_pattern_reason(text: &str, skip_404: bool) -> Option<&'static str> {
    if re!(r"\b(?:40[13]|unauthorized|forbidden|invalid api key|missing bearer|authentication required|not logged in|logged out)\b").is_match(text) {
        return Some("auth");
    }
    if is_usage_limit(text) || re!(r"\b402\b|\bquota\b|\bbilling\b|\bsubscription\b").is_match(text)
    {
        return Some("quota");
    }
    if re!(r"\bmodel not found\b|\bunknown model\b|\bdoes not exist for model\b|\bunsupported model\b|\bunsupported package for\b|\bprovider\.no-route\b|\bcan't use (?:the|this bot's) model\b").is_match(text) {
        return Some("unknown_model");
    }
    if let Some(found) = re!(r"\bHTTP 400\b").find(text)
        && re!(r"\bno models? loaded\b").is_match(&text[found.end()..])
    {
        return Some("unknown_model");
    }
    if invalid_encrypted_content_text(text)
        || re!(r"\b400\b|\b422\b|\binvalid request\b|\binvalid_request_error\b|\bmalformed\b")
            .is_match(text)
    {
        return Some("invalid_request");
    }
    if !skip_404 && re!(r"\b404\b").is_match(text) {
        return Some("not_found");
    }
    if re!(r"\bno such thread\b|\bthread gone\b").is_match(text) {
        return Some("not_found");
    }
    if re!(r"\b(?:interrupted|cancelled by user)\b").is_match(text) {
        return Some("interrupted");
    }
    if re!(r"\bcertificate[ _]verify[ _]failed\b").is_match(text) {
        return Some("unknown");
    }
    None
}

/// `classifyError` for a message, or for a CLI exit (`exit` is its code) whose message is the stderr.
pub(super) fn classify(text: &str, exit: Option<Option<i32>>) -> Verdict {
    let terminal_text = terminal_pattern_text(text);
    if provider_safety_block(text) {
        return verdict(false, "provider_safety");
    }
    if let Some(Some(code)) = exit
        && code < 0
    {
        return verdict(false, "interrupted");
    }
    let entity = transient_entity_not_found(text, None);
    if let Some(reason) = terminal_pattern_reason(&terminal_text, entity) {
        return verdict(false, reason);
    }
    if let Some(decided) = http_status_verdict(text) {
        return decided;
    }
    if entity {
        return verdict(true, "server_error");
    }
    for (pattern, reason) in [
        (r"\b(?:429|rate.?limit|too many requests)\b", "rate_limited"),
        (r"\boverloaded\b|\bcapacity\b", "overloaded"),
        (
            r"\b5[0-9]{2}\b|\binternal server error\b|\binternal service failure\b|\bServiceUnavailableError\b|\bbad gateway\b|\bservice unavailable\b",
            "server_error",
        ),
        (
            r"\bworkspace routing discovery (?:failed|timed out)\b",
            "server_error",
        ),
        (
            r"\b(?:econnreset|econnrefused|epipe|etimedout|eai_again|unexpected_eof_while_reading|connection reset|connection refused|socket hang up|network error|fetch failed)\b",
            "connection_reset",
        ),
        (r"\btimeout(ed)?\b|\btimed? out\b", "timeout"),
        (
            r"\bstreaming completion error: terminated\b|^terminated\b|\bstream ended before completion\b",
            "stream_cut",
        ),
    ] {
        if js(pattern).is_match(text) {
            return verdict(true, reason);
        }
    }
    verdict(
        false,
        if exit.is_some() {
            "terminal_exit"
        } else {
            "unknown"
        },
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Route {
    Own,
    Other,
}

const USAGE_LIMIT_REACHED: &str =
    "Your ChatGPT account (used by Codex) reached its Codex usage limit.";

pub(super) fn not_signed_in() -> String {
    "Codex isn't signed in on this computer. Sign in to Codex in Settings → AI → Providers, on Codex.".into()
}

pub(super) fn host_time_zone() -> String {
    jiff::tz::TimeZone::system()
        .iana_name()
        .unwrap_or("UTC")
        .to_owned()
}

pub(super) fn limit_message(said: &str, notice_plan: bool) -> String {
    let resets = re!(r"\btry again at ([^.]+)")
        .captures(said)
        .map(|found| trim(&found[1]).to_owned());
    let plan = if notice_plan {
        " This is OpenAI's limit, not your MausBot plan."
    } else {
        ""
    };
    match resets {
        Some(at) => format!(
            "{USAGE_LIMIT_REACHED}{plan} It resets at {at} ({}). Until then, manage your Codex usage in ChatGPT or switch this bot to another AI.",
            host_time_zone()
        ),
        None => format!(
            "{USAGE_LIMIT_REACHED}{plan} Manage your Codex usage in ChatGPT, or switch this bot to another AI until it resets."
        ),
    }
}

pub(super) fn missing_credentials(text: &str) -> bool {
    re!(r"missing bearer or basic authentication").is_match(text)
}

pub(super) fn thread_busy(text: &str) -> bool {
    Regex::new(r"\bthread\b[^\n]*\balready has an active writer\b")
        .expect("pattern")
        .is_match(text)
}

pub(super) fn user_error(
    value: &str,
    route: Route,
    info: Option<&Value>,
    notice_plan: bool,
) -> String {
    if thread_busy(value) {
        return "This conversation is open in another Codex app or process, which still has it. Close the conversation there or quit the other Codex app, then send this message again. MausBot did not stop the other run.".into();
    }
    if route == Route::Own
        && (info.and_then(Value::as_str) == Some("usageLimitExceeded") || is_usage_limit(value))
    {
        return limit_message(value, notice_plan);
    }
    if route == Route::Own && missing_credentials(value) {
        return not_signed_in();
    }
    if value.contains("provider_not_configured") {
        return "provider_not_configured: This Codex account cannot use the selected route. For the new ChatGPT plan models, choose ChatGPT plan in Settings → AI → Providers and Continue with ChatGPT, then select a model from that account.".into();
    }
    slice_utf16(value, 400)
}

/// The fields a usage-limit refusal adds to `runtime.error`: that it is one, for the account or one model, and when it resets.
pub(super) fn limit_facts(
    raw: &str,
    route: Route,
    info: Option<&Value>,
    fields: &mut Map<String, Value>,
    now_ms: i64,
) {
    if info.and_then(Value::as_str) != Some("usageLimitExceeded")
        && !is_usage_limit(raw)
        && !raw.contains("subscription_sharing_usage_limit_exceeded")
    {
        return;
    }
    let model = re!(r"\busage limit for \S+?\.(?:\s|$)").is_match(raw);
    fields.insert(
        "limit".into(),
        json!(if model { "model" } else { "engine" }),
    );
    if route == Route::Own
        && let Some(at) = limit_resets_at(raw, now_ms)
    {
        fields.insert("limitResetsAt".into(), json!(at));
    }
}

fn clock_hours(hour: &str, meridiem: &str) -> Option<i8> {
    let hour: u32 = hour.parse().ok()?;
    i8::try_from(
        (hour % 12)
            + if meridiem.eq_ignore_ascii_case("PM") {
                12
            } else {
                0
            },
    )
    .ok()
}

/// When Codex says its usage limit resets, from "try again at 5:23 PM" (today) or "try again at Oct 17th, 2026 5:23 PM",
/// in this computer's local time. A time JavaScript would roll over (a minute of 60 or more, a day that does not exist) is not read.
pub(super) fn limit_resets_at(said: &str, now_ms: i64) -> Option<i64> {
    if !is_usage_limit(said) {
        return None;
    }
    let when = re!(r"\btry again at ([^.]+)")
        .captures(said)
        .map_or(String::new(), |found| trim(&found[1]).to_owned());
    let zone = jiff::tz::TimeZone::system();
    let now = jiff::Timestamp::from_millisecond(now_ms).ok()?;
    if let Some(time) = re!(r"^([0-9]{1,2}):([0-9]{2})\s*([AaPp][Mm])$").captures(&when) {
        let hour = clock_hours(&time[1], &time[3])?;
        let minute: i8 = time[2].parse().ok().filter(|minute| *minute < 60)?;
        let today = zone.to_datetime(now).date();
        let mut at = zone
            .to_timestamp(today.at(hour, minute, 0, 0))
            .ok()?
            .as_millisecond();
        let offset = |ms: i64| {
            jiff::Timestamp::from_millisecond(ms).map(|ts| zone.to_offset(ts).seconds() as i64)
        };
        let later = at + (offset(at).ok()? - offset(at + 3 * 3_600_000).ok()?) * 1000;
        if later > at && at + 59_999 < now_ms {
            let local = zone.to_datetime(jiff::Timestamp::from_millisecond(later).ok()?);
            if local.hour() == hour && local.minute() == minute {
                at = later;
            }
        }
        return Some(if at <= now_ms { at + 59_999 } else { at });
    }
    let dated = re!(r"^([A-Za-z]{3})[a-z]*\.?\s+([0-9]{1,2})(?:st|nd|rd|th)?,?\s+([0-9]{4}),?\s+([0-9]{1,2}):([0-9]{2})\s*([AaPp][Mm])$").captures(&when)?;
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let month = MONTHS
        .iter()
        .position(|name| dated[1].eq_ignore_ascii_case(name))? as i8
        + 1;
    let date =
        jiff::civil::Date::new(dated[3].parse().ok()?, month, dated[2].parse().ok()?).ok()?;
    let minute: i8 = dated[5].parse().ok().filter(|minute| *minute < 60)?;
    Some(
        zone.to_timestamp(date.at(clock_hours(&dated[4], &dated[6])?, minute, 0, 0))
            .ok()?
            .as_millisecond(),
    )
}

pub(super) fn needs_auth(raw: &str) -> bool {
    re!(r"\b401\b|unauthorized|missing bearer|authentication required").is_match(raw)
}

pub(super) fn unauthorized(raw: &str) -> bool {
    re!(r"\b401\b|unauthorized").is_match(raw)
}

pub(super) fn forbidden(raw: &str) -> bool {
    re!(r"\b403\b|forbidden").is_match(raw)
}

/// Codex's own words when OpenAI refuses its stored ChatGPT login (codex-cli 0.160 login/src/auth).
fn sign_in_refused_text(text: &str) -> bool {
    re!(r"workspace routing discovery unauthorized|access token could not be refreshed|authentication session could not be refreshed|ChatGPT login is required|auth data is not available|please (?:log out and )?sign in again").is_match(text)
}

/// A turn error saying Codex's own sign-in was refused (`unauthorized`, a model-backend 401, or its sign-in words). A 401 from an
/// MCP server or tool reaches the model as a tool result, never here.
pub(super) fn sign_in_refused(error: &Value) -> bool {
    let info = &error["codexErrorInfo"];
    if info.as_str() == Some("unauthorized") {
        return true;
    }
    let variants: Vec<&Value> = match info {
        Value::Object(map) => map.values().collect(),
        Value::Array(list) => list.iter().collect(),
        _ => Vec::new(),
    };
    if variants
        .iter()
        .any(|variant| variant["httpStatusCode"].as_f64() == Some(401.0))
    {
        return true;
    }
    error["message"].as_str().is_some_and(sign_in_refused_text)
}

pub(super) fn sign_in_expired(raw: &str) -> String {
    format!(
        "Codex's ChatGPT sign-in has expired. Sign in again in Settings → AI → Providers, on Codex. Codex said: {}",
        slice_utf16(raw, 300)
    )
}

pub(super) fn invalid_encrypted_content(error: &Value) -> bool {
    ["message", "additionalDetails", "codexErrorInfo"]
        .iter()
        .any(|key| {
            error[*key]
                .as_str()
                .is_some_and(invalid_encrypted_content_text)
        })
        || ["codexErrorInfo", "data"].iter().any(|key| {
            let detail = &error[*key];
            detail.is_object() && invalid_encrypted_content_text(&detail.to_string())
        })
}

/// `codexActionFailure`: the message, flagged when a tool action may already have run.
pub(super) fn action_failure(message: &str, may_have_run: bool) -> Map<String, Value> {
    let mut fields = Map::new();
    if may_have_run {
        let shown = super::preview::redact_text(message);
        fields.insert(
            "message".into(),
            json!(format!(
                "{shown} A tool action may have run. Check its effects before trying again."
            )),
        );
        fields.insert(
            "text".into(),
            json!({"key": "chat.notice.codexActionMayHaveRun", "params": {"message": shown}}),
        );
    } else {
        fields.insert("message".into(), json!(message));
    }
    fields
}
