use super::{RunningTurn, control::ActiveTurns};
use crate::workspace::{OrderedState, audit};
use omb_backend::{engine::claude_stream::EngineControl, template_privacy::redact_credentials};
use serde::{
    Deserialize, Deserializer,
    de::{MapAccess, SeqAccess, Visitor},
};
use serde_json::{Value, json};
use std::{fmt, future::Future, io, pin::Pin, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncWrite, AsyncWriteExt},
    sync::oneshot,
    time::Sleep,
};
use uuid::Uuid;

const ASK_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const SUMMARY_MAX: usize = 200;
const QUESTION_MAX: usize = 8_000;
const ASK_USER_QUESTION_TOOL: &str = "AskUserQuestion";
const DENIED: &str = "Denied from OpenMausBot";
const REFUSED_NEXT_STEP: &str = " Tell the person in one line what you did not do, offer the simplest other way (for a file: drag it into the chat or paste its text), and say what you will deliver once you have it.";
const DENY_TIMEOUT_NOTE: &str = "OpenMausBot: nobody answered this permission request in time. Skip this action and finish what you can without it.";
const QUESTION_UNAVAILABLE: &str = "OpenMausBot could not show this question to the person. Ask in your reply instead: end it with the exact question and stop there until they answer.";
const ACTIVITY_ORDER: [&str; 4] = ["waiting-on-you", "no-signal", "working", "dead"];

pub(super) struct Vote {
    pub(super) allow: bool,
    pub(super) message: Option<String>,
    pub(super) always: bool,
    pub(super) delivered: oneshot::Sender<bool>,
}

pub(in crate::workspace) enum Asked {
    Answered,
    Stopped,
}

enum End {
    Person(Vote),
    TimedOut,
    Ended,
    Deadline,
}

pub(in crate::workspace) struct Asks {
    pub(super) turn: Arc<RunningTurn>,
    pub(super) turns: Arc<ActiveTurns>,
    pub(super) audit: Arc<audit::Audit>,
    pub(super) provider: String,
    pub(super) held: Vec<String>,
}

