use super::arrive::{self, Arrival, Caller};
use super::*;

const TOP_LEVEL: &[&str] = &["name", "title", "description", "modelSelection", "section"];
const EXTRA: &[&str] = &[
    "modelSelection",
    "section",
    "color",
    "approvalMode",
    "composio",
    "browser",
    "mcpServers",
];

pub(super) async fn create(State(writes): State<ConversationWrites>, request: Request) -> Response {
    let headers = request.headers().clone();
    let session = match writes.app.desktop.session_authority() {
        Some(sessions) => match sessions.write_admin_session(&headers) {
            Ok(session) => session.map(|session| (session, None)),
            Err(refusal) => match sessions.read_workspace_session(&headers, false) {
                Ok(Some(session)) => Some((session, Some(refusal))),
                Ok(None) => return *refusal,
                Err(refusal) => return *refusal,
            },
        },
        None => None,
    };
    let phone = session.is_some();
    if let Err(refusal) = writes.app.desktop.authorize_write(&headers)
        && !phone
    {
        return crate::protocol::refusal_response(refusal);
    }
    let bytes = match Bytes::from_request(request, &()).await {
        Ok(bytes) => bytes,
        Err(refusal) => return refusal.into_response(),
    };
    let Ok(body) = omb_backend::json_input::from_slice::<Value>(&bytes) else {
        return error(StatusCode::BAD_REQUEST, "invalid JSON body");
    };
    let Some(body) = body.as_object().cloned() else {
        return error(StatusCode::BAD_REQUEST, "bot must be a JSON object");
    };
    let arriving = body.contains_key("arriving");
    let not_admin = session.and_then(|(_, refusal)| refusal);
    if arriving && not_admin.is_some() {
        return error(
            StatusCode::FORBIDDEN,
            "forbidden: only a move makes a bot that arrives",
        );
    }
    if let Some(refusal) = not_admin {
        return *refusal;
    }
    if arriving && !phone && !arrive::is_owner_request(&headers) {
        return error(
            StatusCode::FORBIDDEN,
            "forbidden: only a move makes a bot that arrives",
        );
    }
    if phone && !arriving {
        return crate::protocol::refusal_response(
            writes
                .app
                .desktop
                .authorize_write(&headers)
                .err()
                .unwrap_or(crate::desktop::Refusal::DesktopOrPaired),
        );
    }
    let caller = if phone {
        Caller::Phone
    } else {
        Caller::DesktopMain
    };
    let Some(slot) = writes.slot() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        writes
            .with_lease(Gate::Write, |lease| {
                if !arriving {
                    return save(&writes, lease, &body, None);
                }
                let now = super::super::now_ms().unwrap_or_default();
                match arrive::check(&writes, lease, &caller, &body, now) {
                    Ok(arrival) => save(&writes, lease, &body, Some(arrival)),
                    Err(refusal) => *refusal,
                }
            })
            .unwrap_or_else(|| StatusCode::SERVICE_UNAVAILABLE.into_response())
    })
    .await
    .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn settings(
    body: &Map<String, Value>,
    config: &Value,
) -> Result<Map<String, Value>, Box<Response>> {
    let bad = |message: &str| Box::new(error(StatusCode::BAD_REQUEST, message));
    let unsupported = || {
        Box::new(error(
            StatusCode::NOT_IMPLEMENTED,
            "this bot creation setting is not available",
        ))
    };
    if body
        .get("useDefaults")
        .is_some_and(|value| !value.is_boolean())
    {
        return Err(bad("useDefaults must be true or false"));
    }
    if body.keys().any(|key| {
        !TOP_LEVEL.contains(&key.as_str()) && !matches!(key.as_str(), "useDefaults" | "settings")
    }) {
        return Err(unsupported());
    }
    let empty = Map::new();
    let explicit = match body.get("settings") {
        None => &empty,
        Some(value) => value
            .as_object()
            .ok_or_else(|| bad("the bot is not valid"))?,
    };
    let defaults = &config["newBotDefaults"];
    let mut settings = Map::new();
    if body.get("useDefaults") != Some(&Value::Bool(false)) {
        if ["skills", "memory", "routines"].iter().any(|field| {
            defaults[*field]
                .as_array()
                .is_some_and(|items| !items.is_empty())
                || defaults[*field]
                    .as_object()
                    .is_some_and(|items| !items.is_empty())
        }) {
            return Err(unsupported());
        }
        if let Some(profile) = defaults["profile"].as_object() {
            settings.extend(profile.clone());
        }
    }
    settings.extend(explicit.clone());
    for key in TOP_LEVEL {
        if let Some(value) = body.get(*key) {
            settings.insert((*key).into(), value.clone());
        }
    }
    for (key, limit, error_key) in [
        ("name", 100, "nameLength"),
        ("section", 60, "sectionLength"),
    ] {
        let Some(value) = settings.get(key) else {
            continue;
        };
        if key == "section" && value.is_null() {
            settings.shift_remove(key);
            continue;
        }
        let value = value
            .as_str()
            .ok_or_else(|| bad(&format!("{key} must be a string")))?;
        let value = if key == "section" {
            value.trim()
        } else {
            value
        };
        if value.encode_utf16().count() > limit {
            return Err(Box::new(
                (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "error": format!("{key} must be at most {limit} characters"),
                        "errorKey": format!("serverError.botDefaults.{error_key}"),
                    })),
                )
                    .into_response(),
            ));
        }
        if value.trim().is_empty() {
            settings.shift_remove(key);
        } else if key == "section" {
            settings.insert(key.into(), json!(value));
        }
    }
    let profile: Map<_, _> = settings
        .iter()
        .filter(|(key, _)| !EXTRA.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    parse(&serde_json::to_vec(&profile).expect("JSON profile")).map_err(|cause| {
        if let Some(field) = cause.strip_prefix("unsupported profile field: ") {
            bad(&format!("unsupported bot field: {field}"))
        } else {
            bad(&cause)
        }
    })?;
    for (field, value) in &settings {
        match field.as_str() {
            "approvalMode" => match value.as_str() {
                Some("ask" | "full" | "custom") => (),
                Some("auto") => return Err(unsupported()),
                _ => return Err(bad("approvalMode is not valid")),
            },
            "browser" | "composio" if value != false => return Err(unsupported()),
            "mcpServers" if !value.as_array().is_some_and(Vec::is_empty) => {
                return Err(unsupported());
            }
            "color"
                if !value.as_str().is_some_and(|color| {
                    [
                        "green", "blue", "red", "orange", "purple", "cyan", "pink", "yellow",
                        "teal", "coral", "silver", "chrome",
                    ]
                    .contains(&color)
                }) =>
            {
                return Err(bad("color is not valid"));
            }
            _ => (),
        }
    }
    Ok(settings)
}

