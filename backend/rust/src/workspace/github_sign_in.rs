//! GitHub sign-in for the server's own git and GitHub actions (pinned Node server/routes/github-sign-in.ts,
//! server/github/sign-in.ts; shapes in shared/github-sign-in.ts). This desktop backend is never a Team Cloud, so the one
//! audience is `owner`. It keeps a pasted token and reads OpenMausBot's own GitHub CLI sign-in folder; it never runs
//! GitHub CLI.
//!
//! Security invariant: no answer, log or error ever carries a token.
use super::admin_caller::admitted;
use super::{CompanionRead, outbound};
use crate::desktop::Desktop;
use axum::Json;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Extension, RawQuery, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

mod vault;
use vault::Vault;

const PATH: &str = "/api/github/sign-in";
const AUDIENCE: &str = "owner";
const TOKEN_BODY_MAX: usize = 4 * 1024;
const API: &str = "https://api.github.com/";
const CHECK_WITHIN: Duration = Duration::from_secs(20);
const ANSWER_MAX: usize = 1024 * 1024;
/// The GitHub CLI release the pinned Node installs on a first sign-in (server/github/gh-release.ts).
const GH_PINNED: &str = "2.103.3";

#[derive(Clone)]
struct SignInRoutes {
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
    known: Arc<Mutex<Option<Value>>>,
}

pub(super) fn router(desktop: Arc<Desktop>, lease: Arc<Mutex<WorkspaceLease>>) -> Router {
    Router::new()
        .route(PATH, any(serve))
        .route("/api/github/sign-in/", any(serve))
        .route("/api/github/sign-in/{*action}", any(serve))
        .with_state(SignInRoutes {
            desktop,
            lease,
            known: Arc::new(Mutex::new(None)),
        })
}

fn answer(status: StatusCode, body: Value) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

fn refused(status: StatusCode, error: &str) -> Response {
    answer(status, json!({ "error": error }))
}

fn failed() -> Response {
    refused(
        StatusCode::INTERNAL_SERVER_ERROR,
        "GitHub sign-in did not work this time. Try again.",
    )
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

fn login_ok(login: &str) -> bool {
    let bytes = login.as_bytes();
    (1..=39).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
}

fn token_ok(token: &str) -> bool {
    (20..=255).contains(&token.len())
        && token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

/// `parseScopes`: `repo, read:org` or `'gist', 'repo'`, sorted, each kept once.
fn scopes(header: Option<&str>) -> Vec<String> {
    let mut found: Vec<String> = header
        .unwrap_or_default()
        .split(',')
        .map(|one| {
            let one = one.trim();
            let one = one.strip_prefix('\'').unwrap_or(one);
            one.strip_suffix('\'').unwrap_or(one).trim().to_owned()
        })
        .filter(|one| {
            (1..=40).contains(&one.len())
                && one
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte == b':' || byte == b'_')
        })
        .collect();
    found.sort();
    found.dedup();
    found
}

fn folder(directory: &Path) -> PathBuf {
    directory.join("github").join(AUDIENCE)
}

/// gh's terminal codes and line endings dropped, as Node's `plain`.
fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' || c == '\u{9b}' {
            if c == '\u{1b}' && chars.peek() != Some(&'[') {
                chars.next();
                continue;
            }
            if c == '\u{1b}' {
                chars.next();
            }
            for next in chars.by_ref() {
                if ('\u{40}'..='\u{7e}').contains(&next) {
                    break;
                }
            }
            continue;
        }
        out.push(c);
    }
    out.replace("\r\n", "\n").replace('\r', "\n")
}

/// `hostsFileLogin`: the `user:` under `github.com:` in gh's hosts.yml. Outer None: no readable file.
fn own_login(directory: &Path) -> Option<Option<String>> {
    let text = std::fs::read_to_string(folder(directory).join("config").join("hosts.yml")).ok()?;
    let mut in_host = false;
    for line in plain(&text).split('\n') {
        if line.starts_with(|c: char| !c.is_whitespace()) {
            in_host = line
                .strip_prefix("github.com:")
                .is_some_and(|rest| rest.trim().is_empty());
        } else if in_host
            && let Some(rest) = line.trim_start().strip_prefix("user:")
            && line.starts_with(char::is_whitespace)
        {
            let value = rest.trim();
            if !value.is_empty() && !value.contains(char::is_whitespace) {
                return Some(Some(value.to_owned()).filter(|login| login_ok(login)));
            }
        }
    }
    Some(None)
}

/// `pinnedOnDisk`: the app's GitHub CLI folder names the pinned version as installed.
fn pinned_on_disk(directory: &Path) -> bool {
    std::fs::read(directory.join("tools/standalone/github-cli/current.json"))
        .ok()
        .and_then(|bytes| omb_backend::json_input::from_slice::<Value>(&bytes).ok())
        .is_some_and(|pointer| pointer.get("version").and_then(Value::as_str) == Some(GH_PINNED))
}

enum Checked {
    Known(Value),
    Unreachable,
}

