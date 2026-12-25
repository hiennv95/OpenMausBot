//! The Share buttons of a learned skill (`routes/skill-share.ts` of pinned Node): a receipt's, and the Skills page's.

use std::sync::{Arc, LazyLock};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use regex::Regex;
use serde_json::{Value, json};

use super::bot::BotSkills;
use super::manage::{SkillCards, SkillManage};

const MAX_BODY_BYTES: usize = 1024 * 1024;

/// What the Share routes need of the app.
pub trait ShareRoutes: Send + Sync + 'static {
    fn skills(&self) -> &BotSkills;
    fn cards(&self) -> &dyn SkillCards;
    fn bot_exists(&self, bot_id: &str) -> bool;
    /// `cardAnswerRefusal`: why this request may not answer the conversation's cards, or None.
    fn card_refusal(
        &self,
        headers: &HeaderMap,
        thread_id: &str,
        request_id: &str,
    ) -> Option<String>;
}

pub fn router(source: Arc<dyn ShareRoutes>) -> Router {
    Router::new()
        .route("/api/threads/{thread}/share-skill", any(answer))
        .route("/api/bots/{id}/skills/{name}/share", any(answer))
        .with_state(source)
}

fn reply(status: u16, body: &Value) -> Response {
    (
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        [(header::CONTENT_TYPE, "application/json")],
        body.to_string(),
    )
        .into_response()
}

async fn answer(State(source): State<Arc<dyn ShareRoutes>>, request: Request) -> Response {
    static THREAD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\A/api/threads/([\w-]+)/share-skill\z").expect("share-skill path")
    });
    static BOT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\A/api/bots/([\w-]+)/skills/([a-z0-9-]+)/share\z").expect("skill share path")
    });
    let path = request.uri().path().to_owned();
    if request.method() != Method::POST {
        return reply(
            404,
            &json!({ "error": format!("no route: {} {path}", request.method()) }),
        );
    }
    let headers = request.headers().clone();
    if let Some(found) = THREAD.captures(&path) {
        let thread = found[1].to_owned();
        if source.cards().share_mode() == "off" {
            return reply(
                404,
                &json!({ "error": "sharing learned skills is not enabled" }),
            );
        }
        let body = match body_json(request.into_body()).await {
            Ok(body) => body,
            Err((status, error)) => return reply(status, &json!({ "error": error })),
        };
        let request_id = body
            .get("requestId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if request_id.is_empty() {
            return reply(400, &json!({ "error": "requestId is required" }));
        }
        if let Some(refusal) = source.card_refusal(&headers, &thread, &request_id) {
            return reply(403, &json!({ "error": refusal }));
        }
        return tokio::task::spawn_blocking(move || {
            let (status, body) = SkillManage {
                skills: source.skills(),
                cards: source.cards(),
            }
            .share_from_receipt(&thread, &request_id);
            reply(status, &body)
        })
        .await
        .unwrap_or_else(|error| reply(500, &json!({ "error": error.to_string() })));
    }
    if let Some(found) = BOT.captures(&path) {
        let (bot, name) = (found[1].to_owned(), found[2].to_owned());
        return tokio::task::spawn_blocking(move || {
            let manage = SkillManage {
                skills: source.skills(),
                cards: source.cards(),
            };
            if source.cards().share_mode() == "off" {
                return reply(
                    404,
                    &json!({ "error": "sharing learned skills is not enabled" }),
                );
            }
            if !source.bot_exists(&bot) {
                return reply(404, &json!({ "error": "no such bot" }));
            }
            let (status, body) = manage.share_route(&bot, &name);
            reply(status, &body)
        })
        .await
        .unwrap_or_else(|error| reply(500, &json!({ "error": error.to_string() })));
    }
    StatusCode::NOT_FOUND.into_response()
}

async fn body_json(body: Body) -> Result<Value, (u16, &'static str)> {
    let bytes = to_bytes(body, MAX_BODY_BYTES)
        .await
        .map_err(|_| (413, "body too large"))?;
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    crate::json_input::from_slice::<Value>(&bytes).map_err(|_| (400, "invalid JSON body"))
}
