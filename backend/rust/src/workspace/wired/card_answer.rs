use axum::http::Extensions;
use serde_json::{Value, json};

use super::skills::WorkspaceSkills;
use crate::standalone_sessions::SessionCaller;

const OUTSIDE: &str = "Only a workspace admin can save what came in from outside.";
const TEAM_MEMORY: &str = "Only a workspace admin can review shared team memory.";
const ONLY_THE_PERSON: &str = "Only the person who started this conversation or sent this request, or a workspace admin, can answer this card.";

/// Who a request is from, as the gate read it: the owner's own, or a signed-in session.
#[derive(Clone)]
pub(super) enum Caller {
    Owner,
    Session(SessionCaller),
}

impl Caller {
    pub(super) fn of(extensions: &Extensions) -> Self {
        extensions.get::<Self>().cloned().unwrap_or(Self::Owner)
    }
}

fn truthy(value: &Value) -> bool {
    !matches!(value, Value::Null | Value::Bool(false)) && value.as_str() != Some("")
}

fn starter(skills: &WorkspaceSkills, thread: &str) -> Option<String> {
    let file: Value = omb_backend::json_input::from_slice(
        &std::fs::read(skills.directory.join("thread-starters.json")).ok()?,
    )
    .ok()?;
    let person = file.as_object()?.get(thread)?.as_str()?;
    let word = |text: &str| {
        text.chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
    };
    (!thread.is_empty()
        && thread.chars().count() <= 128
        && word(thread)
        && person.len() == 24
        && person.starts_with("p_")
        && word(&person[2..]))
    .then(|| person.to_owned())
}

/// `cardRequesterKey`: who sent the line that the card answers.
fn requester(messages: &[Value], request_id: &str) -> Option<String> {
    let index = messages
        .iter()
        .position(|message| message["card"]["requestId"] == request_id)?;
    let card = &messages[index];
    let line = match card["card"]["requestMessageId"]
        .as_str()
        .filter(|id| !id.is_empty())
    {
        Some(id) => messages.iter().find(|message| message["id"] == id),
        None => messages[..index]
            .iter()
            .rev()
            .find(|message| message["role"] == "user"),
    }?;
    (line["role"] == "user" && !truthy(&line["peerAsk"]))
        .then(|| line["sender"]["id"].as_str().map(str::to_owned))
        .flatten()
}

/// `cardAnswerRefusal` for a card answered as `allow`. With shared membership a session that is not an admin may answer
/// only a thread it started or a request it sent; where this server cannot tell, it refuses.
pub(super) fn refusal(
    skills: &WorkspaceSkills,
    caller: &Caller,
    thread: &str,
    request_id: &str,
) -> Option<String> {
    let Caller::Session(session) = caller else {
        return None;
    };
    let messages = skills
        .workspace
        .upgrade()
        .and_then(|workspace| {
            workspace
                .writes
                .get()
                .map(|writes| writes.history.full(thread).map(|page| page.messages))
        })
        .and_then(Result::ok)
        .unwrap_or_default();
    if !session.admin
        && let Some(card) = messages
            .iter()
            .find(|message| {
                message["card"]["requestId"] == request_id
                    && (truthy(&message["card"]["teamMemoryRequest"])
                        || truthy(&message["card"]["outsideWrite"]))
            })
            .map(|message| &message["card"])
    {
        return Some(
            if truthy(&card["outsideWrite"]) {
                OUTSIDE
            } else {
                TEAM_MEMORY
            }
            .to_owned(),
        );
    }
    if session.admin || !skills.shared_membership(&skills.config()) {
        return None;
    }
    let known: Vec<String> = [starter(skills, thread), requester(&messages, request_id)]
        .into_iter()
        .flatten()
        .collect();
    (!known.is_empty() && !known.contains(&session.person)).then(|| ONLY_THE_PERSON.to_owned())
}

/// `decisionActorFor`.
pub(super) fn actor(caller: &Caller) -> Value {
    match caller {
        Caller::Owner => json!({ "kind": "loopback" }),
        Caller::Session(session) => {
            let mut actor =
                json!({ "kind": "session", "sessionId": session.id, "label": session.label });
            if let Some(email) = &session.email {
                actor["email"] = json!(email);
            }
            if let Some(user) = session
                .user_id
                .as_ref()
                .filter(|user| !user.starts_with("portal:"))
            {
                actor["userId"] = json!(user);
            }
            actor
        }
    }
}
