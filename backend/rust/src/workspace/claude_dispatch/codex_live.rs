//! Node's `LiveSteps` for a Codex turn: a running command's last lines in the status line. The output itself is never
//! published or stored; only the masked tail leaves. Node's reading of a silent process's sockets and CPU is not ported.
use omb_backend::template_privacy::redact_credentials;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::{
    collections::HashMap,
    sync::LazyLock,
    time::{Duration, Instant, SystemTime},
};

/// The least time between two frames that change only a call's output.
const TAIL_FRAME: Duration = Duration::from_secs(1);
const TAIL_LINES: usize = 2;
const TAIL_LINE_MAX: usize = 160;
const OUTPUT_KEPT: usize = 8 * 1024;
const QUIET_NOTICE_MS: f64 = 60_000.0;

/// `stripVTControlCharacters`.
static VT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[\x1b\u{9b}][\[\]()#;?]*(?:(?:(?:(?:;[-a-zA-Z0-9/#&.:=?%@~_]+)*|[a-zA-Z0-9]+(?:;[-a-zA-Z0-9/#&.:=?%@~_]*)*)?\x07)|(?:(?:[0-9]{1,4}(?:;[0-9]{0,4})*)?[0-9A-PR-TZcf-ntqry=><~]))").expect("pattern")
});
// Security: a line that sets an environment variable (`env`, `export -p`, a printed .env) keeps the name, never the value.
static ENV_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^((?:export |declare -x |set )?[A-Za-z_][A-Za-z0-9_]*=).+$").expect("pattern")
});

/// The last lines a command printed, as a person would read them.
fn output_tail(output: &str, held: &[&str]) -> Vec<String> {
    let plain = VT.replace_all(output, "");
    let mut lines: Vec<String> = plain
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .filter_map(|line| {
            let latest = line
                .split('\r')
                .rfind(|part| !part.trim().is_empty())
                .unwrap_or_default();
            let clean: String = latest.chars().filter(|c| !c.is_control()).collect();
            let clean = clean.trim();
            (!clean.is_empty()).then(|| clean.to_owned())
        })
        .collect();
    let skipped = lines.len().saturating_sub(TAIL_LINES);
    lines.drain(..skipped);
    lines
        .into_iter()
        .map(|line| {
            let safe = ENV_LINE
                .replace(&redact_credentials(&line, held), "$1…")
                .into_owned();
            let units: Vec<u16> = safe.encode_utf16().collect();
            if units.len() > TAIL_LINE_MAX {
                format!("{}…", String::from_utf16_lossy(&units[..TAIL_LINE_MAX - 1]))
            } else {
                safe
            }
        })
        .collect()
}

struct Call {
    words: Map<String, Value>,
    started: Instant,
    output: String,
    output_at: Option<u64>,
    tail: Vec<String>,
    quiet: Option<Value>,
    sent: Option<Instant>,
    due: Option<Instant>,
}

impl Call {
    fn frame(&self, item: &str) -> Value {
        let mut frame = self.words.clone();
        frame.insert("type".into(), json!("turn.progress"));
        frame.insert("itemId".into(), json!(item));
        if let Some(quiet) = &self.quiet {
            frame.insert("quiet".into(), quiet.clone());
        }
        if !self.tail.is_empty() {
            frame.insert("tail".into(), json!(self.tail));
        }
        Value::Object(frame)
    }
}

/// The running tool calls of one turn that have a step.
#[derive(Default)]
pub(super) struct Tails {
    calls: HashMap<String, Call>,
}

impl Tails {
    pub(super) fn started(&mut self, item: &str, step: &Value) {
        let words = ["activity", "target", "detail"]
            .into_iter()
            .filter(|key| !step[*key].is_null())
            .map(|key| (key.to_owned(), step[key].clone()))
            .collect();
        self.calls.insert(
            item.to_owned(),
            Call {
                words,
                started: Instant::now(),
                output: String::new(),
                output_at: None,
                tail: Vec::new(),
                quiet: None,
                sent: None,
                due: None,
            },
        );
    }

    pub(super) fn completed(&mut self, item: &str) {
        self.calls.remove(item);
    }

    /// An engine's own report about a call carries the call's step, how it is doing and its output too.
    pub(super) fn progress(&self, mut event: Value) -> Value {
        let Some(call) = event["itemId"]
            .as_str()
            .and_then(|item| self.calls.get(item))
        else {
            return event;
        };
        if let Some(event) = event.as_object_mut() {
            event.remove("tool");
            event.extend(call.words.clone());
            if let Some(quiet) = &call.quiet {
                event.insert("quiet".into(), quiet.clone());
            }
            if !call.tail.is_empty() {
                event.insert("tail".into(), json!(call.tail));
            }
        }
        event
    }