impl Asks {
    pub(in crate::workspace) async fn permission<W, S>(
        &self,
        control_id: &str,
        request: EngineControl,
        line: &[u8],
        engine: &mut W,
        mut stop: Pin<&mut S>,
        mut deadline: Option<Pin<&mut Sleep>>,
    ) -> io::Result<Asked>
    where
        W: AsyncWrite + Unpin,
        S: Future<Output = ()>,
    {
        let EngineControl::CanUseTool {
            tool_name: Some(tool),
            input,
            tool_use_id,
            permission_suggestions,
        } = request
        else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Claude permission request without a tool",
            ));
        };
        let input = input.unwrap_or_else(|| json!({}));
        let tool_use_id = tool_use_id.filter(|id| valid_ask_id(id));
        if tool == ASK_USER_QUESTION_TOOL {
            let reply = json!({ "behavior": "deny", "message": QUESTION_UNAVAILABLE });
            write_reply(engine, control_id, reply, tool_use_id.as_deref()).await?;
            return Ok(Asked::Answered);
        }
        let request_id = tool_use_id
            .clone()
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        let held: Vec<_> = self.held.iter().map(String::as_str).collect();
        let summary = ask_summary(&tool, &input, ordered_input(line).as_ref(), &held);
        let card = json!({
            "title": "Approval needed", "subtitle": summary, "options": ["Allow", "Deny"],
            "requestId": request_id, "requestType": "permission", "tool": tool, "allowSession": true,
        });
        let thread = &self.turn.target.thread;
        let Some(votes) = self.turns.open_ask(thread, &request_id) else {
            return Ok(Asked::Stopped);
        };
        let opened = self.open(card, &request_id, &tool, &summary).await;
        let row = match opened {
            Ok(row) => row,
            Err(cause) => {
                self.turns.close_ask(thread, &request_id);
                return Err(cause);
            }
        };
        let watched = deadline.is_none();
        let turn_deadline = async {
            match deadline.as_mut() {
                Some(deadline) => deadline.as_mut().await,
                None => std::future::pending().await,
            }
        };
        let end = tokio::select! {
            biased;
            _ = stop.as_mut() => None,
            _ = turn_deadline, if !watched => Some(End::Deadline),
            _ = tokio::time::sleep(ASK_TIMEOUT) => Some(End::TimedOut),
            vote = votes => Some(vote.map_or(End::Ended, End::Person)),
        };
        let end = match end {
            Some(End::Deadline) => {
                self.close(row, false, "system", false).await?;
                return Err(io::ErrorKind::TimedOut.into());
            }
            Some(end) => end,
            None => {
                self.close(row, false, "system", false).await?;
                return Ok(Asked::Stopped);
            }
        };
        let (reply, allow, source) = match &end {
            End::Person(vote) if vote.allow => {
                let mut reply = json!({ "behavior": "allow", "updatedInput": input });
                if vote.always
                    && let Some(suggestions) = permission_suggestions
                        .filter(|value| value.as_array().is_some_and(|rules| !rules.is_empty()))
                {
                    reply["updatedPermissions"] = suggestions;
                }
                (reply, true, "user")
            }
            End::Person(vote) => {
                let message = vote
                    .message
                    .as_deref()
                    .filter(|message| !message.is_empty())
                    .unwrap_or(DENIED);
                let message = format!("{message}{REFUSED_NEXT_STEP}");
                (
                    json!({ "behavior": "deny", "message": message }),
                    false,
                    "user",
                )
            }
            End::TimedOut => (
                json!({ "behavior": "deny", "message": DENY_TIMEOUT_NOTE }),
                false,
                "timeout",
            ),
            End::Ended | End::Deadline => {
                self.close(row, false, "system", false).await?;
                return Ok(Asked::Stopped);
            }
        };
        let frame = reply_frame(control_id, reply, tool_use_id.as_deref())?;
        let written = tokio::select! {
            biased;
            _ = stop.as_mut() => Ok(false),
            result = engine.write_all(&frame) => result.map(|()| true),
        };
        let delivered = matches!(written, Ok(true));
        let person = matches!(end, End::Person(_));
        let closed = if delivered {
            self.close(row, allow, source, person).await
        } else {
            self.close(row, false, "system", false).await
        };
        if let End::Person(vote) = end {
            let _ = vote.delivered.send(delivered && closed.is_ok());
        }
        closed?;
        if written? {
            Ok(Asked::Answered)
        } else {
            Ok(Asked::Stopped)
        }
    }

    async fn open(
        &self,
        card: Value,
        request_id: &str,
        tool: &str,
        summary: &str,
    ) -> io::Result<Value> {
        let turn = self.turn.clone();
        let audit = self.audit.clone();
        let provider = self.provider.clone();
        let request_id = request_id.to_owned();
        let tool = tool.to_owned();
        let summary = summary.to_owned();
        tokio::task::spawn_blocking(move || {
            let held = turn.conversations.writable.lease.blocking_lock();
            let row = turn.conversations.writable.messages.open_permission_card(
                &held,
                &turn.target,
                &turn.turn_id,
                &turn.request_id,
                card,
            )?;
            record(&turn, &audit, &row, "card-shown", "no-grant");
            let mut state = turn
                .conversations
                .app
                .workspace
                .state
                .lock()
                .expect("workspace lock");
            turn.publish_runtime(
                &mut state,
                &provider,
                &turn.created_at,
                json!({
                    "type": "request.opened", "requestId": request_id, "requestType": "permission",
                    "tool": tool, "summary": summary, "allowSession": true,
                }),
            );
            set_waiting(&turn, &mut state, true);
            turn.message(&mut state, "message", &row, &row);
            Ok(row)
        })
        .await
        .map_err(io::Error::other)?
    }

    async fn close(
        &self,
        mut row: Value,
        allow: bool,
        source: &'static str,
        person: bool,
    ) -> io::Result<()> {
        let request_id = row["card"]["requestId"]
            .as_str()
            .expect("card request ID")
            .to_owned();
        self.turns.close_ask(&self.turn.target.thread, &request_id);
        let behavior = if allow { "allow" } else { "deny" };
        row["card"]["answered"] = json!(behavior);
        row["card"]["dismissed"] = json!(source != "user");
        if source == "timeout" {
            row["card"]["expired"] = json!(true);
        }
        let turn = self.turn.clone();
        let audit = self.audit.clone();
        let provider = self.provider.clone();
        tokio::task::spawn_blocking(move || {
            let held = turn.conversations.writable.lease.blocking_lock();
            turn.conversations
                .writable
                .messages
                .settle_permission_card(&held, &turn.target.thread, &row)?;
            if person {
                record(&turn, &audit, &row, if allow { "user-approved" } else { "user-denied" }, "user");
            }
            let mut state = turn.conversations.app.workspace.state.lock().expect("workspace lock");
            turn.publish_runtime(&mut state, &provider, &turn.created_at, json!({
                "type": "request.resolved", "requestId": request_id, "behavior": behavior, "source": source,
            }));
            if source != "system" {
                set_waiting(&turn, &mut state, false);
            }
            turn.message(&mut state, "message.patch", &row, &row);
            Ok(())
        })
        .await
        .map_err(io::Error::other)?
    }
}

