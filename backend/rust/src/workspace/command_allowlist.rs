//! `/api/bots/<bot>/command-allowlist` as pinned Node serves it on a personal computer.
use super::CompanionRead;
use super::claude_dispatch::{
    RuleRefusal, add_command, command_candidate, listed_commands, remove_command,
};
use super::provider_settings::read_config;
use super::vault_routes::phone_may_reach;
use crate::desktop::Desktop;
use axum::body::{Body, to_bytes};
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::{Extension, Json, Router};
use omb_backend::engine::provider_fleet::provider_fleet;
use omb_backend::registry::{Part, ReadError, read_leased_part};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::Mutex;

const BODY_MAX: usize = 1_000_000;
const DRIVERS: [&str; 11] = [
    "claudeAgent",
    "codex",
    "antigravityAgent",
    "grokAgent",
    "opencodeGo",
    "kimiAgent",
    "droidAgent",
    "qwenAgent",
    "geminiAgent",
    "hermesAgent",
    "customAcp",
];

#[derive(Clone)]
struct Rules {
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
}

pub(super) fn router(desktop: Arc<Desktop>, lease: Arc<Mutex<WorkspaceLease>>) -> Router {
    Router::new()
        .route("/api/bots/{id}/command-allowlist", any(serve_list))
        .route("/api/bots/{id}/command-allowlist/{rule}", any(serve_rule))
        .with_state(Rules { desktop, lease })
}

fn error(status: StatusCode, text: &str) -> Response {
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({ "error": text })),
    )
        .into_response()
}

fn word(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn refused(refusal: RuleRefusal) -> Response {
    match refusal {
        RuleRefusal::Unreadable => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Saved command rules could not be read. Repair the rule store before changing them.",
        ),
        RuleRefusal::Invalid => error(
            StatusCode::BAD_REQUEST,
            "Enter an exact command without secret values, an absolute working folder, and a provider.",
        ),
        RuleRefusal::Full => error(
            StatusCode::BAD_REQUEST,
            "A bot may save at most 200 commands.",
        ),
        RuleRefusal::TooLarge => error(
            StatusCode::BAD_REQUEST,
            "The saved command rules exceed the storage limit.",
        ),
        RuleRefusal::Failed => error(StatusCode::INTERNAL_SERVER_ERROR, "Internal error"),
    }
}

/// The conversation pinned Node's `requestedTaskBot` resolves: the bot and the task it projects.
struct Target {
    bot: Value,
    task: Value,
    thread: String,
}

fn requested(
    lease: &WorkspaceLease,
    id: &str,
    query: Option<&str>,
) -> Result<Target, Box<Response>> {
    let roster = match read_leased_part(lease, Part::Bots) {
        Ok(roster) => roster,
        Err(ReadError::File(missing)) if missing.kind() == std::io::ErrorKind::NotFound => {
            Value::Array(Vec::new())
        }
        Err(_) => return Err(error(StatusCode::INTERNAL_SERVER_ERROR, "Internal error").into()),
    };
    let bot = roster
        .as_array()
        .into_iter()
        .flatten()
        .find(|bot| bot["id"] == id)
        .cloned()
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "no such bot"))?;
    let asked = query.and_then(|query| {
        url::form_urlencoded::parse(query.as_bytes())
            .find(|(key, _)| key == "threadId")
            .map(|(_, value)| value.into_owned())
    });
    let thread = match asked {
        Some(thread) if word(&thread) => thread,
        Some(_) => {
            return Err(error(StatusCode::BAD_REQUEST, "threadId must be a task id").into());
        }
        None => bot["threadId"].as_str().unwrap_or_default().to_owned(),
    };
    let task = bot["tasks"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|task| task["threadId"] == thread.as_str())
        .cloned()
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "no such task"))?;
    Ok(Target { bot, task, thread })
}

