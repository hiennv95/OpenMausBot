use serde_json::{Map, Number, Value};

pub type Rec = Map<String, Value>;

#[derive(Clone, Copy)]
enum Kind {
    Text,
    Named,
    Count,
    Time,
    Flag,
    Words(&'static [&'static str]),
    Texts,
    Object(&'static [Field]),
    AnsweredBy,
    Destination,
    Version,
}

#[derive(Clone, Copy)]
struct Field(&'static str, Kind, bool);

use Kind::*;

const fn need(name: &'static str, kind: Kind) -> Field {
    Field(name, kind, true)
}

const fn may(name: &'static str, kind: Kind) -> Field {
    Field(name, kind, false)
}

const EVIDENCE: &[Field] = &[
    may("commands", Count),
    may("filesChanged", Texts),
    may("toolCalls", Count),
    may("summary", Text),
    may("okToolCalls", Count),
    may("errors", Texts),
    may("outward", Texts),
];

const ORIGIN: &[Field] = &[
    need("kind", Words(&["person", "routine", "outside"])),
    need(
        "source",
        Words(&[
            "chat",
            "routine",
            "webhook",
            "relay",
            "external_runtime",
            "guest",
            "peer",
            "api",
        ]),
    ),
    may("ref", Text),
    may("quote", Text),
    may("onBehalfOf", Text),
];

const REQUESTER: &[Field] = &[
    need(
        "kind",
        Words(&["person", "bot_turn", "routine_run", "external_runtime"]),
    ),
    may("botId", Text),
    may("threadId", Text),
    may("runId", Text),
    may("chief", Flag),
];

const DESTINATION: &[Field] = &[
    need(
        "kind",
        Words(&["work_thread", "standing_thread", "room_thread"]),
    ),
    need("threadId", Text),
    may("groupId", Text),
];

const ASSIGNEE: &[Field] = &[need("botId", Named), need("destination", Destination)];
const USAGE_LIMIT: &[Field] = &[may("resetsAt", Time), may("engine", Text)];
const DELIVERED: &[Field] = &[need("at", Time), may("withheld", Text)];
const DECIDE: &[Field] = &[may("default", Text)];
const BUDGETS: &[Field] = &[
    need("since", Time),
    need("requests", Time),
    need("executions", Time),
    need("wakes", Time),
    may("total", Time),
    may("failed", Time),
];
const CONTINUATION: &[Field] = &[
    need("note", Text),
    may("handoffPath", Text),
    need("count", Count),
];
const GUARD: &[Field] = &[need("stale", Count), need("errors", Texts)];

const STATUS: &[&str] = &[
    "queued",
    "running",
    "needs_input",
    "waiting",
    "resume",
    "completed",
    "failed",
    "cancelled",
];
const OUTCOME: &[&str] = &[
    "done",
    "needs_input",
    "cap_continued",
    "stalled",
    "interrupted",
    "budget",
    "provider_error",
    "denied",
    "expired",
    "stopped",
    "refused",
    "duplicate",
];
const LEVELS: &[&str] = &["ask", "edits", "auto", "full", "custom"];

/// Node's `assignmentSchema`, keys in the order zod gives its output.
const ASSIGNMENT: &[Field] = &[
    need("id", Named),
    need("rootId", Named),
    may("parentId", Named),
    need("depth", Count),
    need("origin", Object(ORIGIN)),
    need("requester", Object(REQUESTER)),
    need("assignee", Object(ASSIGNEE)),
    need("mode", Words(&["work", "consult", "notify"])),
    need("reply", Words(&["resume", "poll", "none"])),
    need("brief", Text),
    may("doneWhen", Text),
    may("goalRunId", Text),
    need("status", Words(STATUS)),
    may("outcome", Words(OUTCOME)),
    may("outcomeDetail", Text),
    may(
        "fault",
        Words(&[
            "process_start",
            "out_of_room",
            "disk_full",
            "tool_server",
            "signed_out",
            "bot_memory",
        ]),
    ),
    may("usageLimit", Object(USAGE_LIMIT)),
    need("level", Words(LEVELS)),
    need("levelSource", Words(&["own", "chief", "engine_cap"])),
    need("executions", Count),
    need("restarts", Count),
    may("restart", Words(&["rerun", "cut", "teammates"])),
    need("createdAt", Time),
    may("startedAt", Time),
    need("lastActivityAt", Time),
    may("finishedAt", Time),
    need("result", Text),
    may("evidence", Object(EVIDENCE)),
    may("statusOnly", Flag),
    may("reportedAt", Time),
    may("delivered", Object(DELIVERED)),
    need("rework", Flag),
    may("question", Text),
    may("remindedAt", Time),
    may("decide", Object(DECIDE)),
    may("answer", Text),
    may("answeredBy", AnsweredBy),
    may("budgets", Object(BUDGETS)),
    may("cards", Texts),
    may("continuation", Object(CONTINUATION)),
    may("guard", Object(GUARD)),
    may("carrying", Texts),
    may("approved", Flag),
    may("batchKey", Text),
    may("fanOut", Text),
    need("version", Version),
];

fn whole(number: &Number) -> Option<Number> {
    if number.is_i64() || number.is_u64() {
        return Some(number.clone());
    }
    let float = number.as_f64()?;
    (float.fract() == 0.0 && float.abs() < 9.0e15).then(|| Number::from(float as i64))
}

fn object(value: &Value, fields: &[Field], at: &str) -> Result<Value, String> {
    let Value::Object(given) = value else {
        return Err(format!("{at} is not an object"));
    };
    let mut out = Map::new();
    for Field(name, kind, required) in fields {
        match given.get(*name) {
            None if *required => return Err(format!("{at}.{name} is missing")),
            None => {}
            Some(inner) => {
                out.insert(
                    (*name).to_owned(),
                    check(inner, *kind, &format!("{at}.{name}"))?,
                );
            }
        }
    }
    Ok(Value::Object(out))
}

fn check(value: &Value, kind: Kind, at: &str) -> Result<Value, String> {
    let bad = || format!("{at} does not match the record schema");
    match kind {
        Text => value.is_string().then(|| value.clone()).ok_or_else(bad),
        Named => value
            .as_str()
            .filter(|text| !text.is_empty())
            .map(|_| value.clone())
            .ok_or_else(bad),
        Count => match value {
            Value::Number(number) => whole(number)
                .filter(|number| number.as_i64().is_some_and(|n| n >= 0) || number.is_u64())
                .map(Value::Number)
                .ok_or_else(bad),
            _ => Err(bad()),
        },
        Time => value.is_number().then(|| value.clone()).ok_or_else(bad),
        Flag => value.is_boolean().then(|| value.clone()).ok_or_else(bad),
        Words(words) => value
            .as_str()
            .filter(|text| words.contains(text))
            .map(|_| value.clone())
            .ok_or_else(bad),
        Texts => match value {
            Value::Array(items) if items.iter().all(Value::is_string) => Ok(value.clone()),
            _ => Err(bad()),
        },
        Object(fields) => object(value, fields, at),
        Destination => {
            let destination = object(value, DESTINATION, at)?;
            let empty = destination["threadId"] == "";
            if empty && destination["kind"] != "standing_thread" {
                return Err(bad());
            }
            Ok(destination)
        }
        AnsweredBy => match value.get("kind").and_then(Value::as_str) {
            Some("bot") => object(
                value,
                &[need("kind", Words(&["bot"])), need("botId", Named)],
                at,
            ),
            Some("default") => object(value, &[need("kind", Words(&["default"]))], at),
            _ => Err(bad()),
        },
        Version => (value == &Value::from(1))
            .then(|| value.clone())
            .ok_or_else(bad),
    }
}

/// What Node's read makes of a stored row: the keys the schema names, in its order; anything else is refused or dropped.
pub fn read(text: &str, id: &str) -> Result<Rec, String> {
    let parsed: Value = serde_json::from_str(text)
        .map_err(|_| format!("runtime.db: assignment {id} holds invalid JSON"))?;
    match object(&parsed, ASSIGNMENT, "record") {
        Ok(Value::Object(row)) => Ok(row),
        Ok(_) => unreachable!("an object is built from an object"),
        Err(reason) => Err(format!(
            "runtime.db: assignment {id} does not match the record schema: {reason}"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::read;
    use serde_json::json;

    fn row() -> serde_json::Value {
        json!({
            "version": 1, "extra": true, "id": "a", "rootId": "a", "depth": 0,
            "origin": {"kind": "person", "source": "peer"},
            "requester": {"kind": "person", "threadId": "t", "chief": false},
            "assignee": {"botId": "b", "destination": {"kind": "standing_thread", "threadId": "t"}},
            "mode": "work", "reply": "poll", "brief": "x", "status": "queued", "level": "ask",
            "levelSource": "own", "executions": 0, "restarts": 0, "createdAt": 1, "lastActivityAt": 1,
            "result": "", "rework": false
        })
    }

    #[test]
    fn a_row_read_is_the_row_read_again_and_loses_what_the_schema_does_not_name() {
        let first = read(&row().to_string(), "a").unwrap();
        assert!(!first.contains_key("extra"));
        let again = read(&serde_json::to_string(&first).unwrap(), "a").unwrap();
        assert_eq!(first, again);
        assert_eq!(
            serde_json::to_string(&first).unwrap(),
            serde_json::to_string(&again).unwrap()
        );
    }

    #[test]
    fn a_row_of_another_version_or_without_a_thread_is_refused() {
        let mut other = row();
        other["version"] = json!(2);
        assert!(read(&other.to_string(), "a").is_err());
        let mut bare = row();
        bare["assignee"]["destination"] = json!({"kind": "work_thread", "threadId": ""});
        assert!(read(&bare.to_string(), "a").is_err());
        assert!(read("not json", "a").is_err());
    }
}
