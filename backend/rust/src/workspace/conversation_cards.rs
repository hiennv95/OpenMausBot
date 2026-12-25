//! A bot's Connect and Sign in cards (pinned Node server/routes/connectors.ts and sign-in-cards.ts) and its Slack page
//! link (hosted-slack.ts), on a backend whose turns never put such a card up: a card that isn't there is answered as
//! Node answers it, and settling one an earlier Node left is refused before anything is written, because it would
//! resume a paused turn.
use super::admin_caller::admitted;
use super::{CompanionRead, secret_cards, webhooks::roster};
use crate::desktop::Desktop;
use axum::body::{Body, to_bytes};
use axum::extract::{Extension, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::any};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::Mutex;

const BODY_MAX: usize = 1_000_000;
const NOT_HERE: &str =
    "This backend does not settle connection and sign-in cards yet, so nothing was changed.";

#[derive(Clone)]
struct Cards {
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
}

pub(super) fn router(desktop: Arc<Desktop>, lease: Arc<Mutex<WorkspaceLease>>) -> Router {
    Router::new()
        .route(
            "/api/bots/{id}/connector-cards/{message}/{action}",
            any(serve),
        )
        .route(
            "/api/bots/{id}/sign-in-cards/{message}/{action}",
            any(serve),
        )
        .route("/api/bots/{id}/slack-management", any(serve))
        .with_state(Cards { desktop, lease })
}

fn answer(status: StatusCode, body: Value) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

fn error(status: StatusCode, text: &str) -> Response {
    answer(status, json!({ "error": text }))
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Kind {
    Connector,
    SignIn,
}

impl Kind {
    fn is(self, message: &Value) -> bool {
        match self {
            Self::Connector => message["kind"] == "connector" && message["connector"].is_object(),
            Self::SignIn => message["signIn"].is_object(),
        }
    }

    fn missing(self) -> &'static str {
        match self {
            Self::Connector => "no such connection request",
            Self::SignIn => "no such sign-in request",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Asked<'a> {
    Card {
        kind: Kind,
        bot: &'a str,
        message: &'a str,
    },
    Slack {
        bot: &'a str,
    },
}

fn word(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn asked<'a>(method: &Method, path: &'a str) -> Option<Asked<'a>> {
    let parts: Vec<&str> = path.strip_prefix("/api/bots/")?.split('/').collect();
    match parts.as_slice() {
        [bot, "slack-management"] if word(bot) && *method == Method::GET => {
            Some(Asked::Slack { bot })
        }
        [
            bot,
            "connector-cards",
            message,
            "authorize" | "status" | "resume" | "dismiss",
        ] if word(bot) && word(message) => Some(Asked::Card {
            kind: Kind::Connector,
            bot,
            message,
        }),
        [bot, "sign-in-cards", message, "done" | "cancel"]
            if word(bot) && word(message) && *method == Method::POST =>
        {
            Some(Asked::Card {
                kind: Kind::SignIn,
                bot,
                message,
            })
        }
        _ => None,
    }
}

async fn thread_of(method: &Method, uri: &Uri, body: Body) -> Result<String, Response> {
    if *method == Method::GET {
        return Ok(uri
            .query()
            .and_then(|query| {
                url::form_urlencoded::parse(query.as_bytes())
                    .find(|(name, _)| name == "threadId")
                    .map(|(_, value)| value.into_owned())
            })
            .unwrap_or_default());
    }
    if *method != Method::POST {
        return Ok(String::new());
    }
    let bytes = to_bytes(body, BODY_MAX)
        .await
        .map_err(|_| error(StatusCode::PAYLOAD_TOO_LARGE, "body too large"))?;
    if bytes.is_empty() {
        return Ok(String::new());
    }
    let body: Value = omb_backend::json_input::from_slice(&bytes)
        .map_err(|_| error(StatusCode::BAD_REQUEST, "invalid JSON body"))?;
    Ok(body["threadId"].as_str().unwrap_or_default().to_owned())
}

fn settle(lease: &WorkspaceLease, asked: &Asked<'_>, thread: &str) -> Response {
    let unavailable = || {
        error(
            StatusCode::SERVICE_UNAVAILABLE,
            "The conversation could not be read",
        )
    };
    match *asked {
        Asked::Slack { bot } => {
            let Ok(roster) = roster(lease) else {
                return unavailable();
            };
            let shown = roster["bots"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|record| record["id"] == bot && record["hidden"] != true);
            if shown {
                answer(StatusCode::OK, json!({ "available": false }))
            } else {
                error(StatusCode::NOT_FOUND, "no such bot")
            }
        }
        Asked::Card { kind, bot, message } => {
            match secret_cards::conversation_message(lease, bot, thread, message) {
                Err(refused) => *refused,
                Ok(Some(row)) if kind.is(&row) => error(StatusCode::NOT_IMPLEMENTED, NOT_HERE),
                Ok(_) => error(StatusCode::NOT_FOUND, kind.missing()),
            }
        }
    }
}

async fn serve(
    State(cards): State<Cards>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    body: Body,
) -> Response {
    let caller = match admitted(&cards.desktop, &headers, &companion, &method) {
        Ok(caller) => caller,
        Err(refused) => return *refused,
    };
    let Some(asked) = asked(&method, uri.path()) else {
        return caller.respond(error(
            StatusCode::NOT_FOUND,
            &format!("no route: {method} {}", uri.path()),
        ));
    };
    let thread = match thread_of(&method, &uri, body).await {
        Ok(thread) => thread,
        Err(refused) => return caller.respond(refused),
    };
    let lease = cards.lease.lock().await;
    let answered = if lease.ensure_current().is_err() {
        error(
            StatusCode::SERVICE_UNAVAILABLE,
            "The conversation could not be read",
        )
    } else {
        settle(&lease, &asked, &thread)
    };
    caller.respond(answered)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_nodes_card_routes_are_read() {
        assert_eq!(
            asked(&Method::POST, "/api/bots/b1/connector-cards/m1/authorize"),
            Some(Asked::Card {
                kind: Kind::Connector,
                bot: "b1",
                message: "m1"
            })
        );
        assert_eq!(
            asked(&Method::GET, "/api/bots/b1/slack-management"),
            Some(Asked::Slack { bot: "b1" })
        );
        for (method, path) in [
            (Method::GET, "/api/bots/b1/sign-in-cards/m1/done"),
            (Method::POST, "/api/bots/b1/sign-in-cards/m1/save-login"),
            (Method::POST, "/api/bots/b1/sign-in-cards/m1/use-login"),
            (Method::POST, "/api/bots/b1/slack-management"),
            (Method::POST, "/api/bots/b1/connector-cards/m%2F1/resume"),
        ] {
            assert_eq!(asked(&method, path), None, "{path}");
        }
    }

    #[test]
    fn a_card_of_another_kind_is_not_the_one_asked_for() {
        let connector = json!({ "kind": "connector", "connector": { "slug": "gmail" } });
        let sign_in = json!({ "kind": "text", "signIn": { "url": "https://a.test" } });
        assert!(Kind::Connector.is(&connector) && !Kind::SignIn.is(&connector));
        assert!(Kind::SignIn.is(&sign_in) && !Kind::Connector.is(&sign_in));
    }
}
