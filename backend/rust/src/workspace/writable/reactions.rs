use super::{ConversationWrites, Gate};
use crate::workspace::phone_history::{Needs, no_route, phone, read_limited};
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::post};
use omb_backend::workspace_lease::WorkspaceLease;
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::io;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};

const BODY_LIMIT: usize = 1_000_000;

/// Pinned Node's `REACTIONS` (packages/phone-protocol/src/reactions.ts), in the order clients show them.
const REACTIONS: [&str; 6] = ["👍", "👎", "❤️", "😂", "🎉", "👀"];

/// Pinned Node's `workspaceReactor` for a caller on this computer: the desktop app or a paired phone.
const HERE: &str = "user";

pub(in crate::workspace) fn router(writes: ConversationWrites) -> Router {
    Router::new()
        .route(
            "/api/threads/{id}/messages/{message_id}/reactions",
            post(react),
        )
        .with_state(writes)
}

fn refuse(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

fn word(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}')
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0),
        Some(_) => true,
    }
}

/// Pinned Node's `normalizeReaction`: the emoji in any skin tone or presentation, or Slack's name for it.
fn normalize(raw: Option<&Value>) -> Option<&'static str> {
    static SLACK_NAME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^:?([a-z0-9_+-]+)(?:::skin-tone-[2-6])?:?$").expect("slack name")
    });
    let raw = raw?.as_str()?;
    if raw.encode_utf16().count() > 64 {
        return None;
    }
    let value = js_trim(raw);
    let lower = value.to_lowercase();
    if let Some(name) = SLACK_NAME.captures(&lower).and_then(|found| found.get(1)) {
        return match name.as_str() {
            "+1" | "thumbsup" => Some(REACTIONS[0]),
            "-1" | "thumbsdown" => Some(REACTIONS[1]),
            "heart" => Some(REACTIONS[2]),
            "joy" => Some(REACTIONS[3]),
            "tada" => Some(REACTIONS[4]),
            "eyes" => Some(REACTIONS[5]),
            _ => None,
        };
    }
    let bare = without_variants(value);
    REACTIONS
        .into_iter()
        .find(|reaction| without_variants(reaction) == bare)
}

fn without_variants(text: &str) -> String {
    text.chars()
        .filter(|c| !matches!(c, '\u{1F3FB}'..='\u{1F3FF}' | '\u{FE0F}'))
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Answer {
    Yes,
    No,
}

fn answer_of(emoji: &str) -> Option<Answer> {
    match emoji {
        "👍" => Some(Answer::Yes),
        "👎" => Some(Answer::No),
        _ => None,
    }
}

/// Pinned Node's `liveCardKind` is not null.
fn live_card(card: &Value) -> bool {
    truthy(card.get("requestId"))
        && !truthy(card.get("answered"))
        && !truthy(card.get("dismissed"))
        && !truthy(card.get("expired"))
}

/// Pinned Node's `cardReply` is not null: what a 👍 or 👎 would answer on an open card.
fn card_answers(card: &Value, answer: Answer) -> bool {
    static YES: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i-u)^(yes|yeah|yep|yup|sure|ok|okay|go ahead|do it|allow|approve|approved|fine|please do)\b")
            .expect("yes pattern")
    });
    static NO: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i-u)^(no|nope|don'?t|do not|stop|deny|denied|cancel|never|skip it)\b")
            .expect("no pattern")
    });
    const REVIEW: [&str; 9] = [
        "skillRequest",
        "skillBatch",
        "routineRequest",
        "profileRequest",
        "modelRequest",
        "teamSetupRequest",
        "mcpRequest",
        "quotaSwitch",
        "lendingLift",
    ];
    if REVIEW.iter().any(|field| truthy(card.get(*field))) {
        return false;
    }
    if truthy(card.get("tool")) {
        return true;
    }
    let said = match answer {
        Answer::Yes => &*YES,
        Answer::No => &*NO,
    };
    let empty = |list: Option<&Value>| list.and_then(Value::as_array).is_none_or(Vec::is_empty);
    let Some(questions) = card
        .get("questionRequest")
        .filter(|request| truthy(Some(*request)))
        .and_then(|request| request.get("questions"))
        .filter(|questions| truthy(Some(*questions)))
    else {
        let options = card.get("options");
        return empty(options)
            || options
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .any(|option| option.as_str().is_some_and(|label| said.is_match(label)));
    };
    let Some([only]) = questions.as_array().map(Vec::as_slice) else {
        return false;
    };
    if truthy(only.get("multiSelect")) {
        return false;
    }
    let options = only.get("options");
    empty(options)
        || options
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .any(|option| {
                option["label"]
                    .as_str()
                    .is_some_and(|label| said.is_match(label))
            })
}

