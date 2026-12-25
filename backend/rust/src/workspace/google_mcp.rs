//! The Google card's routes (pinned Node server/routes/google-mcp.ts, server/google-connection.ts): which Google services
//! are on, which Google app signs in, and the one sign-in they share. Each service is an ordinary URL entry of
//! config.json `mcpServers` under the name kept for it.
//!
//! Security: no answer carries a client secret or a token.
use super::mcp_sign_ins::{self, SignIns};
use super::outbound;
use crate::desktop::Desktop;
use axum::Json;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use base64::Engine;
use omb_backend::js_data::trim;
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Map, Value, json};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

mod config_save;
mod services;
mod stored;
use services::{ACCOUNT_KEY, ACCOUNT_URL, SERVICES, Service};

const BODY_MAX: usize = 16_384;
const MAX_SERVERS: usize = 100;
const REVOKE_WITHIN: Duration = Duration::from_secs(10);
const REVOKE_ANSWER_MAX: usize = 256 * 1024;

#[derive(Clone)]
struct GoogleRoutes {
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
}

pub(super) fn router(desktop: Arc<Desktop>, lease: Arc<Mutex<WorkspaceLease>>) -> Router {
    Router::new()
        .route("/api/mcp/google", any(serve))
        .route("/api/mcp/google/check", any(serve))
        .with_state(GoogleRoutes { desktop, lease })
}

fn answer(status: StatusCode, body: Value) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

fn refused(status: StatusCode, error: &str) -> Response {
    answer(status, json!({ "error": error }))
}

fn unsupported(what: &str) -> Response {
    refused(
        StatusCode::NOT_IMPLEMENTED,
        &format!("This backend does not keep Google services with {what} yet"),
    )
}

fn unavailable() -> Response {
    refused(
        StatusCode::SERVICE_UNAVAILABLE,
        "The Google connection could not be read or saved",
    )
}

/// What config.json keeps under a service's name: nothing, a server of another kind (`Taken`), or the service's entry
/// as pinned Node's `parseStoredMcpServer` reads it.
enum Entry {
    Absent,
    Taken,
    Kept(Map<String, Value>),
}

impl Entry {
    fn oauth(&self) -> Option<&Map<String, Value>> {
        match self {
            Entry::Kept(entry) => entry.get("oauth").and_then(Value::as_object),
            _ => None,
        }
    }

    fn on(&self) -> bool {
        matches!(self, Entry::Kept(entry) if entry.get("enabled") == Some(&Value::Bool(true)))
            && self.scopes().is_some_and(|scopes| !scopes.is_empty())
    }

    fn scopes(&self) -> Option<&Vec<Value>> {
        self.oauth()?.get("scopes")?.as_array()
    }
}

fn oauth_of(raw: &Map<String, Value>) -> Value {
    let mut scopes: Vec<Value> = Vec::new();
    for scope in raw
        .get("scopes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if !scopes.contains(scope) {
            scopes.push(scope.clone());
        }
    }
    let client = raw
        .get("clientId")
        .and_then(Value::as_str)
        .map(trim)
        .filter(|id| !id.is_empty());
    let mut out = Map::new();
    let Some(client) = client else {
        out.insert("scopes".into(), Value::Array(scopes));
        return Value::Object(out);
    };
    out.insert("clientId".into(), client.into());
    if let Some(secret) = raw.get("clientSecret") {
        out.insert("clientSecret".into(), secret.clone());
    }
    if !scopes.is_empty() {
        out.insert("scopes".into(), Value::Array(scopes));
    }
    if let Some(uri) = raw
        .get("redirectUri")
        .and_then(Value::as_str)
        .map(trim)
        .filter(|uri| !uri.is_empty())
    {
        out.insert("redirectUri".into(), uri.into());
    }
    Value::Object(out)
}