/// GitHub's API address. A `contract-fixture` build takes a stand-in on 127.0.0.1 from `OMB_TEST_GITHUB_API`; a release
/// build has no such variable and always asks GitHub.
fn api_base() -> url::Url {
    #[cfg(feature = "contract-fixture")]
    let stand_in = std::env::var("OMB_TEST_GITHUB_API").ok();
    #[cfg(not(feature = "contract-fixture"))]
    let stand_in: Option<String> = None;
    api_base_for(stand_in.as_deref())
}

fn api_base_for(stand_in: Option<&str>) -> url::Url {
    #[cfg(feature = "contract-fixture")]
    if let Some(base) = stand_in.and_then(outbound::stand_in) {
        return base;
    }
    #[cfg(not(feature = "contract-fixture"))]
    let _ = stand_in;
    url::Url::parse(API).expect("GitHub's address is a constant")
}

/// `checkToken`: GitHub's word on a token. Only 401 is a refusal; a 403 is also how it answers a rate limit.
async fn check_token(token: &str, saved_login: Option<&str>) -> Checked {
    let Ok(url) = api_base().join("user") else {
        return Checked::Unreachable;
    };
    let headers = [
        ("authorization", format!("Bearer {token}")),
        ("accept", "application/vnd.github+json".to_owned()),
        ("user-agent", "OpenMausBot".to_owned()),
        ("x-github-api-version", "2022-11-28".to_owned()),
    ];
    let Ok(reply) = outbound::exchange(
        &url,
        Method::GET,
        &headers,
        Vec::new(),
        ANSWER_MAX,
        CHECK_WITHIN,
    )
    .await
    else {
        return Checked::Unreachable;
    };
    if reply.status == 401 {
        return Checked::Known(json!({
            "state": "invalid", "login": saved_login, "source": "token",
            "reason": "GitHub no longer accepts this token. Paste a new one.",
        }));
    }
    if !(200..300).contains(&reply.status) {
        return Checked::Unreachable;
    }
    let said = reply
        .body
        .as_deref()
        .and_then(|bytes| omb_backend::json_input::from_slice::<Value>(bytes).ok())
        .and_then(|body| body.get("login").and_then(Value::as_str).map(str::to_owned))
        .filter(|login| login_ok(login));
    let Some(login) = said.or_else(|| saved_login.map(str::to_owned)) else {
        return Checked::Unreachable;
    };
    let granted = scopes(
        reply
            .headers
            .get("x-oauth-scopes")
            .and_then(|value| value.to_str().ok()),
    );
    Checked::Known(json!({
        "state": "signed-in", "login": login, "source": "token", "scopes": granted, "checkedAt": now_ms(),
    }))
}

fn source(known: Option<&Value>) -> Option<&str> {
    known
        .and_then(|known| known.get("source"))
        .and_then(Value::as_str)
}

/// `readStatus` without GitHub CLI: an own sign-in folder shows signed in, unchecked, as Node shows it when it has no gh
/// to ask.
async fn read_status(directory: &Path, known: &mut Option<Value>, check: bool) -> Value {
    let ask = check || known.is_none();
    if let Some(login) = own_login(directory) {
        if ask || source(known.as_ref()) != Some("mausbot") {
            *known = Some(json!({
                "state": "signed-in", "login": login.unwrap_or_else(|| "unknown".into()),
                "source": "mausbot", "scopes": [], "checkedAt": null,
            }));
        }
        return known.clone().unwrap_or(Value::Null);
    }
    if let Some(saved) = Vault::at(directory).token(AUDIENCE) {
        if ask || source(known.as_ref()) != Some("token") {
            *known = Some(match check_token(&saved.token, Some(&saved.login)).await {
                Checked::Known(status) => status,
                Checked::Unreachable => json!({
                    "state": "signed-in", "login": saved.login, "source": "token", "scopes": [], "checkedAt": null,
                }),
            });
        }
        return known.clone().unwrap_or(Value::Null);
    }
    *known = None;
    json!({ "state": "signed-out", "download": !pinned_on_disk(directory) })
}

async fn token_body(body: Body) -> Option<String> {
    let bytes = to_bytes(body, TOKEN_BODY_MAX + 1).await.ok()?;
    if bytes.len() > TOKEN_BODY_MAX {
        return None;
    }
    if bytes.is_empty() {
        return None;
    }
    let body: Value = omb_backend::json_input::from_str(&String::from_utf8_lossy(&bytes)).ok()?;
    body.get("token")?.as_str().map(str::to_owned)
}