fn record(turn: &RunningTurn, audit: &audit::Audit, row: &Value, decision: &str, source: &str) {
    let name = {
        let state = turn
            .conversations
            .app
            .workspace
            .state
            .lock()
            .expect("workspace lock");
        state.snapshot["bots"]
            .as_array()
            .expect("projected bots")
            .iter()
            .find(|bot| bot["id"] == turn.target.bot_id)
            .and_then(|bot| bot["name"].as_str())
            .map(str::to_owned)
    };
    let saved = audit.append(audit::Journal::Decisions, |at| {
        let card = &row["card"];
        let mut entry = json!({
            "at": at, "decision": decision, "source": source,
            "threadId": turn.target.thread, "botId": turn.target.bot_id,
            "tool": card["tool"], "summary": card["subtitle"], "requestId": card["requestId"],
        });
        if let Some(name) = name {
            entry["botName"] = json!(redact_credentials(&name, &[]));
        }
        if source == "user" {
            entry["actor"] = json!({ "kind": "loopback" });
        }
        std::iter::once(entry)
    });
    if saved.is_err() {
        eprintln!("Claude dispatch: could not append an approval decision");
    }
}

fn set_waiting(turn: &RunningTurn, state: &mut OrderedState, waiting: bool) {
    let Some(bot) = turn.bot(state) else { return };
    if let Some(task) = bot["tasks"]
        .as_array_mut()
        .expect("projected tasks")
        .iter_mut()
        .find(|task| task["threadId"] == turn.target.thread)
    {
        task["busy"] = json!(true);
        task["activity"] = json!(if waiting { "waiting-on-you" } else { "working" });
    }
    let tasks = bot["tasks"].as_array().expect("projected tasks");
    let activity = ACTIVITY_ORDER
        .into_iter()
        .find(|activity| tasks.iter().any(|task| task["activity"] == *activity))
        .unwrap_or("idle");
    bot["busy"] = json!(tasks.iter().any(|task| task["busy"] == true));
    bot["activity"] = json!(activity);
    let shown = crate::workspace::writable::settings(bot);
    turn.conversations.app.workspace.publish(state, shown);
}

fn valid_ask_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

async fn write_reply<W: AsyncWrite + Unpin>(
    engine: &mut W,
    control_id: &str,
    reply: Value,
    tool_use_id: Option<&str>,
) -> io::Result<()> {
    engine
        .write_all(&reply_frame(control_id, reply, tool_use_id)?)
        .await
}