fn save(
    writes: &ConversationWrites,
    lease: &omb_backend::workspace_lease::WorkspaceLease,
    body: &Map<String, Value>,
    arrival: Option<Arrival>,
) -> Response {
    let config = lease
        .open_root()
        .and_then(|root| super::super::folder::read(&root, "config.json", 1024 * 1024))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .unwrap_or(Value::Null);
    let asked = match &arrival {
        Some(_) => match arrive::asked(body) {
            Ok(asked) => asked,
            Err(refusal) => return *refusal,
        },
        None => body.clone(),
    };
    let mut settings = match settings(&asked, &config) {
        Ok(settings) => settings,
        Err(refusal) => return *refusal,
    };
    if settings.get("approvalMode").and_then(Value::as_str) == Some("custom") {
        return error(
            StatusCode::FORBIDDEN,
            "Custom approval requires the desktop permission flow. Use the bot creation dialog or choose another level for API creation.",
        );
    }
    if !stored_avatar_exists(lease.directory(), settings.get("avatarUrl")) {
        return error(
            StatusCode::BAD_REQUEST,
            "avatarUrl must reference an existing stored image",
        );
    }
    let blank = |field| {
        settings
            .get(field)
            .and_then(Value::as_str)
            .is_none_or(|text| text.trim().is_empty())
    };
    let setup = arrival.is_none() && blank("soul") && blank("description");
    if setup && config["features"]["smartSetupChoices"] != false {
        return error(
            StatusCode::NOT_IMPLEMENTED,
            "smart setup suggestions are not available",
        );
    }
    if body.get("useDefaults") != Some(&Value::Bool(false))
        && let Some(section) = body
            .get("section")
            .and_then(Value::as_str)
            .filter(|section| !section.trim().is_empty())
        && let Ok(bytes) = lease.open_root().and_then(|root| {
            super::super::folder::read(&root, "section-contexts.json", 4 * 1024 * 1024)
        })
        && let Ok(catalog) = serde_json::from_slice::<Value>(&bytes)
        && catalog["defaults"].get(section.trim()).is_some()
    {
        return error(
            StatusCode::NOT_IMPLEMENTED,
            "department bot defaults are not available",
        );
    }
    let named = settings.shift_remove("modelSelection");
    let model = named
        .clone()
        .unwrap_or_else(|| config["defaultModelSelection"].clone());
    if (named.is_none() || arrival.is_none())
        && ["instanceId", "model"].iter().any(|field| {
            model[*field]
                .as_str()
                .is_none_or(|value| value.trim().is_empty())
        })
    {
        return error(StatusCode::NOT_IMPLEMENTED, "a bot model must be selected");
    }
    let model = if arrival.is_some() {
        if !settings.contains_key("color") {
            settings.insert(
                "color".into(),
                json!(arrival.as_ref().expect("arrival").color),
            );
        }
        let require = body.get("requireAvailableModel") == Some(&Value::Bool(true));
        match arrive::offered(lease, require, named, model) {
            Ok(model) => model,
            Err(refusal) => return *refusal,
        }
    } else {
        model
    };
    if !["name", "color", "mascotBody"]
        .iter()
        .all(|field| settings.contains_key(*field) || (arrival.is_some() && *field == "mascotBody"))
    {
        return error(
            StatusCode::NOT_IMPLEMENTED,
            "automatic bot name and look selection is not available",
        );
    }
    if arrival.is_some() && arrive::at_limit(lease) {
        return arrive::over_limit();
    }
    let (bot, thread) = match &arrival {
        Some(arrival) => (arrival.id.clone(), arrival.thread.clone()),
        None => (
            uuid::Uuid::new_v4().to_string(),
            uuid::Uuid::new_v4().to_string(),
        ),
    };
    let at = super::super::now_ms().unwrap_or_default();
    let mut record = json!({
        "id": bot, "threadId": thread, "title": "", "description": "", "soul": "",
        "notifications": true, "unread": false, "resumeCursors": {},
        "mascotMaterial": "matte", "modelSelection": model, "createdAt": at,
        "tasks": [{"threadId": thread, "title": "New thread", "createdAt": at, "updatedAt": at,
            "lastThreadOrderAt": at, "resumeCursors": {}, "unread": false}],
    });
    if let Some(arrival) = &arrival {
        let fields = record.as_object_mut().expect("bot record");
        fields.shift_remove("mascotMaterial");
        record["tasks"][0]
            .as_object_mut()
            .expect("task")
            .shift_remove("lastThreadOrderAt");
        record["movedTo"] = json!({"team": arrival.team, "state": "moving", "at": at, "back": true,
            "arrival": true, "had": {"mcp": []}});
        record["hidden"] = json!(true);
    }
    if settings
        .get("avatarUrl")
        .and_then(Value::as_str)
        .is_none_or(str::is_empty)
    {
        settings.shift_remove("avatarUrl");
    }
    let fields = record.as_object_mut().expect("bot record");
    fields.extend(settings);
    let name = record["name"].as_str().expect("name").trim().to_owned();
    record["name"] = json!(name);
    let soul = record["soul"].as_str().expect("soul").to_owned();
    record["soulHash"] = json!(format!("{:x}", Sha256::digest(soul.as_bytes())));
    record["autoApprove"] = json!(false);
    let stored = match omb_backend::registry::create_personal_bot(lease, &record) {
        Ok(saved) => saved,
        Err(cause) => {
            eprintln!("could not create bot: {cause}");
            return error(StatusCode::INTERNAL_SERVER_ERROR, "could not create bot");
        }
    };
    if history::mirror(&lease.directory().join("bots").join(&bot), &soul).is_err() {
        eprintln!("could not write bot soul mirror");
    }
    let mut projected = stored.as_object().expect("stored bot").clone();
    projected["tasks"].as_array_mut().expect("tasks")[0]["activity"] = json!("idle");
    projected["tasks"].as_array_mut().expect("tasks")[0]["busy"] = json!(false);
    if let Some(mut stored) = writes.writable.stored() {
        stored.prepend(projected.clone());
    }
    let workspace = &writes.app.workspace;
    let mut state = workspace.state.lock().expect("workspace lock");
    let mut wire =
        super::super::projection::wire_bot(&projected, Some(&thread), &writes.history, at as f64)
            .expect("new bot projection");
    if let Some(section) = wire.get("section") {
        let sections = state.snapshot["sections"].as_array_mut().expect("sections");
        if !sections.contains(section) {
            sections.push(section.clone());
            let sections = state.snapshot["sections"].clone();
            workspace.publish_frame(&mut state, "sections", json!({ "sections": sections }));
        }
    }
    state.snapshot["computerControl"][&bot] = json!({"held": false, "helpReason": null});
    workspace.publish(&mut state, wire.clone());
    let mut greeting = json!({
        "id": uuid::Uuid::new_v4().to_string(), "at": at, "parentId": null, "role": "bot", "kind": "text",
        "text": format!("Hi, I'm {name}. What would you like me to do?"),
    });
    if soul.trim().is_empty()
        && record["description"]
            .as_str()
            .unwrap_or("")
            .trim()
            .is_empty()
    {
        greeting["setupOffer"] = json!(true);
        greeting["setupChoices"] = json!([
            "Research and digging into topics",
            "Keeping an eye on things for me",
            "Email, calendar and messages",
            "Bookings, shopping and errands",
            "Data, spreadsheets and reports"
        ]);
    }
    let greeting_saved = arrival.is_none()
        && match writes
            .writable
            .messages()
            .append_greeting(lease, &thread, &greeting)
        {
            Ok(()) => {
                super::super::projection::append_snapshot(&mut wire, &greeting);
                true
            }
            Err(cause) => {
                eprintln!("could not save greeting: {cause}");
                false
            }
        };
    state.snapshot["bots"]
        .as_array_mut()
        .expect("bots")
        .insert(0, wire.clone());
    writes.register_bot(
        &stored,
        state.snapshot["bots"].as_array().expect("projected bots"),
        state.snapshot["groups"]
            .as_array()
            .expect("projected groups"),
    );
    if greeting_saved {
        workspace.publish_frame(
            &mut state,
            "message",
            json!({"threadId": thread, "message": greeting}),
        );
    }
    wire.as_object_mut()
        .expect("wire bot")
        .shift_remove("hasMore");
    (StatusCode::CREATED, Json(json!({"bot": wire}))).into_response()
}