    /// `whole`: the text is all the output so far, not the next piece of it.
    pub(super) fn output(&mut self, item: &str, text: &str, whole: bool) {
        let Some(call) = self.calls.get_mut(item) else {
            return;
        };
        if text.is_empty() || call.words.get("activity") != Some(&json!("command")) {
            return;
        }
        if whole {
            call.output.clear();
        }
        call.output.push_str(text);
        if call.output.len() > OUTPUT_KEPT {
            let cut = (call.output.len() - OUTPUT_KEPT..)
                .find(|at| call.output.is_char_boundary(*at))
                .unwrap_or_default();
            call.output.drain(..cut);
        }
        call.output_at = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .ok()
            .map(|at| u64::try_from(at.as_millis()).unwrap_or(0));
        if call.due.is_none() {
            let now = Instant::now();
            call.due = Some(call.sent.map_or(now, |sent| (sent + TAIL_FRAME).max(now)));
        }
    }

    pub(super) fn next_due(&self) -> Option<Instant> {
        self.calls.values().filter_map(|call| call.due).min()
    }

    /// The frames whose time has come and whose words changed.
    pub(super) fn due(&mut self, held: &[String]) -> Vec<Value> {
        let held: Vec<&str> = held.iter().map(String::as_str).collect();
        let now = Instant::now();
        let notice = std::env::var("OMB_ACP_QUIET_NOTICE_MS")
            .ok()
            .and_then(|raw| raw.trim().parse::<f64>().ok())
            .filter(|ms| ms.is_finite() && *ms > 0.0)
            .unwrap_or(QUIET_NOTICE_MS);
        let mut frames = Vec::new();
        for (item, call) in &mut self.calls {
            if call.due.is_none_or(|due| due > now) {
                continue;
            }
            call.due = None;
            call.sent = Some(now);
            let tail = output_tail(&call.output, &held);
            let noticed = now.duration_since(call.started).as_secs_f64() * 1000.0 >= notice;
            let quiet = match call.output_at {
                Some(at) if noticed => Some(json!({"kind": "output", "at": at})),
                _ => call.quiet.clone(),
            };
            if tail == call.tail && quiet == call.quiet {
                continue;
            }
            call.tail = tail;
            call.quiet = quiet;
            frames.push(call.frame(item));
        }
        frames
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tail_reads_as_a_person_would_and_never_carries_a_secret_or_a_variable_value() {
        let secret = format!("sk-ant-{}", "x1".repeat(20));
        let output = format!(
            "one\r\n\u{1b}[31mten%\rall done\u{1b}[0m\n\nexport WORDS=quiet words\nkey {secret}\n"
        );
        let tail = output_tail(&output, &[]);
        assert_eq!(tail.len(), 2);
        assert_eq!(tail[0], "export WORDS=…");
        assert!(!tail[1].contains(&secret));
        assert_eq!(output_tail("ten%\rall done\r\n", &[]), ["all done"]);
        assert_eq!(output_tail("held words here", &["held words"]).len(), 1);
        assert!(!output_tail("held words here", &["held words"])[0].contains("held words"));
        let long = output_tail(&"a ".repeat(200), &[]);
        assert_eq!(long[0].encode_utf16().count(), TAIL_LINE_MAX);
    }

    #[test]
    fn only_a_commands_masked_tail_leaves_and_only_when_it_changed() {
        let mut tails = Tails::default();
        tails.started("c", &json!({"activity": "command", "target": "make"}));
        tails.started("r", &json!({"activity": "read", "target": "a.txt"}));
        tails.output("r", "text of a file", false);
        assert_eq!(tails.next_due(), None);
        tails.output("c", &"é".repeat(OUTPUT_KEPT), false);
        tails.output("c", "\nTOKEN_WORDS=abc\n", false);
        let frames = tails.due(&[]);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0]["tail"][1], "TOKEN_WORDS=…");
        assert!(frames[0].get("output").is_none() && frames[0].get("text").is_none());
        tails.output("c", "\n", false);
        assert!(tails.next_due().is_some_and(|due| due > Instant::now()));
        assert!(tails.due(&[]).is_empty());
        tails.completed("c");
        assert_eq!(tails.next_due(), None);
    }
}
