//! The agents tools that write rooms, `post_to_room` and `manage_room`, in pinned Node's words (`drivers/agents-call.ts`).

use serde_json::{Map, Value, json};

use super::agents_call::{Answer, js_string, truthy};
use super::json::Json;
use super::thread_tools::{Env, from, post, refused, said};
use crate::js_data::trim;

pub(super) const TOOLS: [&str; 2] = ["post_to_room", "manage_room"];

/// `called` is the name the model used: `create_room` is `manage_room` with action create.
pub(super) async fn call(
    called: &str,
    name: &str,
    arguments: &Json,
    env: Env<'_>,
) -> Result<Answer, String> {
    if name == "post_to_room" {
        return post_to_room(arguments, env).await;
    }
    let creates = arguments.get("action").and_then(Json::as_str) == Some("create");
    if called == "create_room" || creates {
        create(arguments, env).await
    } else {
        manage(arguments, env).await
    }
}

async fn post_to_room(arguments: &Json, env: Env<'_>) -> Result<Answer, String> {
    let (room, message) = (said(arguments, "group_id"), said(arguments, "message"));
    if room.is_empty() || message.is_empty() {
        return refused("post_to_room needs group_id (from list_rooms) and message.");
    }
    let mut body = from(env);
    body.insert("groupId".into(), json!(room));
    body.insert("message".into(), json!(message));
    body.insert(
        "attachVoiceNote".into(),
        json!(matches!(
            arguments.get("attach_voice_note"),
            Some(Json::Bool(true))
        )),
    );
    if let Some(picks) = arguments.get("mention_ids") {
        body.insert(
            "mentionIds".into(),
            serde_json::to_value(picks).unwrap_or_default(),
        );
    }
    let answer = post(env, "/api/internal/post-to-room", body).await?;
    let room = match answer.get("roomName") {
        None | Some(Value::Null) => "the room".to_owned(),
        name => js_string(name),
    };
    let voice = if truthy(answer.get("attachedVoiceNote")) {
        " with the voice note attached"
    } else {
        ""
    };
    Ok((
        format!(
            "Posted in {room}{voice}. Nobody's turn was started, so expect no reply — tell the user it is posted."
        ),
        false,
    ))
}

fn members(arguments: &Json) -> Option<Vec<String>> {
    let Some(Json::Array(ids)) = arguments.get("member_bot_ids") else {
        return None;
    };
    Some(
        ids.iter()
            .map(|id| trim(&id.js_string()).to_owned())
            .filter(|id| !id.is_empty())
            .collect(),
    )
}

fn insert_text(body: &mut Map<String, Value>, key: &str, value: Option<&Json>) {
    if let Some(text) = value.and_then(Json::as_str) {
        body.insert(key.into(), json!(trim(text)));
    }
}

async fn create(arguments: &Json, env: Env<'_>) -> Result<Answer, String> {
    if arguments.get("section").is_some() {
        return refused("A room you create stays in your own department; ask the user to move it.");
    }
    let name = said(arguments, "name");
    if name.is_empty() {
        return refused("manage_room action=create needs a room name.");
    }
    let members = members(arguments).unwrap_or_default();
    if members.is_empty() {
        return refused("manage_room action=create needs at least one bot ID in member_bot_ids.");
    }
    let mut body = from(env);
    body.insert("name".into(), json!(name));
    body.insert("memberIds".into(), json!(members));
    insert_text(&mut body, "bulletin", arguments.get("bulletin"));
    let answer = post(env, "/api/internal/create-room", body).await?;
    Ok((
        format!(
            "Created room “{}” in section “{}” [id: {}] with {} members.",
            js_string(answer.get("name")),
            js_string(answer.get("section")),
            js_string(answer.get("id")),
            js_string(answer.get("memberCount"))
        ),
        false,
    ))
}

async fn manage(arguments: &Json, env: Env<'_>) -> Result<Answer, String> {
    let action = said(arguments, "action");
    if arguments.get("section").is_some() || action == "set_section" {
        return refused("Moving rooms between sections is user-only.");
    }
    let room = said(arguments, "room_id");
    if room.is_empty() || action.is_empty() {
        return refused(
            "manage_room needs action and, for any action but create, the room_id from list_rooms.",
        );
    }
    let mut body = from(env);
    body.insert("roomId".into(), json!(room));
    body.insert("action".into(), json!(action));
    if let Some(members) = members(arguments) {
        body.insert("memberIds".into(), json!(members));
    }
    insert_text(&mut body, "name", arguments.get("name"));
    insert_text(&mut body, "bulletin", arguments.get("bulletin"));
    let answer = post(env, "/api/internal/manage-room", body).await?;
    Ok((
        answer
            .get("message")
            .and_then(Value::as_str)
            .map_or_else(|| format!("Updated room {room}."), str::to_owned),
        false,
    ))
}