fn reply_frame(
    control_id: &str,
    mut reply: Value,
    tool_use_id: Option<&str>,
) -> io::Result<Vec<u8>> {
    if control_id.is_empty() || control_id.len() > 256 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid engine control request ID",
        ));
    }
    if let Some(id) = tool_use_id {
        reply["toolUseID"] = json!(id);
    }
    let mut line = serde_json::to_vec(&json!({
        "type": "control_response",
        "response": { "subtype": "success", "request_id": control_id, "response": reply },
    }))?;
    line.push(b'\n');
    Ok(line)
}

fn ask_summary(tool: &str, input: &Value, ordered: Option<&Ordered>, held: &[&str]) -> String {
    let cut = |text: &str, limit: usize| {
        let redacted = redact_credentials(text, held);
        utf16_prefix(js_trim(&redacted), limit).to_owned()
    };
    if let Some(fields) = input.as_object() {
        if let Some(Value::String(question)) = fields.get("question") {
            return cut(question, QUESTION_MAX);
        }
        for key in ["command", "url"] {
            if let Some(Value::String(text)) = fields.get(key) {
                return cut(text, SUMMARY_MAX);
            }
        }
        let text = match ordered {
            Some(ordered @ Ordered::Object(_)) => ordered.stringify(),
            _ => serde_json::to_string(input).unwrap_or_default(),
        };
        if text != "{}" {
            return cut(&text, SUMMARY_MAX);
        }
    }
    if tool.is_empty() {
        "tool".to_owned()
    } else {
        tool.to_owned()
    }
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(|ch: char| ch.is_whitespace() || ch == '\u{feff}')
}

fn utf16_prefix(text: &str, limit: usize) -> &str {
    let mut units = 0;
    for (index, ch) in text.char_indices() {
        units += ch.len_utf16();
        if units > limit {
            return &text[..index];
        }
    }
    text
}

fn ordered_input(line: &[u8]) -> Option<Ordered> {
    #[derive(Deserialize)]
    struct Frame {
        request: Request,
    }
    #[derive(Deserialize)]
    struct Request {
        input: Option<Ordered>,
    }
    serde_json::from_slice::<Frame>(line).ok()?.request.input
}

enum Ordered {
    Null,
    Bool(bool),
    Number(serde_json::Number),
    String(String),
    Array(Vec<Ordered>),
    Object(Vec<(String, Ordered)>),
}

impl Ordered {
    fn stringify(&self) -> String {
        let mut out = String::new();
        self.write(&mut out);
        out
    }

    fn write(&self, out: &mut String) {
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(value) => out.push_str(if *value { "true" } else { "false" }),
            Self::Number(number) => match number.as_f64() {
                Some(value) if number.is_f64() && value.fract() == 0.0 && value.abs() < 1e21 => {
                    out.push_str(&format!("{value:.0}"));
                }
                _ => out.push_str(&number.to_string()),
            },
            Self::String(text) => {
                out.push_str(&serde_json::to_string(text).expect("string encodes"));
            }
            Self::Array(items) => {
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    item.write(out);
                }
                out.push(']');
            }
            Self::Object(fields) => {
                out.push('{');
                for (index, (key, value)) in fields.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    out.push_str(&serde_json::to_string(key).expect("key encodes"));
                    out.push(':');
                    value.write(out);
                }
                out.push('}');
            }
        }
    }
}