fn instance_of(target: &Target) -> String {
    let selection = match target.task.get("modelSelection") {
        Some(selection) if !selection.is_null() => selection,
        _ => &target.bot["modelSelection"],
    };
    selection["instanceId"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

fn driver_of(lease: &WorkspaceLease, instance: &str) -> Option<String> {
    let config = read_config(&lease.open_root().ok()?).ok()?;
    provider_fleet(&config)
        .ok()?
        .instances
        .into_iter()
        .find(|entry| entry.id == instance)
        .map(|entry| entry.driver)
}

fn supported(lease: &WorkspaceLease, instance: &str) -> bool {
    driver_of(lease, instance).is_some_and(|driver| DRIVERS.contains(&driver.as_str()))
}

/// Pinned Node's `commandAllowlistResponse`.
fn response(lease: &WorkspaceLease, target: &Target) -> Response {
    let instance = instance_of(target);
    let id = target.bot["id"].as_str().unwrap_or_default();
    let cwd = match target.task.get("cwd") {
        Some(cwd) => cwd.clone(),
        None => match target.bot.get("cwd") {
            Some(cwd) if !cwd.is_null() => cwd.clone(),
            _ => {
                let data = std::fs::canonicalize(lease.directory())
                    .unwrap_or_else(|_| lease.directory().to_path_buf());
                Value::String(
                    data.join("task-workspaces")
                        .join(id)
                        .join(&target.thread)
                        .to_string_lossy()
                        .into_owned(),
                )
            }
        },
    };
    let cwd = match cwd.as_str() {
        Some(path) if !path.is_empty() => std::fs::canonicalize(path).map_or(cwd.clone(), |real| {
            Value::String(real.to_string_lossy().into_owned())
        }),
        _ => cwd,
    };
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "rules": listed_commands(lease, id),
            "supported": supported(lease, &instance),
            "context": { "providerInstanceId": instance, "cwd": cwd },
        })),
    )
        .into_response()
}

struct Call {
    method: Method,
    id: String,
    rule: Option<String>,
    query: Option<String>,
    headers: HeaderMap,
    companion: bool,
}

async fn serve_list(
    State(state): State<Rules>,
    method: Method,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    body: Body,
) -> Response {
    let call = Call {
        method,
        id,
        rule: None,
        query,
        headers,
        companion: companion.is_some(),
    };
    serve(state, call, body).await
}

async fn serve_rule(
    State(state): State<Rules>,
    method: Method,
    Path((id, rule)): Path<(String, String)>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    body: Body,
) -> Response {
    let call = Call {
        method,
        id,
        rule: Some(rule),
        query,
        headers,
        companion: companion.is_some(),
    };
    serve(state, call, body).await
}