/// Pinned Node's `reactionSendPrefix`: the sendId every answer a reaction passed on starts with.
fn send_prefix(thread: &str, message: &str, by: &str) -> String {
    let key = serde_json::to_string(&[thread, message, by]).expect("string array");
    let digest = Sha256::digest(key.as_bytes());
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("reaction-{}-", &hex[..32])
}

/// What the reaction does past being stored.
#[derive(Debug, PartialEq, Eq)]
enum Delivery {
    Done(&'static str),
    /// Pinned Node hands it to the bot: a card answer, or a 👍 as the person's reply, which starts or queues a turn.
    NeedsBot(&'static str),
}

const CARD_GAP: &str =
    "Answering a card with a reaction isn't available on this server yet. Answer it on the card.";
const REPLY_GAP: &str = "A 👍 that replies to the bot isn't available on this server yet. Send your reply as a message.";
const SESSION_GAP: &str = "Reactions from a signed-in session aren't available on this server yet.";

/// Pinned Node's `deliver` for a reaction set by someone here (`inboxAnswer` is null for them), up to the point a bot
/// would be asked.
fn delivery(target: &Value, emoji: &str, room: bool, latest_sent: Option<&str>) -> Delivery {
    let Some(answer) = answer_of(emoji) else {
        return Delivery::Done("noted");
    };
    if live_card(&target["card"]) {
        if room || !card_answers(&target["card"], answer) {
            return Delivery::Done("none");
        }
        return Delivery::NeedsBot(CARD_GAP);
    }
    let kind = target["kind"].as_str();
    let text = target["text"].as_str().map(js_trim).unwrap_or_default();
    if !matches!(kind, Some("text" | "widget")) || text.is_empty() || latest_sent == Some(emoji) {
        return Delivery::Done("none");
    }
    match answer {
        Answer::No => Delivery::Done("noted"),
        Answer::Yes => Delivery::NeedsBot(REPLY_GAP),
    }
}

/// The reaction the person's tap leaves (pinned Node's `write`): `on` sets or clears `emoji`; absent, a second tap of
/// the same emoji clears it.
fn next_reaction<'a>(
    previous: Option<&'a str>,
    emoji: &'a str,
    on: Option<bool>,
) -> Option<&'a str> {
    let kept = if previous == Some(emoji) {
        None
    } else {
        previous
    };
    if on == Some(true) || (on.is_none() && previous != Some(emoji)) {
        Some(emoji)
    } else {
        kept
    }
}

/// Each reaction set is stamped later than any before it (pinned Node's `stamp`).
fn stamp() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or_default();
    let previous = LAST
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |last| {
            Some(now.max(last + 1))
        })
        .expect("always updated");
    now.max(previous + 1)
}