fn entry_of(servers: &Map<String, Value>, service: &Service) -> Entry {
    let name = service.name();
    let Some(raw) = servers.get(&name) else {
        return Entry::Absent;
    };
    let fields = match raw.as_object() {
        Some(fields) if stored::plain_remote(&name, raw) => fields,
        _ => return Entry::Taken,
    };
    let url = fields
        .get("url")
        .and_then(Value::as_str)
        .map(trim)
        .unwrap_or_default();
    if url != service.url {
        return Entry::Taken;
    }
    let mut entry = Map::new();
    entry.insert(
        "type".into(),
        fields.get("type").cloned().unwrap_or_else(|| "http".into()),
    );
    entry.insert("url".into(), url.into());
    let headers: Map<String, Value> = fields
        .get("headers")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(name, value)| {
            (
                name.clone(),
                trim(value.as_str().unwrap_or_default()).into(),
            )
        })
        .collect();
    entry.insert("headers".into(), Value::Object(headers));
    if let Some(oauth) = fields.get("oauth").and_then(Value::as_object) {
        entry.insert("oauth".into(), oauth_of(oauth));
    }
    entry.insert(
        "enabled".into(),
        (fields.get("enabled") != Some(&Value::Bool(false))).into(),
    );
    if let Some(budget) = fields.get("resultBudget") {
        entry.insert("resultBudget".into(), budget.clone());
    }
    if fields.get("apps") == Some(&Value::Bool(false)) {
        entry.insert("apps".into(), false.into());
    }
    if let Some(bot) = fields.get("bot") {
        entry.insert("bot".into(), bot.clone());
    }
    Entry::Kept(entry)
}

/// `googleClient`: the person's own app, from the first service entry that names a client ID. MausBot's own app is
/// only ever on a personal Cloud, through the hosted relay, so it is never one here.
fn own_app(servers: &Map<String, Value>) -> Option<Map<String, Value>> {
    SERVICES.iter().find_map(|service| {
        let entry = entry_of(servers, service);
        let oauth = entry.oauth()?;
        oauth
            .get("clientId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(|_| oauth.clone())
    })
}

fn text<'a>(record: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    record.get(key).and_then(Value::as_str)
}

fn signed_in(record: &Map<String, Value>) -> bool {
    text(record, "state") == Some("signed-in") && record.get("tokens").is_some()
}

