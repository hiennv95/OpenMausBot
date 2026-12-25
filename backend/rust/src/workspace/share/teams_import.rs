use super::{
    ShareWrites, error, import_source,
    template::{self, Answer, InstallOptions},
};
use crate::{
    botmrr::{self, InstallTemplate, ManifestKind},
    protocol,
};
use axum::Json;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::{Component, Path, PathBuf},
    sync::LazyLock,
};

const MAX_VISIBILITY_PEOPLE: usize = 500;

static VISIBILITY_ENTRY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^(?:[^\s@,;<>"]+@[^\s@,;<>"]+\.[^\s@,;<>"]+|@[^\s@,;<>"]+\.[^\s@,;<>"]+)$"#)
        .expect("visibility pattern")
});

fn refusal(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

struct Query(Vec<(String, String)>);

impl Query {
    fn of(request: &Request) -> Self {
        Self(
            url::form_urlencoded::parse(request.uri().query().unwrap_or_default().as_bytes())
                .into_owned()
                .collect(),
        )
    }

    fn get(&self, key: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }

    fn only_mode_add(&self) -> bool {
        self.0.iter().all(|(name, _)| name == "mode")
            && self.get("mode").is_none_or(|mode| mode == "add")
    }
}

fn js_space(c: char) -> bool {
    (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}'
}

/// `validateBotCwd` in `bot-cwd.ts`: the folder as `path.resolve` writes it, or why it is refused.
fn checked_cwd(text: &str) -> Result<Option<String>, String> {
    let trimmed = text.trim_matches(js_space);
    if trimmed.is_empty() {
        return Ok(None);
    }
    let expanded = if trimmed == "~" || trimmed.starts_with("~/") {
        let home = std::env::var("HOME").unwrap_or_default();
        format!("{home}{}", &trimmed[1..])
    } else {
        trimmed.to_owned()
    };
    if !Path::new(&expanded).is_absolute() {
        return Err("working folder must be an absolute path".into());
    }
    let mut resolved = PathBuf::new();
    for part in Path::new(&expanded).components() {
        match part {
            Component::ParentDir => {
                resolved.pop();
            }
            Component::CurDir => {}
            part => resolved.push(part),
        }
    }
    let shown = resolved.to_string_lossy().into_owned();
    match std::fs::metadata(&resolved) {
        Err(_) => Err(format!("that folder doesn't exist: {shown}")),
        Ok(stat) if !stat.is_dir() => Err(format!("that path is not a folder: {shown}")),
        Ok(_) => Ok(Some(shown)),
    }
}

fn visibility_refusal() -> String {
    format!(
        "visibility must be \"everyone\", \"admins\", or {{ \"people\": [email addresses] }} with at most {MAX_VISIBILITY_PEOPLE} entries"
    )
}

/// `parseVisibility` in `bot-visibility.ts`.
fn parse_visibility(value: &Value) -> Result<Value, String> {
    match value {
        Value::Null => return Ok(json!("everyone")),
        Value::String(text) if text == "everyone" || text == "admins" => return Ok(value.clone()),
        _ => (),
    }
    let Some(people) = value
        .as_object()
        .filter(|object| object.len() == 1)
        .and_then(|object| object.get("people"))
        .and_then(Value::as_array)
        .filter(|people| people.len() <= MAX_VISIBILITY_PEOPLE)
    else {
        return Err(visibility_refusal());
    };
    let mut raws = Vec::with_capacity(people.len());
    for person in people {
        match person.as_str() {
            Some(text) if text.encode_utf16().count() <= 320 => raws.push(text),
            _ => return Err(visibility_refusal()),
        }
    }
    let mut kept: Vec<String> = Vec::new();
    for raw in raws {
        let entry = raw.trim_matches(js_space).to_lowercase();
        if entry.is_empty() {
            continue;
        }
        if !VISIBILITY_ENTRY.is_match(&entry) {
            let shown: String = raw.chars().take(80).collect();
            return Err(format!("\"{shown}\" is not an email address or @domain"));
        }
        if !kept.contains(&entry) {
            kept.push(entry);
        }
    }
    Ok(if kept.is_empty() {
        json!("admins")
    } else {
        json!({ "people": kept })
    })
}

fn query_visibility(raw: &str) -> Result<Value, String> {
    let value = if raw.trim_matches(js_space).starts_with('{') {
        omb_backend::json_input::from_str::<Value>(raw).unwrap_or_else(|_| json!(raw))
    } else {
        json!(raw)
    };
    parse_visibility(&value)
}

fn project_room_name(room: Option<&str>, team: &str) -> String {
    room.map(|room| room.trim_matches(js_space))
        .filter(|room| !room.is_empty())
        .unwrap_or(team)
        .to_owned()
}

fn received(value: Option<&Value>) -> &'static str {
    match value {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    }
}