/// The row with `by`'s reaction replaced (pinned Node's `setReaction`); the field goes when no reaction is left.
fn with_reaction(row: &Value, by: &str, entry: Option<Value>) -> Value {
    let mut row = row.clone();
    let mut next: Vec<Value> = row["reactions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|reaction| reaction["by"] != by)
        .cloned()
        .collect();
    next.extend(entry);
    let fields = row.as_object_mut().expect("stored row");
    if next.is_empty() {
        fields.shift_remove("reactions");
    } else {
        fields.insert("reactions".into(), Value::Array(next));
    }
    row
}

enum Outcome {
    Missing,
    Unchanged(Value),
    NotHere(&'static str),
    Saved(Value, &'static str),
}

async fn react(
    State(writes): State<ConversationWrites>,
    Path((thread, message)): Path<(String, String)>,
    request: Request,
) -> Response {
    if !word(&thread) || !word(&message) {
        return no_route(&writes.app.desktop, &request);
    }
    if request
        .extensions()
        .get::<crate::workspace::CompanionRead>()
        .is_none()
    {
        match phone(&writes.app.desktop, request.headers(), Needs::Client) {
            Err(refusal) => return *refusal,
            Ok(Some(_)) => return refuse(StatusCode::NOT_IMPLEMENTED, SESSION_GAP),
            Ok(None) => {
                if let Err(refusal) = writes
                    .app
                    .desktop
                    .authorize_fixture_mutation(request.headers())
                {
                    return crate::protocol::refusal_response(refusal);
                }
            }
        }
    }
    let bytes = match read_limited(request.into_body(), BODY_LIMIT).await {
        Ok(bytes) => bytes,
        Err(response) => return *response,
    };
    let body: Value = if bytes.is_empty() {
        json!({})
    } else {
        match omb_backend::json_input::from_slice(&bytes) {
            Ok(body) => body,
            Err(_) => return refuse(StatusCode::BAD_REQUEST, "invalid JSON body"),
        }
    };
    let Some(emoji) = normalize(body.get("emoji")) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            &format!("emoji must be one of {}", REACTIONS.join(" ")),
        );
    };
    let on = match body.get("on") {
        None => None,
        Some(Value::Bool(on)) => Some(*on),
        Some(_) => return refuse(StatusCode::BAD_REQUEST, "on must be true or false"),
    };
    let Some(slot) = writes.slot() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        writes
            .with_lease(Gate::Write, |lease| {
                persist(&writes, lease, &thread, &message, emoji, on)
            })
            .unwrap_or_else(|| StatusCode::SERVICE_UNAVAILABLE.into_response())
    })
    .await
    .unwrap_or_else(|_| failed())
}

fn failed() -> Response {
    refuse(
        StatusCode::INTERNAL_SERVER_ERROR,
        "couldn't save that reaction",
    )
}

/// Who a reaction on a thread can reach (pinned Node's `recipient`): in a room, the member whose line it is; else the
/// bot whose conversation it is.
struct Owners {
    room: bool,
    bot_thread: bool,
    bots: std::collections::HashSet<String>,
}

impl Owners {
    fn of(snapshot: &Map<String, Value>, thread: &str) -> Self {
        let holds = |owner: &Value| {
            owner["threadId"] == thread
                || owner["tasks"]
                    .as_array()
                    .is_some_and(|tasks| tasks.iter().any(|task| task["threadId"] == thread))
        };
        let bots = snapshot
            .get("bots")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        Self {
            room: snapshot
                .get("groups")
                .and_then(Value::as_array)
                .is_some_and(|groups| groups.iter().any(holds)),
            bot_thread: bots.iter().any(holds),
            bots: bots
                .iter()
                .filter_map(|bot| bot["id"].as_str().map(str::to_owned))
                .collect(),
        }
    }

    fn reached(&self, target: &Value) -> bool {
        if target["role"] != "bot" {
            return false;
        }
        if self.room {
            target["from"]["botId"]
                .as_str()
                .is_some_and(|id| self.bots.contains(id))
        } else {
            self.bot_thread
        }
    }
}