/// `googleServiceGranted` with the person's own app: every scope the service needs is in the grant.
fn granted(record: Option<&Map<String, Value>>, service: &Service) -> bool {
    let Some(record) = record.filter(|record| signed_in(record)) else {
        return false;
    };
    let held: Vec<&str> = record
        .get("tokens")
        .and_then(|tokens| tokens.get("scope"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .split_whitespace()
        .collect();
    service
        .scopes()
        .iter()
        .all(|scope| held.contains(&scope.as_str()))
}

fn status(servers: &Map<String, Value>, sign_ins: &SignIns) -> Value {
    let record = sign_ins.get(ACCOUNT_KEY, ACCOUNT_URL);
    let mut listed = Vec::new();
    let mut on = Vec::new();
    for service in &SERVICES {
        let entry = entry_of(servers, service);
        let taken = matches!(entry, Entry::Taken);
        let signed = !taken && granted(record.as_ref(), service);
        let mut row = Map::new();
        row.insert("id".into(), service.id.into());
        row.insert("name".into(), service.name().into());
        row.insert("on".into(), entry.on().into());
        row.insert("signedIn".into(), signed.into());
        if taken {
            row.insert("taken".into(), true.into());
        }
        if entry.on() {
            on.push(signed);
        }
        listed.push(Value::Object(row));
    }
    let account = if on.is_empty() {
        "none"
    } else if on.iter().all(|signed| *signed) {
        "signed-in"
    } else {
        "needs-sign-in"
    };
    let app = match own_app(servers) {
        Some(oauth) => json!({ "source": "own", "clientId": oauth["clientId"] }),
        None => json!({ "source": "none" }),
    };
    let mut body = Map::new();
    body.insert("account".into(), account.into());
    body.insert("app".into(), app);
    body.insert("redirectUri".into(), services::redirect_uri().into());
    body.insert("services".into(), Value::Array(listed));
    if let Some(held) = record
        .as_ref()
        .filter(|held| text(held, "state") == Some("signed-in"))
    {
        if let Some(email) = text(held, "account").filter(|email| !email.is_empty()) {
            body.insert("email".into(), email.into());
        }
        if let Some(problem) = text(held, "refused") {
            body.insert("problem".into(), problem.into());
        }
    }
    Value::Object(body)
}

fn read_servers(directory: &Path) -> Result<Map<String, Value>, ()> {
    let bytes = match std::fs::read(directory.join("config.json")) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(_) => return Err(()),
    };
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    let config: Value = omb_backend::json_input::from_slice(bytes).map_err(|_| ())?;
    match config.as_object().ok_or(())?.get("mcpServers") {
        None => Ok(Map::new()),
        Some(Value::Object(servers)) => Ok(servers.clone()),
        Some(_) => Err(()),
    }
}

enum AppInput {
    Keep,
    Clear,
    Set {
        client_id: String,
        secret: Option<Value>,
    },
}

fn app_input(body: &Value) -> Option<AppInput> {
    match body.get("app") {
        None => Some(AppInput::Keep),
        Some(Value::Null) => Some(AppInput::Clear),
        Some(Value::Object(app)) => {
            let client_id = app.get("clientId")?.as_str()?.to_owned();
            let secret = match app.get("clientSecret") {
                None => None,
                Some(secret @ (Value::Bool(true) | Value::String(_))) => Some(secret.clone()),
                Some(_) => return None,
            };
            Some(AppInput::Set { client_id, secret })
        }
        Some(_) => None,
    }
}

fn printable(text: &str) -> bool {
    (1..=512).contains(&text.len()) && text.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
}

/// JSON.stringify([oauth.clientId, oauth.scopes ?? []]): which app a sign-in belongs to.
fn app_key(entry: &Map<String, Value>) -> Option<String> {
    let oauth = entry.get("oauth")?.as_object()?;
    Some(
        json!([
            oauth.get("clientId").cloned().unwrap_or(Value::Null),
            oauth.get("scopes").cloned().unwrap_or_else(|| json!([]))
        ])
        .to_string(),
    )
}

struct Chosen {
    body: Value,
    revoke: Option<Map<String, Value>>,
}

fn save(directory: &Path, servers: &Map<String, Value>) -> Result<(), Box<Response>> {
    match config_save::save_mcp_servers(directory, servers.clone()) {
        Ok(Ok(())) => Ok(()),
        Ok(Err(refusal)) => Err(Box::new(refused(
            StatusCode::SERVICE_UNAVAILABLE,
            &refusal.0,
        ))),
        Err(_) => Err(Box::new(unavailable())),
    }
}

/// `forget(name)` after a replace: the one Google sign-in goes with the last service that is on.
fn forget(sign_ins: &SignIns, servers: &Map<String, Value>, name: &str) -> std::io::Result<()> {
    sign_ins.delete(name)?;
    if !SERVICES.iter().any(|service| {
        entry_of(servers, service)
            .scopes()
            .is_some_and(|scopes| !scopes.is_empty())
    }) {
        sign_ins.delete(ACCOUNT_KEY)?;
    }
    Ok(())
}

fn choose(
    directory: &Path,
    sign_ins: &SignIns,
    wanted: &[String],
    app: AppInput,
) -> Result<Chosen, Box<Response>> {
    if let Some(unknown) = wanted
        .iter()
        .find(|id| !SERVICES.iter().any(|service| service.id == *id))
    {
        return Err(Box::new(refused(
            StatusCode::BAD_REQUEST,
            &format!("There is no Google service called \"{unknown}\"."),
        )));
    }
    let mut servers = read_servers(directory).map_err(|_| unavailable())?;
    let wants = |service: &Service| wanted.iter().any(|id| id == service.id);
    if let Some(service) = SERVICES
        .iter()
        .find(|service| matches!(entry_of(&servers, service), Entry::Taken) && wants(service))
    {
        return Err(Box::new(refused(
            StatusCode::CONFLICT,
            &format!(
                "An MCP server named {} is already set up in MCP servers. Remove it there to turn on {} here.",
                service.name(),
                service.label
            ),
        )));
    }
    let before = own_app(&servers);
    let before_id = before
        .as_ref()
        .and_then(|oauth| text(oauth, "clientId"))
        .map(str::to_owned);
    let before_secret = before
        .as_ref()
        .and_then(|oauth| text(oauth, "clientSecret"))
        .map(str::to_owned);
    let setting = matches!(app, AppInput::Set { .. });
    let client: Option<(String, String)> = match app {
        AppInput::Keep => before_id
            .clone()
            .zip(before_secret.clone())
            .filter(|(id, secret)| !id.is_empty() && !secret.is_empty()),
        AppInput::Clear => None,
        AppInput::Set { client_id, secret } => {
            let client_id = trim(&client_id).to_owned();
            let secret = match secret {
                Some(Value::Bool(true)) => before_secret
                    .clone()
                    .filter(|_| before_id.as_deref() == Some(client_id.as_str())),
                Some(Value::String(secret)) => Some(trim(&secret).to_owned()),
                _ => None,
            };
            if !printable(&client_id) {
                return Err(Box::new(refused(
                    StatusCode::BAD_REQUEST,
                    "Paste the client ID of your Google app.",
                )));
            }
            let Some(secret) = secret.filter(|secret| printable(secret)) else {
                return Err(Box::new(refused(
                    StatusCode::BAD_REQUEST,
                    "Paste the client secret of your Google app too.",
                )));
            };
            Some((client_id, secret))
        }
    };
    let entries: Vec<Entry> = SERVICES
        .iter()
        .map(|service| entry_of(&servers, service))
        .collect();
    if setting && wanted.is_empty() && !entries.iter().any(|entry| matches!(entry, Entry::Kept(_)))
    {
        return Err(Box::new(refused(
            StatusCode::BAD_REQUEST,
            "Turn on at least one Google service to connect.",
        )));
    }
    if client.is_none() && !wanted.is_empty() {
        return Err(Box::new(refused(
            StatusCode::BAD_REQUEST,
            "Set up your own Google app first: paste its client ID and secret.",
        )));
    }
    let app_changed = client.as_ref().map(|(id, _)| id.as_str()) != before_id.as_deref();
    let nothing_on = wanted.is_empty() && entries.iter().any(Entry::on);
    let held = (app_changed || nothing_on)
        .then(|| sign_ins.get(ACCOUNT_KEY, ACCOUNT_URL))
        .flatten();
    for (service, entry) in SERVICES.iter().zip(entries) {
        let on = wants(service);
        let existing = match entry {
            Entry::Taken => continue,
            Entry::Absent if !on => continue,
            Entry::Absent => None,
            Entry::Kept(existing) => Some(existing),
        };
        let mut oauth = Map::new();
        if let Some((id, secret)) = &client {
            oauth.insert("clientId".into(), id.as_str().into());
            oauth.insert("clientSecret".into(), secret.as_str().into());
        }
        if on {
            oauth.insert("scopes".into(), service.scopes().into());
        }
        let mut next = existing.clone().unwrap_or_default();
        next.shift_remove("oauth");
        next.insert("type".into(), "http".into());
        next.insert("url".into(), service.url.into());
        next.insert("headers".into(), json!({}));
        next.insert("enabled".into(), on.into());
        if !oauth.is_empty() {
            next.insert("oauth".into(), Value::Object(oauth));
        }
        let name = service.name();
        match &existing {
            Some(existing) if Value::Object(next.clone()) == Value::Object(existing.clone()) => {
                continue;
            }
            Some(existing) => {
                servers.insert(name.clone(), Value::Object(next.clone()));
                save(directory, &servers)?;
                let refused_now =
                    !granted(sign_ins.get(ACCOUNT_KEY, ACCOUNT_URL).as_ref(), service);
                if app_key(existing) != app_key(&next) || refused_now {
                    forget(sign_ins, &servers, &name).map_err(|_| unavailable())?;
                }
            }
            None => {
                if servers.len() + 1 > MAX_SERVERS {
                    return Err(Box::new(refused(
                        StatusCode::BAD_REQUEST,
                        &format!("You can add at most {MAX_SERVERS} MCP servers in all."),
                    )));
                }
                servers.insert(name, Value::Object(next));
                save(directory, &servers)?;
            }
        }
    }
    if !(app_changed || nothing_on) {
        return Ok(Chosen {
            body: status(&servers, sign_ins),
            revoke: None,
        });
    }
    let revoke = disconnect(sign_ins, held).map_err(|_| unavailable())?;
    Ok(Chosen {
        body: status(&servers, sign_ins),
        revoke,
    })
}

/// Signs out here at once; the record to end at Google is handed back, to be told after the lease is let go.
fn disconnect(
    sign_ins: &SignIns,
    held: Option<Map<String, Value>>,
) -> std::io::Result<Option<Map<String, Value>>> {
    let record = sign_ins.get(ACCOUNT_KEY, ACCOUNT_URL).or(held);
    sign_ins.delete(ACCOUNT_KEY)?;
    Ok(record)
}

fn form_encoded(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

/// `signOut`'s request to the revocation endpoint (RFC 7009), with the app's proof as pinned Node's `recordClient` makes
/// it. False when Google could not be told.
async fn revoke(record: &Map<String, Value>, servers: &Map<String, Value>) -> bool {
    let token = record
        .get("tokens")
        .and_then(|tokens| tokens.get("refresh").or_else(|| tokens.get("access")))
        .and_then(Value::as_str);
    let (Some(endpoint), Some(token)) = (text(record, "revocationEndpoint"), token) else {
        return true;
    };
    let Ok(endpoint) = url::Url::parse(endpoint) else {
        return false;
    };
    let (headers, form) = revocation_request(record, servers, token);
    let Ok(reply) = outbound::exchange(
        &endpoint,
        Method::POST,
        &headers,
        form,
        REVOKE_ANSWER_MAX,
        REVOKE_WITHIN,
    )
    .await
    else {
        return false;
    };
    if (300..400).contains(&reply.status) {
        return false;
    }
    let said_invalid = reply
        .body
        .as_deref()
        .and_then(|bytes| {
            omb_backend::json_input::from_slice::<Value>(
                bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes),
            )
            .ok()
        })
        .is_some_and(|body| body.get("error").and_then(Value::as_str) == Some("invalid_token"));
    reply.status < 300 || said_invalid
}

fn revocation_request(
    record: &Map<String, Value>,
    servers: &Map<String, Value>,
    token: &str,
) -> (Vec<(&'static str, String)>, Vec<u8>) {
    let mut fields = url::form_urlencoded::Serializer::new(String::new());
    fields.append_pair("token", token);
    let mut headers = vec![
        (
            "content-type",
            "application/x-www-form-urlencoded".to_owned(),
        ),
        ("accept", "application/json".to_owned()),
    ];
    if let Some(id) = text(record, "clientId").filter(|id| !id.is_empty()) {
        let method = text(record, "tokenAuth");
        let secret = match method {
            None => None,
            Some(_) => text(record, "clientSecret")
                .filter(|secret| !secret.is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    own_app(servers)
                        .filter(|oauth| text(oauth, "clientId") == Some(id))
                        .and_then(|oauth| text(&oauth, "clientSecret").map(str::to_owned))
                }),
        };
        match (method, secret) {
            (None, _) => {
                fields.append_pair("client_id", id);
            }
            (Some("client_secret_basic"), Some(secret)) => {
                let proof = format!("{}:{}", form_encoded(id), form_encoded(&secret));
                headers.push((
                    "authorization",
                    format!(
                        "Basic {}",
                        base64::engine::general_purpose::STANDARD.encode(proof)
                    ),
                ));
            }
            (Some(_), Some(secret)) => {
                fields.append_pair("client_id", id);
                fields.append_pair("client_secret", &secret);
            }
            (Some(_), None) => {}
        }
    }
    (headers, fields.finish().into_bytes())
}

async fn body_json(headers: &HeaderMap, body: Body) -> Result<Value, Box<Response>> {
    let typed = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.to_ascii_lowercase().starts_with("application/json"));
    if !typed {
        return Err(Box::new(refused(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "content-type must be application/json",
        )));
    }
    let bytes = to_bytes(body, BODY_MAX + 1)
        .await
        .map_err(|_| refused(StatusCode::PAYLOAD_TOO_LARGE, "body too large"))?;
    if bytes.len() > BODY_MAX {
        return Err(Box::new(refused(
            StatusCode::PAYLOAD_TOO_LARGE,
            "body too large",
        )));
    }
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    omb_backend::json_input::from_str::<Value>(&String::from_utf8_lossy(&bytes))
        .map_err(|_| refused(StatusCode::BAD_REQUEST, "invalid JSON body"))
        .map_err(Box::new)
}