/// The first checks of Node's `parseTeamManifest` (zod 4 wording), for a body that is not a package.
fn team_file_refusal(value: &Value) -> Option<String> {
    let Value::Object(fields) = value else {
        return Some(format!(
            "Invalid input: expected object, received {}",
            received(Some(value))
        ));
    };
    if fields.get("format").and_then(Value::as_str) == Some("openmaus.package") {
        return None;
    }
    if !matches!(fields.get("version").and_then(Value::as_u64), Some(1 | 2)) {
        return Some("Team file version is not supported".to_owned());
    }
    if fields.get("format").and_then(Value::as_str) != Some("openmaus.team") {
        return Some("This is not an OpenMaus team file".to_owned());
    }
    match fields.get("team") {
        Some(Value::Object(_)) => None,
        other => Some(format!(
            "team Invalid input: expected object, received {}",
            received(other)
        )),
    }
}

#[derive(Deserialize)]
struct Format {
    format: Option<String>,
}

fn template_error(error: botmrr::PreviewError) -> Response {
    match error {
        botmrr::PreviewError::Invalid => refusal(StatusCode::BAD_REQUEST, "Invalid bot package"),
        other => protocol::template_refusal(other),
    }
}

pub(super) async fn import(State(writes): State<ShareWrites>, request: Request) -> Response {
    if let Err(refusal) = writes
        .app
        .desktop
        .authorize_fixture_write(request.headers())
    {
        return protocol::refusal_response(refusal);
    }
    let paired = import_source::paired_device(request.headers());
    let query = Query::of(&request);
    if paired && !query.only_mode_add() {
        return refusal(
            StatusCode::FORBIDDEN,
            "Choose a folder or restore a backup on your computer.",
        );
    }
    let mode = query.get("mode").unwrap_or("add");
    if mode == "replace" {
        return refusal(
            StatusCode::BAD_REQUEST,
            "Replacing your team is no longer supported. Reopen Import in the updated app to add bots alongside your existing conversations.",
        );
    }
    if mode != "add" && mode != "project" {
        return refusal(
            StatusCode::BAD_REQUEST,
            "Team import mode must be add or project",
        );
    }
    let project = mode == "project";
    let mut cwd = None;
    if project && let Some(requested) = query.get("cwd") {
        match checked_cwd(requested) {
            Ok(folder) => cwd = folder,
            Err(message) => return refusal(StatusCode::BAD_REQUEST, &message),
        }
    }
    let mut visibility = None;
    if let Some(raw) = query.get("visibility") {
        match query_visibility(raw) {
            Ok(parsed) => visibility = Some(parsed),
            Err(message) => return refusal(StatusCode::BAD_REQUEST, &message),
        }
    }
    let room = query.get("room").map(str::to_owned);
    let (body, permit) = match protocol::template_body(request).await {
        Ok(content) => content,
        Err(response) => return *response,
    };
    let body = if body.is_empty() {
        axum::body::Bytes::from_static(b"{}")
    } else {
        body
    };
    if omb_backend::json_input::check(&body).is_err() {
        return refusal(StatusCode::BAD_REQUEST, "invalid JSON body");
    }
    let backup = omb_backend::json_input::from_slice::<Format>(&body)
        .ok()
        .and_then(|peek| peek.format)
        .is_some_and(|format| format == "openmaus.backup");
    if backup {
        if paired {
            return refusal(StatusCode::FORBIDDEN, "Restore a backup on your computer.");
        }
        if mode != "add" {
            return refusal(
                StatusCode::BAD_REQUEST,
                "Import backups alongside your existing bots; project mode is only for templates",
            );
        }
        return refusal(
            StatusCode::NOT_IMPLEMENTED,
            "Restoring a backup is not on the Rust backend yet.",
        );
    }
    if let Some(message) = omb_backend::json_input::from_slice::<Value>(&body)
        .ok()
        .and_then(|value| team_file_refusal(&value))
    {
        return refusal(StatusCode::BAD_REQUEST, &message);
    }
    let Ok(slot) = writes.pending.clone().try_acquire_owned() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "workspace write in progress",
        );
    };
    let mut lease = writes.lease.lock_owned().await;
    let workspace = writes.app.workspace;
    let conversations = writes.conversations;
    tokio::task::spawn_blocking(move || {
        let _permits = (permit, slot);
        let Ok(text) = std::str::from_utf8(&body) else {
            return refusal(StatusCode::BAD_REQUEST, "Invalid bot package");
        };
        let template = match InstallTemplate::parse(ManifestKind::LegacyJson, text, &mut |_, _| {
            Err(botmrr::PreviewError::Invalid)
        }) {
            Ok(template) => template,
            Err(error) => return template_error(error),
        };
        let as_project = project && matches!(template, InstallTemplate::Department(_));
        if as_project && cwd.is_some() {
            return refusal(
                StatusCode::NOT_IMPLEMENTED,
                "A project working folder is not on the Rust backend yet. Import without a folder.",
            );
        }
        let project_room = as_project.then(|| project_room_name(room.as_deref(), template.name()));
        template::install_template(
            &workspace,
            conversations.as_ref(),
            &mut lease,
            &template,
            &InstallOptions {
                answer: Answer::Teams,
                visibility,
                project_room,
            },
        )
    })
    .await
    .unwrap_or_else(|_| {
        error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Template installation failed",
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_body_that_is_not_a_team_file_is_refused_in_node_words() {
        let cases = [
            (
                json!([]),
                Some("Invalid input: expected object, received array"),
            ),
            (
                json!(null),
                Some("Invalid input: expected object, received null"),
            ),
            (json!({}), Some("Team file version is not supported")),
            (
                json!({"version": "2"}),
                Some("Team file version is not supported"),
            ),
            (
                json!({"version": 2}),
                Some("This is not an OpenMaus team file"),
            ),
            (
                json!({"format": "openmaus.team", "version": 1}),
                Some("team Invalid input: expected object, received undefined"),
            ),
            (
                json!({"format": "openmaus.team", "version": 2, "team": {}}),
                None,
            ),
            (json!({"format": "openmaus.package"}), None),
        ];
        for (value, expected) in cases {
            assert_eq!(team_file_refusal(&value).as_deref(), expected, "{value}");
        }
    }

    #[test]
    fn query_reads_the_first_value_and_the_paired_rule() {
        let query = |text: &str| {
            Query(
                url::form_urlencoded::parse(text.as_bytes())
                    .into_owned()
                    .collect(),
            )
        };
        assert_eq!(query("mode=project&mode=add").get("mode"), Some("project"));
        assert_eq!(query("room=a%20b").get("room"), Some("a b"));
        assert!(query("").only_mode_add());
        assert!(query("mode=add").only_mode_add());
        assert!(!query("mode=project").only_mode_add());
        assert!(!query("mode=add&room=x").only_mode_add());
        assert!(!query("cwd=%2Ftmp").only_mode_add());
        assert!(!query("mode=").only_mode_add());
    }

    #[test]
    fn visibility_follows_parse_visibility() {
        assert_eq!(query_visibility("everyone"), Ok(json!("everyone")));
        assert_eq!(query_visibility("admins"), Ok(json!("admins")));
        assert_eq!(query_visibility("{\"people\":[]}"), Ok(json!("admins")));
        assert_eq!(
            query_visibility(
                "{\"people\":[\" Ann@Example.com \",\"@example.org\",\"ann@example.com\",\"\"]}"
            ),
            Ok(json!({ "people": ["ann@example.com", "@example.org"] }))
        );
        let refused = visibility_refusal();
        for bad in [
            "",
            "null",
            "Everyone",
            "{",
            "{\"people\":\"x\"}",
            "{\"people\":[1]}",
            "{\"people\":[],\"x\":1}",
            "[]",
        ] {
            assert_eq!(query_visibility(bad), Err(refused.clone()), "{bad}");
        }
        assert_eq!(
            query_visibility("{\"people\":[\"nobody\"]}"),
            Err("\"nobody\" is not an email address or @domain".into())
        );
        let many = format!("{{\"people\":[{}]}}", vec!["\"a@b.co\""; 501].join(","));
        assert_eq!(query_visibility(&many), Err(refused));
        assert_eq!(parse_visibility(&Value::Null), Ok(json!("everyone")));
    }

    #[test]
    fn working_folder_follows_validate_bot_cwd() {
        let dir = tempfile::tempdir().unwrap();
        let shown = dir.path().to_string_lossy().into_owned();
        assert_eq!(
            checked_cwd(&format!(" {shown}/. ")),
            Ok(Some(shown.clone()))
        );
        assert_eq!(checked_cwd("  "), Ok(None));
        assert_eq!(
            checked_cwd("relative/x"),
            Err("working folder must be an absolute path".into())
        );
        let missing = format!("{shown}/missing");
        assert_eq!(
            checked_cwd(&missing),
            Err(format!("that folder doesn't exist: {missing}"))
        );
        let file = dir.path().join("file");
        std::fs::write(&file, "x").unwrap();
        let file = file.to_string_lossy().into_owned();
        assert_eq!(
            checked_cwd(&file),
            Err(format!("that path is not a folder: {file}"))
        );
    }

    #[test]
    fn the_project_room_takes_the_given_name_or_the_team_name() {
        assert_eq!(project_room_name(Some("  Plans "), "Crew"), "Plans");
        assert_eq!(project_room_name(Some("   "), "Crew"), "Crew");
        assert_eq!(project_room_name(None, "Crew"), "Crew");
    }

    #[test]
    fn a_missing_package_read_is_the_node_default_message() {
        assert_eq!(
            template_error(botmrr::PreviewError::Invalid).status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            template_error(botmrr::PreviewError::TooLarge).status(),
            StatusCode::PAYLOAD_TOO_LARGE
        );
    }
}