fn persist(
    writes: &ConversationWrites,
    lease: &WorkspaceLease,
    thread: &str,
    message: &str,
    emoji: &'static str,
    on: Option<bool>,
) -> Response {
    match writes.history.contains_message(thread, message) {
        Ok(true) => {}
        Ok(false) => return refuse(StatusCode::NOT_FOUND, "no such message"),
        Err(cause) => {
            eprintln!("reaction could not read the conversation: {cause}");
            return failed();
        }
    }
    let owners = {
        let state = writes.app.workspace.state.lock().expect("workspace lock");
        Owners::of(&state.snapshot, thread)
    };
    let outcome = writes.writable.messages().write(lease, |tx| {
        let Some(target) = stored_row(tx, thread, message)? else {
            return Ok(Outcome::Missing);
        };
        let previous = target["reactions"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|reaction| reaction["by"] == HERE)
            .and_then(|reaction| reaction["emoji"].as_str())
            .map(str::to_owned);
        let next = next_reaction(previous.as_deref(), emoji, on);
        if next == previous.as_deref() {
            return Ok(Outcome::Unchanged(target));
        }
        let delivery = match next {
            Some(next) if owners.reached(&target) => {
                let latest = latest_answer(tx, thread, message)?;
                delivery(&target, next, owners.room, latest.as_deref())
            }
            _ => Delivery::Done("none"),
        };
        let delivery = match delivery {
            Delivery::NeedsBot(gap) => return Ok(Outcome::NotHere(gap)),
            Delivery::Done(delivery) => delivery,
        };
        let entry = next.map(|next| json!({ "emoji": next, "by": HERE, "at": stamp() }));
        let row = with_reaction(&target, HERE, entry);
        tx.execute(
            "UPDATE messages SET json = ?3 WHERE thread_id = ?1 AND id = ?2",
            params![thread, message, row.to_string()],
        )
        .map_err(io::Error::other)?;
        Ok(Outcome::Saved(row, delivery))
    });
    match outcome {
        Ok(Outcome::Missing) => refuse(StatusCode::NOT_FOUND, "no such message"),
        Ok(Outcome::NotHere(gap)) => refuse(StatusCode::NOT_IMPLEMENTED, gap),
        Ok(Outcome::Unchanged(row)) => (
            StatusCode::OK,
            Json(json!({ "message": row, "delivery": "none" })),
        )
            .into_response(),
        Ok(Outcome::Saved(row, delivery)) => {
            publish(writes, thread, &row);
            (
                StatusCode::OK,
                Json(json!({ "message": row, "delivery": delivery })),
            )
                .into_response()
        }
        Err(cause) => {
            eprintln!("reaction could not be saved: {cause}");
            failed()
        }
    }
}