async fn serve(
    State(routes): State<GoogleRoutes>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let authorized = if method == Method::GET {
        routes.desktop.authorize_read(&headers).map(|_| ())
    } else {
        routes.desktop.authorize_write(&headers)
    };
    if let Err(refusal) = authorized {
        return crate::protocol::refusal_response(refusal);
    }
    let checking = uri.path() == "/api/mcp/google/check";
    if (checking && method != Method::POST)
        || (!checking && ![Method::GET, Method::PUT, Method::DELETE].contains(&method))
    {
        return refused(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
    }
    let request = if method == Method::PUT {
        match body_json(&headers, body).await {
            Ok(request) => Some(request),
            Err(response) => return *response,
        }
    } else {
        None
    };
    let lease = routes.lease.lock().await;
    if lease.ensure_current().is_err() {
        return unavailable();
    }
    let directory = lease.directory().to_path_buf();
    let Some(sign_ins) = mcp_sign_ins::open(&directory) else {
        return unsupported("sealed MCP sign-ins");
    };
    let Ok(servers) = read_servers(&directory) else {
        return unavailable();
    };
    if checking {
        let current = status(&servers, &sign_ins);
        let ready = current["services"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|service| service["on"] == true && service["signedIn"] == true);
        return if ready {
            unsupported("a connection test")
        } else {
            answer(
                StatusCode::OK,
                json!({ "ok": false, "problem": "signed-out" }),
            )
        };
    }
    let chosen = match (method, request) {
        (Method::GET, _) => return answer(StatusCode::OK, status(&servers, &sign_ins)),
        (Method::DELETE, _) => match disconnect(&sign_ins, None) {
            Ok(revoke) => Chosen {
                body: status(&servers, &sign_ins),
                revoke,
            },
            Err(_) => return unavailable(),
        },
        (_, Some(request)) => {
            let wanted: Option<Vec<String>> = request
                .get("services")
                .and_then(Value::as_array)
                .filter(|ids| ids.len() <= 32)
                .and_then(|ids| {
                    ids.iter()
                        .map(|id| id.as_str().map(str::to_owned))
                        .collect()
                });
            let Some(wanted) = wanted else {
                return refused(
                    StatusCode::BAD_REQUEST,
                    "services must be a list of Google service ids.",
                );
            };
            let Some(app) = app_input(&request) else {
                return refused(
                    StatusCode::BAD_REQUEST,
                    "app must be { clientId, clientSecret } or null.",
                );
            };
            match choose(&directory, &sign_ins, &wanted, app) {
                Ok(chosen) => chosen,
                Err(response) => return *response,
            }
        }
        _ => return unavailable(),
    };
    let servers = read_servers(&directory).unwrap_or_default();
    drop(lease);
    let mut body = chosen.body;
    if let Some(record) = chosen.revoke
        && !revoke(&record, &servers).await
    {
        body["revokeFailed"] = true.into();
    }
    answer(StatusCode::OK, body)
}
