//! Detectors are pure: one may see the same record on several scans, and `occurrence` makes that harmless.

use super::normalize::{
    HARNESS_NOTICE, Origin, cap_title, failure_key, is_held_member_line, is_turn_timeout_notice,
    normalize_signature_text, signature_of, tool_origin,
};
use super::sources::Record;
use super::store::js_text;
use serde_json::{Map, Value};

pub struct Config {
    pub queue_wait_ms: f64,
    pub cost_usd: f64,
    pub retry_loop_min: usize,
}

pub struct Observation {
    pub kind: &'static str,
    pub signature: String,
    pub title: String,
    pub origin: Origin,
    pub severity: &'static str,
    pub tool: Option<String>,
    pub bot_id: Option<String>,
    pub thread_id: Option<String>,
    pub turn_id: Option<String>,
    pub at: f64,
    /// Stable across scans, so an occurrence is counted once per kind.
    pub occurrence: String,
    pub evidence_source: &'static str,
    pub evidence_id: String,
}

impl Observation {
    pub fn evidence(&self) -> Value {
        let mut evidence = Map::new();
        evidence.insert("source".into(), self.evidence_source.into());
        evidence.insert("id".into(), self.evidence_id.clone().into());
        Value::Object(evidence)
    }

    /// A queue wait's thread is always set, possibly to null, as Node's spread of a missing column leaves it.
    pub fn optional_fields(&self) -> [(&'static str, Option<Value>); 4] {
        let thread = match (&self.thread_id, self.kind) {
            (Some(thread), _) => Some(Value::from(thread.clone())),
            (None, "queue_wait") => Some(Value::Null),
            (None, _) => None,
        };
        [
            ("tool", self.tool.clone().map(Value::from)),
            ("botId", self.bot_id.clone().map(Value::from)),
            ("threadId", thread),
            ("turnId", self.turn_id.clone().map(Value::from)),
        ]
    }
}

fn severity_by_origin(origin: Origin) -> &'static str {
    match origin {
        Origin::Harness => "high",
        Origin::External => "medium",
        Origin::Shell => "low",
    }
}

fn tool_error(records: &[Record], out: &mut Vec<Observation>) {
    for record in records {
        let Record::Tool {
            id,
            thread_id,
            turn_id,
            bot_id,
            at,
            tool,
            text,
        } = record
        else {
            continue;
        };
        // a stopped room turn is turn_timeout's, not a tool's
        if tool == HARNESS_NOTICE && is_turn_timeout_notice(text) {
            continue;
        }
        // a member the person held on purpose is not a failure
        if is_held_member_line(tool) || (tool == HARNESS_NOTICE && is_held_member_line(text)) {
            continue;
        }
        let origin = tool_origin(tool);
        let failure = failure_key(tool, text);
        out.push(Observation {
            kind: "tool_error",
            signature: signature_of("tool_error", &[Some(tool), Some(&failure.key)]),
            title: failure.title,
            origin,
            severity: severity_by_origin(origin),
            tool: Some(tool.clone()),
            thread_id: Some(thread_id.clone()),
            at: *at,
            occurrence: format!("tool:{id}"),
            evidence_source: "messages",
            evidence_id: id.clone(),
            bot_id: bot_id.clone(),
            turn_id: turn_id.clone(),
        });
    }
}

const PERSON_STOPS: [&str; 2] = ["interrupted", "cancelled"];
/// Settled ok, but out of budget rather than done.
const BUDGET_STOPS: [&str; 2] = ["max_tokens", "max_turns"];
/// The provider or the account, not OpenMausBot.
const ACCOUNT_STOPS: [&str; 5] = [
    "auth_required",
    "quota",
    "update_required",
    "setup_required",
    "provider_safety",
];

fn names_timeout(reason: &str) -> bool {
    let lower = reason.to_ascii_lowercase();
    ["timeout", "timedout", "timed_out"]
        .iter()
        .any(|word| lower.contains(word))
}

fn turn_stop(records: &[Record], out: &mut Vec<Observation>) {
    for record in records {
        match record {
            Record::Tool {
                id,
                thread_id,
                turn_id,
                bot_id,
                at,
                tool,
                text,
            } if tool == HARNESS_NOTICE && is_turn_timeout_notice(text) => {
                let text = normalize_signature_text(text);
                out.push(Observation {
                    kind: "turn_timeout",
                    signature: signature_of("turn_timeout", &[Some(&text)]),
                    title: cap_title(&text),
                    origin: Origin::Harness,
                    severity: "medium",
                    tool: None,
                    thread_id: Some(thread_id.clone()),
                    at: *at,
                    occurrence: format!("tool:{id}"),
                    evidence_source: "messages",
                    evidence_id: id.clone(),
                    bot_id: bot_id.clone(),
                    turn_id: turn_id.clone(),
                });
            }
            Record::Turn {
                id,
                thread_id,
                turn_id,
                bot_id,
                at,
                ok,
                stop_reason,
                ..
            } => {
                let reason = stop_reason.as_deref().unwrap_or("none");
                if PERSON_STOPS.contains(&reason) || (*ok && !BUDGET_STOPS.contains(&reason)) {
                    continue;
                }
                let kind = if names_timeout(reason) {
                    "turn_timeout"
                } else {
                    "turn_stop"
                };
                let origin = if ACCOUNT_STOPS.contains(&reason) {
                    Origin::External
                } else {
                    Origin::Harness
                };
                let title = if *ok {
                    format!("turn stopped on its budget: {reason}")
                } else {
                    format!("turn failed: {reason}")
                };
                out.push(Observation {
                    kind,
                    signature: signature_of(kind, &[Some(reason)]),
                    title: cap_title(&title),
                    origin,
                    severity: if origin == Origin::Harness && !*ok {
                        "high"
                    } else {
                        "medium"
                    },
                    tool: None,
                    thread_id: Some(thread_id.clone()),
                    at: *at,
                    occurrence: format!("turn:{id}"),
                    evidence_source: "events",
                    evidence_id: id.clone(),
                    bot_id: bot_id.clone(),
                    turn_id: turn_id.clone(),
                });
            }
            _ => {}
        }
    }
}