impl<'de> Deserialize<'de> for Ordered {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct OrderedVisitor;
        impl<'de> Visitor<'de> for OrderedVisitor {
            type Value = Ordered;

            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("a JSON value")
            }
            fn visit_unit<E>(self) -> Result<Ordered, E> {
                Ok(Ordered::Null)
            }
            fn visit_none<E>(self) -> Result<Ordered, E> {
                Ok(Ordered::Null)
            }
            fn visit_bool<E>(self, value: bool) -> Result<Ordered, E> {
                Ok(Ordered::Bool(value))
            }
            fn visit_i64<E>(self, value: i64) -> Result<Ordered, E> {
                Ok(Ordered::Number(value.into()))
            }
            fn visit_u64<E>(self, value: u64) -> Result<Ordered, E> {
                Ok(Ordered::Number(value.into()))
            }
            fn visit_f64<E: serde::de::Error>(self, value: f64) -> Result<Ordered, E> {
                serde_json::Number::from_f64(value)
                    .map(Ordered::Number)
                    .ok_or_else(|| E::custom("non-finite number"))
            }
            fn visit_str<E>(self, value: &str) -> Result<Ordered, E> {
                Ok(Ordered::String(value.to_owned()))
            }
            fn visit_string<E>(self, value: String) -> Result<Ordered, E> {
                Ok(Ordered::String(value))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Ordered, A::Error> {
                let mut items = Vec::new();
                while let Some(item) = seq.next_element()? {
                    items.push(item);
                }
                Ok(Ordered::Array(items))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Ordered, A::Error> {
                let mut fields: Vec<(String, Ordered)> = Vec::new();
                while let Some((key, value)) = map.next_entry::<String, Ordered>()? {
                    match fields.iter_mut().find(|(seen, _)| *seen == key) {
                        Some(field) => field.1 = value,
                        None => fields.push((key, value)),
                    }
                }
                Ok(Ordered::Object(fields))
            }
        }
        deserializer.deserialize_any(OrderedVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_follows_node_field_order_and_limits() {
        let line = br#"{"type":"control_request","request_id":"r","request":{"subtype":"can_use_tool","tool_name":"Write","input":{"file_path":"notes.txt","content":"draft","n":1.0}}}"#;
        let input = json!({"file_path": "notes.txt", "content": "draft", "n": 1.0});
        assert_eq!(
            ask_summary("Write", &input, ordered_input(line).as_ref(), &[]),
            r#"{"file_path":"notes.txt","content":"draft","n":1}"#
        );
        assert_eq!(
            ask_summary("Bash", &json!({"command": " echo hi \n"}), None, &[]),
            "echo hi"
        );
        assert_eq!(
            ask_summary("WebFetch", &json!({"url": "https://a.example"}), None, &[]),
            "https://a.example"
        );
        assert_eq!(ask_summary("Glob", &json!({}), None, &[]), "Glob");
        assert_eq!(ask_summary("", &json!({}), None, &[]), "tool");
        let long = "é".repeat(150) + &"😀".repeat(10);
        assert_eq!(
            ask_summary("Bash", &json!({"command": long}), None, &[])
                .encode_utf16()
                .count(),
            170
        );
        let emoji = "a".repeat(199) + "😀";
        assert_eq!(
            ask_summary("Bash", &json!({"command": emoji}), None, &[]),
            "a".repeat(199)
        );
        assert_eq!(
            ask_summary(
                "Bash",
                &json!({"command": "export TOKEN=held-session-value"}),
                None,
                &["held-session-value"]
            ),
            "export TOKEN=••••••"
        );
    }

    #[test]
    fn duplicate_keys_keep_first_position_and_last_value() {
        let line = br#"{"request":{"input":{"b":1,"a":2,"b":3}}}"#;
        assert_eq!(ordered_input(line).unwrap().stringify(), r#"{"b":3,"a":2}"#);
    }

    #[test]
    fn reply_carries_only_a_valid_tool_use_id() {
        let frame =
            reply_frame("control-1", json!({"behavior": "allow"}), Some("toolu_1")).unwrap();
        let parsed: Value = serde_json::from_slice(&frame).unwrap();
        assert_eq!(parsed["response"]["response"]["toolUseID"], "toolu_1");
        assert_eq!(parsed["response"]["request_id"], "control-1");
        assert!(reply_frame("", json!({}), None).is_err());
        assert!(!valid_ask_id("bad id!"));
        assert!(!valid_ask_id(&"x".repeat(129)));
        assert!(valid_ask_id("toolu_01-AB"));
    }
}
