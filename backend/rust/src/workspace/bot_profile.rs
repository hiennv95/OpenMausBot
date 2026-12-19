use super::writable::{ConversationWrites, Gate};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{FromRequest, Path, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{patch, post},
};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

mod create;
mod history;

const MASCOT_BODIES: [&str; 51] = [
    "cursor",
    "blob",
    "circle",
    "squircle",
    "capsule",
    "drop",
    "shield",
    "hexagon",
    "diamond",
    "star",
    "pumpkin",
    "ghost",
    "witch",
    "bat",
    "cat",
    "skull",
    "monster",
    "mummy",
    "vampire",
    "spider",
    "rocket",
    "anaar",
    "chakri",
    "sparkler",
    "bomb",
    "laddu",
    "chakli",
    "jalebi",
    "katli",
    "karanji",
    "obj-controller",
    "obj-barbell",
    "obj-mug",
    "obj-lightbulb",
    "obj-chat",
    "obj-sprout",
    "obj-watering-can",
    "obj-book",
    "obj-brain",
    "obj-bull",
    "obj-bunny",
    "obj-camera",
    "obj-cat",
    "obj-cloud",
    "obj-egg",
    "obj-ghost",
    "obj-magnifier",
    "obj-paint-brush",
    "obj-palette",
    "obj-rocket",
    "obj-witch-hat",
];

pub(super) fn router(writes: ConversationWrites) -> Router {
    Router::new()
        .route("/api/bots", post(create::create))
        .route("/api/bots/{id}/profile", patch(edit))
        .with_state(writes)
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"error": message}))).into_response()
}