/// `Math.round`: halves go up.
fn js_round(value: f64) -> f64 {
    let floor = value.floor();
    if value - floor >= 0.5 {
        floor + 1.0
    } else {
        floor
    }
}

/// One issue per assignee bot: a bot whose queue keeps backing up is one problem.
fn queue_wait(records: &[Record], config: &Config, out: &mut Vec<Observation>) {
    for record in records {
        let Record::Queue {
            id,
            assignment_id,
            thread_id,
            bot_id,
            at,
            wait_ms,
            ..
        } = record
        else {
            continue;
        };
        if *wait_ms <= config.queue_wait_ms {
            continue;
        }
        out.push(Observation {
            kind: "queue_wait",
            signature: signature_of("queue_wait", &[bot_id.as_deref()]),
            title: format!(
                "delegated work queued over {} s",
                js_text(js_round(config.queue_wait_ms / 1000.0))
            ),
            origin: Origin::Harness,
            severity: "medium",
            tool: None,
            thread_id: thread_id.clone(),
            at: *at,
            occurrence: format!("queue:{id}"),
            evidence_source: "runtime",
            evidence_id: assignment_id.clone(),
            bot_id: bot_id.clone(),
            turn_id: None,
        });
    }
}

/// On a subscription the engine's cost figure is notional, but it still marks a turn that ran far too long.
fn cost(records: &[Record], config: &Config, out: &mut Vec<Observation>) {
    for record in records {
        let Record::Turn {
            id,
            thread_id,
            turn_id,
            bot_id,
            at,
            cost: Some(cost),
            ..
        } = record
        else {
            continue;
        };
        if *cost <= config.cost_usd {
            continue;
        }
        out.push(Observation {
            kind: "cost",
            signature: signature_of("cost", &[bot_id.as_deref()]),
            title: format!("a turn cost over ${}", js_text(config.cost_usd)),
            origin: Origin::Harness,
            severity: "medium",
            tool: None,
            thread_id: Some(thread_id.clone()),
            at: *at,
            occurrence: format!("turn:{id}"),
            evidence_source: "events",
            evidence_id: id.clone(),
            bot_id: bot_id.clone(),
            turn_id: turn_id.clone(),
        });
    }
}

/// Counted over the whole scan window, so a loop that spans two scans still adds up.
fn retry_loop(records: &[Record], config: &Config, out: &mut Vec<Observation>) {
    let mut loops: Vec<(String, String, String, Vec<&Record>)> = Vec::new();
    for record in records {
        let Record::Tool {
            turn_id: Some(turn),
            tool,
            text,
            ..
        } = record
        else {
            continue;
        };
        let failure = failure_key(tool, text);
        let signature = signature_of("retry_loop", &[Some(tool), Some(&failure.key)]);
        let key = format!("{turn}\n{signature}");
        match loops.iter_mut().find(|(known, ..)| *known == key) {
            Some((.., calls)) => calls.push(record),
            None => loops.push((key, signature, failure.title, vec![record])),
        }
    }
    for (_, signature, title, calls) in loops {
        if calls.len() < config.retry_loop_min {
            continue;
        }
        let last = calls
            .iter()
            .copied()
            .reduce(|a, b| if at_of(b) >= at_of(a) { b } else { a });
        let Some(Record::Tool {
            id,
            thread_id,
            turn_id,
            bot_id,
            at,
            tool,
            ..
        }) = last
        else {
            continue;
        };
        let origin = tool_origin(tool);
        out.push(Observation {
            kind: "retry_loop",
            title: cap_title(&format!("repeated in one turn: {title}")),
            origin,
            severity: if origin == Origin::Harness {
                "high"
            } else {
                "medium"
            },
            tool: Some(tool.clone()),
            thread_id: Some(thread_id.clone()),
            turn_id: turn_id.clone(),
            at: *at,
            occurrence: format!("retry:{}:{signature}", turn_id.as_deref().unwrap_or("")),
            signature,
            evidence_source: "messages",
            evidence_id: id.clone(),
            bot_id: bot_id.clone(),
        });
    }
}

fn at_of(record: &Record) -> f64 {
    match record {
        Record::Tool { at, .. } | Record::Turn { at, .. } | Record::Queue { at, .. } => *at,
    }
}

pub fn detect_all(records: &[Record], config: &Config) -> Vec<Observation> {
    let mut out = Vec::new();
    tool_error(records, &mut out);
    turn_stop(records, &mut out);
    queue_wait(records, config, &mut out);
    cost(records, config, &mut out);
    retry_loop(records, config, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeout_reasons_follow_node_pattern() {
        assert!(names_timeout("Timed_Out"));
        assert!(names_timeout("idle_timeout"));
        assert!(names_timeout("timedout"));
        assert!(!names_timeout("timed-out"));
        assert_eq!(js_round(2.5), 3.0);
        assert_eq!(js_round(0.4995), 0.0);
    }
}
