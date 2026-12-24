use std::path::PathBuf;
use std::sync::{Arc, Weak};

use axum::Router;
use axum::extract::Request;
use axum::http::{Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use omb_backend::data::tools::DataService;
use omb_backend::harness_mcp::Capability;
use omb_backend::skills::manage::SkillCards;
use serde_json::{Value, json};

use super::gate::{Gate, Rule, Scope, gate};
use super::skill_tools::WorkspaceCards;
use super::skills::WorkspaceSkills;
use crate::desktop::Desktop;
use crate::workspace::Workspace;

fn id_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn card_image(tail: &str) -> bool {
    let Some(card) = tail
        .strip_prefix("cards/c_")
        .and_then(|rest| rest.strip_suffix("/image"))
    else {
        return false;
    };
    !card.is_empty() && card.bytes().all(|byte| byte.is_ascii_digit())
}

/// Pinned Node's `requiredScope` and `companion/src/routes.ts`: a member and a paired phone reach only the sheet, a page
/// of a table or card, and a chart card's picture; running, changing and exporting stay an admin's.
fn rule(method: &Method, path: &str) -> (Scope, bool) {
    let client = path
        .strip_prefix("/api/bots/")
        .and_then(|rest| rest.split_once('/'))
        .filter(|(bot, _)| id_segment(bot))
        .and_then(|(_, tail)| tail.strip_prefix("data"))
        .is_some_and(|tail| match (method.as_str(), tail) {
            ("GET", "") | ("POST", "/page") => true,
            ("GET", tail) => tail.strip_prefix('/').is_some_and(card_image),
            _ => false,
        });
    (if client { Scope::Client } else { Scope::Admin }, client)
}

/// Pinned Node answers a path no route takes with its own JSON, where the Data routes' matcher answers an empty 404.
fn no_route(method: &Method, path: &str) -> Response {
    (
        StatusCode::NOT_FOUND,
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        json!({ "error": format!("no route: {method} {path}") }).to_string(),
    )
        .into_response()
}

async fn named_no_route(request: Request, next: Next) -> Response {
    let (method, path) = (request.method().clone(), request.uri().path().to_owned());
    let response = next.run(request).await;
    let empty = response.status() == StatusCode::NOT_FOUND
        && response.headers().get(header::CONTENT_TYPE).is_none();
    if empty {
        no_route(&method, &path)
    } else {
        response
    }
}

async fn trailing_slash(request: Request) -> Response {
    no_route(request.method(), request.uri().path())
}

/// The Data tab's routes behind the workspace's gate.
pub(crate) fn data_router(
    desktop: Arc<Desktop>,
    data: Arc<DataService>,
    workspace: Weak<Workspace>,
) -> Router {
    let rule: Rule = rule;
    omb_backend::data::routes::router(data, move |bot| {
        workspace
            .upgrade()
            .is_some_and(|workspace| workspace.has_bot(bot))
    })
    .route("/api/bots/{id}/data/", any(trailing_slash))
    .layer(axum::middleware::from_fn(named_no_route))
    .layer(axum::middleware::from_fn_with_state(
        Gate { desktop, rule },
        gate,
    ))
}

/// `dataExportRoots`: the person's Downloads when it exists, the bot's working folder and its workspace folder.
pub(crate) fn export_roots(skills: &WorkspaceSkills, bot: &str) -> Vec<PathBuf> {
    let downloads = std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Downloads"));
    let cwd = skills
        .raw_bot(bot)
        .and_then(|record| record["cwd"].as_str().map(PathBuf::from))
        .filter(|cwd| !cwd.as_os_str().is_empty());
    downloads
        .filter(|downloads| downloads.exists())
        .into_iter()
        .chain(cwd)
        .chain([skills.directory.join("workspaces").join(bot)])
        .collect()
}

/// `onShow`: the card a bot's `data_show` made goes into the conversation the turn runs in.
pub(crate) fn post_shown(skills: &WorkspaceSkills, turn: &Capability, card: &Value) {
    let Some(bot) = skills.raw_bot(&turn.bot_id) else {
        return;
    };
    let mut message = json!({
        "role": "bot",
        "kind": "activity",
        "tool": { "name": "data_show", "ok": true },
        "dataResult": {
            "botId": turn.bot_id,
            "cardId": card["id"],
            "title": card["title"],
            "kind": card["kind"],
            "sql": card["sql"],
        },
    });
    let cards = WorkspaceCards {
        workspace: skills.workspace.clone(),
        skills: skills.clone(),
    };
    if cards.in_room(&turn.thread_id) {
        message["from"] =
            json!({ "botId": turn.bot_id, "name": bot["name"], "color": bot["color"] });
    }
    for key in ["cardId", "title", "kind", "sql"] {
        if message["dataResult"][key].is_null()
            && let Some(result) = message["dataResult"].as_object_mut()
        {
            result.remove(key);
        }
    }
    let _ = cards.append(&turn.thread_id, message);
}