async fn serve(state: Rules, call: Call, body: Body) -> Response {
    let Call {
        method,
        id,
        rule,
        query,
        headers,
        companion,
    } = call;
    if !word(&id)
        || rule.as_deref().is_some_and(|rule| !word(rule))
        || ![Method::GET, Method::POST, Method::DELETE].contains(&method)
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    if companion {
        let path = match &rule {
            Some(rule) => format!("/api/bots/{id}/command-allowlist/{rule}"),
            None => format!("/api/bots/{id}/command-allowlist"),
        };
        if !phone_may_reach(&method, &path) {
            return StatusCode::NOT_FOUND.into_response();
        }
    } else if let Err(refusal) = state.desktop.authorize_write(&headers) {
        return crate::protocol::refusal_response(refusal);
    }
    let lease = state.lease.lock().await;
    if lease.ensure_current().is_err() {
        return refused(RuleRefusal::Failed);
    }
    let target = match requested(&lease, &id, query.as_deref()) {
        Ok(target) => target,
        Err(answer) => return *answer,
    };
    let bot = target.bot["id"].as_str().unwrap_or_default().to_owned();
    match (&method, rule.as_deref()) {
        (&Method::GET, None) => response(&lease, &target),
        (&Method::POST, None) => {
            let bytes = match to_bytes(body, BODY_MAX + 1).await {
                Ok(bytes) if bytes.len() <= BODY_MAX => bytes,
                _ => return error(StatusCode::PAYLOAD_TOO_LARGE, "body too large"),
            };
            let candidate = if bytes.is_empty() {
                json!({})
            } else {
                match omb_backend::json_input::from_str::<Value>(&String::from_utf8_lossy(&bytes)) {
                    Ok(value) => value,
                    Err(_) => return error(StatusCode::BAD_REQUEST, "invalid JSON body"),
                }
            };
            let field = |name: &str| candidate.get(name).and_then(Value::as_str);
            let (Some(command), Some(cwd), Some(instance)) =
                (field("command"), field("cwd"), field("providerInstanceId"))
            else {
                return refused(RuleRefusal::Invalid);
            };
            if !command_candidate(command, cwd, instance) {
                return refused(RuleRefusal::Invalid);
            }
            if !supported(&lease, instance) {
                return error(
                    StatusCode::BAD_REQUEST,
                    "This provider does not supply structured command approvals.",
                );
            }
            match add_command(&lease, &bot, command, cwd, instance) {
                Ok(()) => response(&lease, &target),
                Err(refusal) => refused(refusal),
            }
        }
        (&Method::DELETE, Some(rule)) => match remove_command(&lease, &bot, rule) {
            Ok(()) => response(&lease, &target),
            Err(refusal) => refused(refusal),
        },
        _ => error(
            StatusCode::METHOD_NOT_ALLOWED,
            "Unsupported command allowlist operation",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Request;
    use std::os::unix::fs::PermissionsExt;
    use tower::ServiceExt;

    const OWNER: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const TOKEN: &str = "ghp_FAKEfakeFAKEfakeFAKEfakeFAKEfake1234";

    struct Fixture {
        dir: tempfile::TempDir,
        router: Router,
    }

    fn fixture(driver: &str) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("bots.json"),
            json!([{
                "id": "sales",
                "threadId": "t1",
                "modelSelection": { "instanceId": "main" },
                "tasks": [
                    { "threadId": "t1" },
                    { "threadId": "t2", "cwd": "/work/t2", "modelSelection": { "instanceId": "side" } },
                ],
            }])
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("config.json"),
            json!({ "instances": {
                "main": { "driver": driver },
                "side": { "driver": "claudeAgent" },
            } })
            .to_string(),
        )
        .unwrap();
        let lease = WorkspaceLease::acquire(dir.path()).unwrap();
        let router = router(
            Arc::new(Desktop::for_fixture_test([b'a'; 43])),
            Arc::new(Mutex::new(lease)),
        );
        Fixture { dir, router }
    }

    fn request(method: &str, uri: &str, owner: bool, body: Value) -> Request<Body> {
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, "127.0.0.1:9")
            .header(header::ORIGIN, "http://127.0.0.1:9")
            .header(header::CONTENT_TYPE, "application/json");
        if owner {
            builder = builder.header("x-openmausbot-desktop-owner", OWNER);
        }
        builder.body(Body::from(body.to_string())).unwrap()
    }

    async fn send(fixture: &Fixture, request: Request<Body>) -> (StatusCode, Value) {
        let response = fixture.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    fn rule(command: &str) -> Value {
        json!({ "command": command, "cwd": "/work", "providerInstanceId": "main" })
    }

    const LIST: &str = "/api/bots/sales/command-allowlist";

    #[tokio::test]
    async fn saving_and_removing_follow_node_in_an_owner_only_file() {
        let fixture = fixture("codex");
        let (status, listed) = send(&fixture, request("GET", LIST, true, Value::Null)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(listed["rules"], json!([]));
        assert_eq!(listed["supported"], true);
        assert_eq!(listed["context"]["providerInstanceId"], "main");
        let real = std::fs::canonicalize(fixture.dir.path()).unwrap();
        assert_eq!(
            listed["context"]["cwd"],
            real.join("task-workspaces/sales/t1")
                .to_string_lossy()
                .as_ref()
        );
        for _ in 0..2 {
            let (status, saved) =
                send(&fixture, request("POST", LIST, true, rule("npm test"))).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(saved["rules"].as_array().unwrap().len(), 1);
        }
        let file = fixture.dir.path().join("command-allowlist.json");
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let (_, listed) = send(&fixture, request("GET", LIST, true, Value::Null)).await;
        let id = listed["rules"][0]["id"].as_str().unwrap().to_owned();
        assert_eq!(listed["rules"][0]["command"], "npm test");
        let (status, removed) = send(
            &fixture,
            request("DELETE", &format!("{LIST}/{id}"), true, Value::Null),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(removed["rules"], json!([]));
        let (status, _) = send(
            &fixture,
            request("DELETE", &format!("{LIST}/{id}"), true, Value::Null),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn a_task_carries_its_own_provider_and_folder() {
        let fixture = fixture("codex");
        let (status, listed) = send(
            &fixture,
            request("GET", &format!("{LIST}?threadId=t2"), true, Value::Null),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            listed["context"],
            json!({ "providerInstanceId": "side", "cwd": "/work/t2" })
        );
    }

    #[tokio::test]
    async fn refusals_follow_node() {
        let fixture = fixture("boxless");
        let (status, _) = send(&fixture, request("GET", LIST, false, Value::Null)).await;
        assert!(status.is_client_error());
        let (status, _) = send(&fixture, request("POST", LIST, false, rule("npm test"))).await;
        assert!(status.is_client_error());
        assert!(!fixture.dir.path().join("command-allowlist.json").exists());
        let cases = [
            (
                "GET",
                "/api/bots/ghost/command-allowlist".to_owned(),
                Value::Null,
                404,
                "no such bot",
            ),
            (
                "GET",
                format!("{LIST}?threadId="),
                Value::Null,
                400,
                "threadId must be a task id",
            ),
            (
                "GET",
                format!("{LIST}?threadId=t9"),
                Value::Null,
                404,
                "no such task",
            ),
            (
                "POST",
                LIST.to_owned(),
                json!({ "command": "ls" }),
                400,
                "Enter an exact command without secret values, an absolute working folder, and a provider.",
            ),
            (
                "POST",
                LIST.to_owned(),
                json!({ "command": "ls", "cwd": "work", "providerInstanceId": "main" }),
                400,
                "Enter an exact command without secret values, an absolute working folder, and a provider.",
            ),
            (
                "POST",
                LIST.to_owned(),
                json!({ "command": "ls", "cwd": "/a/../b", "providerInstanceId": "main" }),
                400,
                "Enter an exact command without secret values, an absolute working folder, and a provider.",
            ),
            (
                "POST",
                LIST.to_owned(),
                rule("ls"),
                400,
                "This provider does not supply structured command approvals.",
            ),
            (
                "POST",
                format!("{LIST}/x"),
                Value::Null,
                405,
                "Unsupported command allowlist operation",
            ),
            (
                "DELETE",
                LIST.to_owned(),
                Value::Null,
                405,
                "Unsupported command allowlist operation",
            ),
        ];
        for (method, uri, body, status, text) in cases {
            let (got, answer) = send(&fixture, request(method, &uri, true, body)).await;
            assert_eq!(
                (got.as_u16(), answer["error"].as_str()),
                (status, Some(text)),
                "{method} {uri}"
            );
        }
        let (status, _) = send(&fixture, request("PUT", LIST, true, Value::Null)).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn a_command_holding_a_credential_is_never_saved_or_echoed() {
        let fixture = fixture("codex");
        let command = format!("curl -H 'Authorization: Bearer {TOKEN}' https://example.com");
        let (status, answer) = send(&fixture, request("POST", LIST, true, rule(&command))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(!answer.to_string().contains(TOKEN));
        assert!(!fixture.dir.path().join("command-allowlist.json").exists());
    }

    #[tokio::test]
    async fn a_damaged_store_lists_nothing_and_is_never_written_over() {
        let fixture = fixture("codex");
        let file = fixture.dir.path().join("command-allowlist.json");
        std::fs::write(&file, b"{ not json").unwrap();
        let (status, listed) = send(&fixture, request("GET", LIST, true, Value::Null)).await;
        assert_eq!(
            (status, listed["rules"].clone()),
            (StatusCode::OK, json!([]))
        );
        let unreadable =
            "Saved command rules could not be read. Repair the rule store before changing them.";
        let (status, answer) = send(&fixture, request("POST", LIST, true, rule("npm test"))).await;
        assert_eq!(
            (status, answer["error"].as_str()),
            (StatusCode::SERVICE_UNAVAILABLE, Some(unreadable))
        );
        let (status, _) = send(
            &fixture,
            request("DELETE", &format!("{LIST}/abc"), true, Value::Null),
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(std::fs::read(&file).unwrap(), b"{ not json");
    }

    #[tokio::test]
    async fn a_bot_holds_at_most_two_hundred_commands() {
        let fixture = fixture("codex");
        for index in 0..200 {
            let (status, _) = send(
                &fixture,
                request("POST", LIST, true, rule(&format!("echo {index}"))),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
        }
        let (status, answer) = send(&fixture, request("POST", LIST, true, rule("echo full"))).await;
        assert_eq!(
            (status, answer["error"].as_str()),
            (
                StatusCode::BAD_REQUEST,
                Some("A bot may save at most 200 commands.")
            )
        );
        let (status, _) = send(&fixture, request("POST", LIST, true, rule("echo 7"))).await;
        assert_eq!(status, StatusCode::OK);
    }
}