fn remove_folder(directory: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(folder(directory)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

async fn serve(
    State(routes): State<SignInRoutes>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    companion: Option<Extension<CompanionRead>>,
    body: Body,
) -> Response {
    let caller = match admitted(&routes.desktop, &headers, &companion, &method) {
        Ok(caller) => caller,
        Err(refusal) => return *refusal,
    };
    let answered = handle(&routes, method, uri, headers, query, body).await;
    caller.respond(answered)
}

async fn handle(
    routes: &SignInRoutes,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    query: Option<String>,
    body: Body,
) -> Response {
    let action = uri.path().strip_prefix(PATH).and_then(|rest| match rest {
        "" => Some(None),
        rest => rest.strip_prefix('/').map(Some),
    });
    let Some(action) = action else {
        return refused(StatusCode::NOT_FOUND, "not found");
    };
    if action.is_some_and(|action| !["start", "cancel", "token", "sign-out"].contains(&action)) {
        return refused(StatusCode::NOT_FOUND, "not found");
    }
    let expected = if action.is_none() {
        Method::GET
    } else {
        Method::POST
    };
    if method != expected {
        return refused(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
    }
    let pasted = if action == Some("token") {
        Some(token_body(body).await)
    } else {
        None
    };
    let mut known = routes.known.lock().await;
    let lease = routes.lease.lock().await;
    if lease.ensure_current().is_err() {
        return failed();
    }
    let directory = lease.directory().to_path_buf();
    match action {
        None => {
            let check = url::form_urlencoded::parse(query.as_deref().unwrap_or("").as_bytes())
                .find(|(key, _)| key == "check")
                .is_some_and(|(_, value)| value == "1");
            answer(
                StatusCode::OK,
                read_status(&directory, &mut known, check).await,
            )
        }
        Some("start") => {
            if own_login(&directory).is_some() {
                return refused(
                    StatusCode::CONFLICT,
                    "GitHub is already signed in here. Sign out first to use another account.",
                );
            }
            refused(
                StatusCode::NOT_IMPLEMENTED,
                "This backend does not sign in with GitHub CLI yet. Paste a GitHub token instead.",
            )
        }
        Some("cancel") => answer(
            StatusCode::OK,
            read_status(&directory, &mut known, false).await,
        ),
        Some("sign-out") => {
            let vault = Vault::at(&directory);
            let saved = vault.token(AUDIENCE).is_some();
            if own_login(&directory).is_some() || folder(&directory).exists() || saved {
                if remove_folder(&directory).is_err() {
                    return failed();
                }
                if saved && vault.set(AUDIENCE, None, now_ms()).is_err() {
                    return failed();
                }
                *known = None;
            }
            answer(
                StatusCode::OK,
                read_status(&directory, &mut known, false).await,
            )
        }
        _ => {
            let Some(Some(raw)) = pasted else {
                return refused(StatusCode::BAD_REQUEST, "Paste a GitHub token.");
            };
            let token = omb_backend::js_data::trim(&raw).to_owned();
            if !token_ok(&token) {
                return refused(
                    StatusCode::BAD_REQUEST,
                    "Paste a GitHub token: it starts with github_pat_ (fine-grained) or ghp_.",
                );
            }
            drop(lease);
            let checked = check_token(&token, None).await;
            let Checked::Known(checked) = checked else {
                return refused(
                    StatusCode::BAD_GATEWAY,
                    "GitHub could not check the token just now. Try again in a minute.",
                );
            };
            if checked["state"] != "signed-in" {
                return refused(
                    StatusCode::BAD_REQUEST,
                    "GitHub did not accept this token. Check it and paste it again.",
                );
            }
            let lease = routes.lease.lock().await;
            if lease.ensure_current().is_err() || remove_folder(&directory).is_err() {
                return failed();
            }
            let login = checked["login"].as_str().unwrap_or_default();
            if Vault::at(&directory)
                .set(AUDIENCE, Some((&token, login)), now_ms())
                .is_err()
            {
                return failed();
            }
            drop(lease);
            *known = Some(checked.clone());
            answer(StatusCode::OK, checked)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(feature = "contract-fixture"))]
    #[test]
    fn a_release_build_asks_github_whatever_stand_in_it_is_given() {
        for given in [
            "http://127.0.0.1:4100",
            "http://127.0.0.1:4100/",
            "https://evil.example/",
            "http://localhost:1",
        ] {
            assert_eq!(api_base_for(Some(given)).as_str(), API, "{given}");
        }
        assert_eq!(api_base().as_str(), API);
    }

    #[cfg(feature = "contract-fixture")]
    #[test]
    fn a_fixture_build_takes_a_stand_in_on_127_0_0_1_only() {
        assert_eq!(
            api_base_for(Some("http://127.0.0.1:4100")).as_str(),
            "http://127.0.0.1:4100/"
        );
        for refused in [
            "http://localhost:4100",
            "https://127.0.0.1:4100",
            "http://127.0.0.1:4100/x",
            "https://evil.example/",
            "",
        ] {
            assert_eq!(api_base_for(Some(refused)).as_str(), API, "{refused}");
        }
        assert_eq!(api_base_for(None).as_str(), API);
    }

    #[test]
    fn the_token_check_goes_to_the_user_endpoint() {
        assert_eq!(
            api_base_for(None).join("user").unwrap().as_str(),
            "https://api.github.com/user"
        );
    }
}