async fn edit(
    State(writes): State<ConversationWrites>,
    Path(id): Path<String>,
    request: Request,
) -> Response {
    if let Err(refusal) = writes.peer(
        request.headers(),
        super::turn_text::is_companion_send(&request),
    ) {
        return crate::protocol::refusal_response(refusal);
    }
    let bytes = match Bytes::from_request(request, &()).await {
        Ok(bytes) => bytes,
        Err(refusal) => return refusal.into_response(),
    };
    let mut patch = match parse(&bytes) {
        Ok(patch) => patch,
        Err(message) => return error(StatusCode::BAD_REQUEST, &message),
    };
    let Some(slot) = writes.slot() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        writes
            .with_lease(Gate::Write, |lease| {
                if let Some(soul) = patch.get("soul").and_then(Value::as_str) {
                    let hash = format!("{:x}", Sha256::digest(soul.as_bytes()));
                    patch.insert("soulHash".into(), json!(hash));
                    patch.insert("soulDrift".into(), json!(false));
                }
                if let Some(url) = patch
                    .get("avatarUrl")
                    .and_then(Value::as_str)
                    .filter(|url| !url.is_empty())
                {
                    let filename = url.strip_prefix("/api/attachments/").unwrap_or("");
                    if !lease
                        .directory()
                        .join("attachments")
                        .join(filename)
                        .is_file()
                    {
                        return error(
                            StatusCode::BAD_REQUEST,
                            "avatarUrl must reference an existing stored image",
                        );
                    }
                }
                let workspace = &writes.app.workspace;
                let mut state = workspace.state.lock().expect("workspace lock");
                let Some(bot) = state.snapshot["bots"]
                    .as_array_mut()
                    .expect("bots")
                    .iter_mut()
                    .find(|bot| bot["id"] == id)
                else {
                    return error(StatusCode::NOT_FOUND, "no such bot");
                };
                let before = bot.clone();
                let thread = bot["threadId"].as_str().expect("thread");
                if let Err(cause) =
                    omb_backend::registry::patch_bot_profile(lease, &id, thread, &patch)
                {
                    eprintln!("could not save bot profile: {cause}");
                    return error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "could not save bot profile",
                    );
                }
                if let Some(mut stored) = writes.writable.stored() {
                    stored.profile(&id, &patch);
                }
                for (key, value) in &patch {
                    if key == "voicePlaybackRate" && value.is_null() {
                        bot.as_object_mut().unwrap().shift_remove(key);
                    } else {
                        bot[key] = value.clone();
                    }
                }
                let changed = bot.clone();
                workspace.publish(&mut state, changed.clone());
                history::record(
                    lease.directory(),
                    &id,
                    &before,
                    &changed,
                    patch.contains_key("soul"),
                );
                workspace.publish(&mut state, changed.clone());
                (StatusCode::OK, Json(json!({"bot": changed}))).into_response()
            })
            .unwrap_or_else(|| StatusCode::SERVICE_UNAVAILABLE.into_response())
    })
    .await
    .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn parse(bytes: &[u8]) -> Result<Map<String, Value>, String> {
    let body: Value = serde_json::from_slice(bytes).map_err(|_| "invalid JSON body")?;
    let body = body.as_object().ok_or_else(|| {
        let received = match body {
            Value::Null => "null",
            Value::Bool(_) => "boolean",
            Value::Number(_) => "number",
            Value::String(_) => "string",
            Value::Array(_) => "array",
            Value::Object(_) => unreachable!(),
        };
        format!("Invalid input: expected object, received {received}")
    })?;
    const FIELDS: &[&str] = &[
        "name",
        "title",
        "description",
        "soul",
        "notifications",
        "avatarUrl",
        "avatarCrop",
        "avatarZoom",
        "avatarFocusX",
        "avatarFocusY",
        "mascotBody",
        "mascotFaceColor",
        "mascotBodyColor",
        "mascotMaterial",
        "voice",
        "voicePlaybackRate",
        "speakReplies",
        "replyStyle",
    ];
    if let Some(key) = body.keys().find(|key| !FIELDS.contains(&key.as_str())) {
        return Err(format!("unsupported profile field: {key}"));
    }
    for key in FIELDS {
        let Some(value) = body.get(*key) else {
            continue;
        };
        let text = value.as_str();
        let invalid = match *key {
            "name" | "title" | "description" | "soul" | "voice" => {
                let text = text.ok_or_else(|| format!("{key} must be a string"))?;
                let limit = match *key {
                    "name" => 100,
                    "title" | "voice" => 200,
                    "description" => 4000,
                    _ => 24000,
                };
                if *key == "soul" && text.len() > limit {
                    return Err("standing instructions must be at most 24000 bytes".into());
                }
                if *key != "soul" && text.encode_utf16().count() > limit {
                    return Err(format!("{key} must be at most {limit} characters"));
                }
                if *key == "name" && text.trim().is_empty() {
                    return Err("name must not be empty".into());
                }
                if matches!(*key, "name" | "title")
                    && text.chars().any(|ch| {
                        ch < '\u{20}'
                            || ('\u{7f}'..='\u{9f}').contains(&ch)
                            || matches!(ch, '\u{2028}' | '\u{2029}')
                    })
                {
                    return Err(format!("{key} must fit on one line"));
                }
                None
            }
            "notifications" | "speakReplies" => {
                (!value.is_boolean()).then(|| format!("{key} must be true or false"))
            }
            "avatarCrop" => (!text
                .is_some_and(|text| ["mascot", "circle", "rounded", "square"].contains(&text)))
            .then(|| "avatarCrop must be mascot, circle, rounded, or square".into()),
            "mascotMaterial" => (!value.is_null()
                && !text.is_some_and(|text| ["fluffy", "matte", "metallic"].contains(&text)))
            .then(|| "mascotMaterial must be fluffy, matte, metallic, or null".into()),
            "mascotFaceColor" => (!value.is_null()
                && !text.is_some_and(|text| ["white", "black"].contains(&text)))
            .then(|| "mascotFaceColor must be white, black, or null".into()),
            "mascotBodyColor" => (!value.is_null()
                && !text.is_some_and(|text| {
                    text.len() == 7
                        && text.starts_with('#')
                        && text[1..].bytes().all(|byte| byte.is_ascii_hexdigit())
                }))
            .then(|| "mascotBodyColor must be a #rrggbb hex colour or null".into()),
            "replyStyle" => (!text
                .is_some_and(|text| ["default", "conversational"].contains(&text)))
            .then(|| "replyStyle must be default or conversational".into()),
            "voicePlaybackRate" => (!value.is_null()
                && !value
                    .as_f64()
                    .is_some_and(|n| [0.75, 1.0, 1.25, 1.5, 1.75, 2.0].contains(&n)))
            .then(|| "Invalid input".into()),
            "avatarZoom" | "avatarFocusX" | "avatarFocusY" => {
                let (min, max) = if *key == "avatarZoom" {
                    (1.0, 3.0)
                } else {
                    (0.0, 1.0)
                };
                (!value.as_f64().is_some_and(|n| n >= min && n <= max))
                    .then(|| format!("{key} must be a number from {min} to {max}"))
            }
            "avatarUrl" => (!value.is_null()
                && !text.is_some_and(|text| {
                    text.is_empty()
                        || text.strip_prefix("/api/attachments/").is_some_and(|name| {
                            name.rsplit_once('.').is_some_and(|(stem, ext)| {
                                !stem.is_empty()
                                    && stem.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                                    && ["png", "jpg", "gif", "webp"].contains(&ext)
                            })
                        })
                }))
            .then(|| "avatarUrl must be a stored PNG, JPEG, GIF, or WebP attachment".into()),
            "mascotBody" => (!text.is_some_and(|text| MASCOT_BODIES.contains(&text))).then(|| {
                format!(
                    "mascotBody must be {}, or {}",
                    MASCOT_BODIES[..50].join(", "),
                    MASCOT_BODIES[50]
                )
            }),
            _ => None,
        };
        if let Some(message) = invalid {
            return Err(message);
        }
    }
    let mut patch = body.clone();
    if patch.get("avatarUrl").and_then(Value::as_str) == Some("") {
        patch.insert("avatarUrl".into(), Value::Null);
    }
    Ok(patch)
}