pub(super) fn stored_row(tx: &Connection, thread: &str, id: &str) -> io::Result<Option<Value>> {
    let raw = tx
        .query_row(
            "SELECT json FROM messages WHERE thread_id = ?1 AND id = ?2",
            params![thread, id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(io::Error::other)?;
    let Some(raw) = raw else {
        return Ok(None);
    };
    let row: Value = serde_json::from_str(&raw)?;
    Ok(row.is_object().then_some(row))
}

/// The reaction behind the newest answer a reaction of the person's on this message passed on (pinned Node's
/// `answersSent(...).latest`).
fn latest_answer(tx: &Connection, thread: &str, message: &str) -> io::Result<Option<String>> {
    let prefix = send_prefix(thread, message, HERE);
    let raw = tx
        .query_row(
            "SELECT json FROM messages WHERE thread_id = ?1 AND json_valid(json) \
             AND json_type(json, '$.sendId') = 'text' \
             AND substr(json_extract(json, '$.sendId'), 1, length(?2)) = ?2 \
             ORDER BY rowid DESC LIMIT 1",
            params![thread, prefix],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(io::Error::other)?;
    Ok(raw
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|row| row["reaction"].as_str().map(str::to_owned)))
}

pub(super) fn publish(writes: &ConversationWrites, thread: &str, row: &Value) {
    let workspace = &writes.app.workspace;
    let mut state = workspace.state.lock().expect("workspace lock");
    for owners in ["bots", "groups"] {
        if let Some(shown) = state.snapshot[owners]
            .as_array_mut()
            .into_iter()
            .flatten()
            .filter(|owner| owner["threadId"] == thread)
            .filter_map(|owner| owner["messages"].as_array_mut())
            .flatten()
            .find(|shown| shown["id"] == row["id"])
        {
            *shown = row.clone();
        }
    }
    workspace.publish_frame(
        &mut state,
        "message.patch",
        json!({ "threadId": thread, "message": row }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reactions_are_read_as_pinned_node_reads_them() {
        let read = |raw: Value| normalize(Some(&raw));
        assert_eq!(read(json!("👍")), Some("👍"));
        assert_eq!(read(json!("  👍🏽 ")), Some("👍"));
        assert_eq!(read(json!("❤")), Some("❤️"));
        assert_eq!(read(json!("❤️")), Some("❤️"));
        assert_eq!(read(json!(":+1::skin-tone-3:")), Some("👍"));
        assert_eq!(read(json!("THUMBSDOWN")), Some("👎"));
        assert_eq!(read(json!(":tada:")), Some("🎉"));
        assert_eq!(read(json!("constructor")), None);
        assert_eq!(read(json!("🔥")), None);
        assert_eq!(read(json!(1)), None);
        assert_eq!(read(json!(format!("{}👍", " ".repeat(63)))), None);
        assert_eq!(normalize(None), None);
    }

    #[test]
    fn a_second_tap_clears_and_on_sets_or_clears() {
        assert_eq!(next_reaction(None, "👍", None), Some("👍"));
        assert_eq!(next_reaction(Some("👍"), "👍", None), None);
        assert_eq!(next_reaction(Some("👀"), "👍", None), Some("👍"));
        assert_eq!(next_reaction(Some("👍"), "👍", Some(true)), Some("👍"));
        assert_eq!(next_reaction(Some("👍"), "👍", Some(false)), None);
        assert_eq!(next_reaction(Some("👀"), "👍", Some(false)), Some("👀"));
        assert_eq!(next_reaction(None, "👍", Some(false)), None);
    }

    #[test]
    fn only_what_reaches_a_bot_is_left_out() {
        let line = json!({ "id": "m", "role": "bot", "kind": "text", "text": "Shall I?" });
        assert_eq!(delivery(&line, "❤️", false, None), Delivery::Done("noted"));
        assert_eq!(delivery(&line, "👎", false, None), Delivery::Done("noted"));
        assert_eq!(
            delivery(&line, "👍", false, None),
            Delivery::NeedsBot(REPLY_GAP)
        );
        assert_eq!(
            delivery(&line, "👍", false, Some("👍")),
            Delivery::Done("none")
        );
        assert_eq!(
            delivery(&line, "👎", false, Some("👎")),
            Delivery::Done("none")
        );
        let blank = json!({ "role": "bot", "kind": "text", "text": "  " });
        assert_eq!(delivery(&blank, "👍", false, None), Delivery::Done("none"));
        let activity = json!({ "role": "bot", "kind": "activity" });
        assert_eq!(
            delivery(&activity, "👍", false, None),
            Delivery::Done("none")
        );

        let approval = json!({ "kind": "options", "card": { "requestId": "r", "tool": "Bash", "options": [] } });
        assert_eq!(
            delivery(&approval, "👍", false, None),
            Delivery::NeedsBot(CARD_GAP)
        );
        assert_eq!(
            delivery(&approval, "👎", false, None),
            Delivery::NeedsBot(CARD_GAP)
        );
        assert_eq!(
            delivery(&approval, "👍", true, None),
            Delivery::Done("none")
        );
        assert_eq!(
            delivery(&approval, "🎉", false, None),
            Delivery::Done("noted")
        );
        let answered = json!({ "kind": "options", "card": { "requestId": "r", "tool": "Bash", "answered": "allow" } });
        assert_eq!(
            delivery(&answered, "👍", false, None),
            Delivery::Done("none")
        );
        let review = json!({ "kind": "options", "card": { "requestId": "r", "skillRequest": {} } });
        assert_eq!(delivery(&review, "👍", false, None), Delivery::Done("none"));
        let choice =
            json!({ "kind": "options", "card": { "requestId": "r", "options": ["Red", "Blue"] } });
        assert_eq!(delivery(&choice, "👍", false, None), Delivery::Done("none"));
        let yes = json!({ "kind": "options", "card": { "requestId": "r", "options": ["Okay, go", "Not now"] } });
        assert_eq!(
            delivery(&yes, "👍", false, None),
            Delivery::NeedsBot(CARD_GAP)
        );
        assert_eq!(delivery(&yes, "👎", false, None), Delivery::Done("none"));
        let asked = json!({ "kind": "options", "card": { "requestId": "r", "options": [],
            "questionRequest": { "questions": [{ "question": "Go?", "multiSelect": false, "options": [] }] } } });
        assert_eq!(
            delivery(&asked, "👎", false, None),
            Delivery::NeedsBot(CARD_GAP)
        );
        let many = json!({ "kind": "options", "card": { "requestId": "r", "options": [],
            "questionRequest": { "questions": [{ "options": [] }, { "options": [] }] } } });
        assert_eq!(delivery(&many, "👍", false, None), Delivery::Done("none"));
    }

    #[test]
    fn the_answer_prefix_matches_pinned_node() {
        let prefix = send_prefix("t1", "m1", "user");
        let digest = Sha256::digest(br#"["t1","m1","user"]"#);
        let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(prefix, format!("reaction-{}-", &hex[..32]));
    }

    #[test]
    fn a_reaction_replaces_only_its_own_and_the_field_goes_when_empty() {
        let row = json!({ "id": "m", "text": "hi", "reactions": [
            { "emoji": "👀", "by": "p_other", "name": "Ana", "at": 1 },
            { "emoji": "👍", "by": "user", "at": 2 },
        ], "card": null });
        let set = with_reaction(
            &row,
            "user",
            Some(json!({ "emoji": "🎉", "by": "user", "at": 3 })),
        );
        assert_eq!(
            set["reactions"],
            json!([
                { "emoji": "👀", "by": "p_other", "name": "Ana", "at": 1 },
                { "emoji": "🎉", "by": "user", "at": 3 },
            ])
        );
        let keys: Vec<&String> = set.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["id", "text", "reactions", "card"]);
        let alone = json!({ "id": "m", "reactions": [{ "emoji": "👍", "by": "user", "at": 2 }], "text": "hi" });
        let cleared = with_reaction(&alone, "user", None);
        assert_eq!(cleared, json!({ "id": "m", "text": "hi" }));
        let keys: Vec<&String> = cleared.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["id", "text"]);
        let fresh = with_reaction(
            &json!({ "id": "m" }),
            "user",
            Some(json!({ "emoji": "👍", "by": "user", "at": 4 })),
        );
        assert_eq!(
            fresh,
            json!({ "id": "m", "reactions": [{ "emoji": "👍", "by": "user", "at": 4 }] })
        );
    }

    #[test]
    fn stamps_only_move_forward() {
        let first = stamp();
        let second = stamp();
        assert!(second > first);
    }

    #[test]
    fn a_room_line_reaches_only_its_own_bot() {
        let snapshot = json!({
            "bots": [{ "id": "b1", "threadId": "t-bot", "tasks": [{ "threadId": "t-task" }] }],
            "groups": [{ "id": "g1", "threadId": "t-room", "tasks": [] }],
        });
        let bot_line = json!({ "role": "bot" });
        let reached = |thread: &str, line: &Value| {
            let owners = Owners::of(snapshot.as_object().expect("object"), thread);
            (owners.room, owners.reached(line))
        };
        assert_eq!(reached("t-bot", &bot_line), (false, true));
        assert_eq!(reached("t-task", &bot_line), (false, true));
        assert_eq!(reached("t-gone", &bot_line), (false, false));
        assert_eq!(reached("t-bot", &json!({ "role": "user" })), (false, false));
        assert_eq!(reached("t-room", &bot_line), (true, false));
        let member = json!({ "role": "bot", "from": { "botId": "b1" } });
        assert_eq!(reached("t-room", &member), (true, true));
        let stranger = json!({ "role": "bot", "from": { "botId": "b9" } });
        assert_eq!(reached("t-room", &stranger), (true, false));
    }
}
