use super::folder;
use super::integration_http::{Call, send};
use crate::desktop::Desktop;
use crate::standalone_sessions::SessionRead;
use axum::Json;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use omb_backend::email::discover::{FETCH_MAX, FETCH_WITHIN, Fetch};
use omb_backend::email::rules::{decode_uri_component, parse_connect, parse_outgoing};
use omb_backend::email::service::{Service, Unavailable, Vault};
use omb_backend::email::store::{
    Accounts, EMAIL_FILE, EMAIL_KEY_FILE, Opened, key_file_text, key_from_file,
};
use omb_backend::email::wire::{Fut, Live};
use regex::Regex;
use serde_json::{Value, json};
use std::fs::File;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

const MAX_BODY: usize = 20_480;
const MAX_FILE: usize = 1024 * 1024;

/// The mailboxes file in the data folder, read once and kept, as Node's store keeps it.
struct FileVault {
    directory: PathBuf,
    cache: Option<Accounts>,
    warned: bool,
}

impl FileVault {
    fn root(&self) -> io::Result<File> {
        folder::selected_dir(&self.directory)
            .map(|(root, _)| root)
            .map_err(|_| io::ErrorKind::NotFound.into())
    }

    fn read(root: &File, name: &str) -> io::Result<Option<Vec<u8>>> {
        match folder::read(root, name, MAX_FILE) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn key(root: &File) -> io::Result<String> {
        let existing = Self::read(root, EMAIL_KEY_FILE)?
            .and_then(|bytes| key_from_file(&String::from_utf8_lossy(&bytes)));
        if let Some(key) = existing {
            return Ok(key);
        }
        let mut random = [0u8; 32];
        getrandom::fill(&mut random).map_err(|_| io::Error::other("random"))?;
        let text = key_file_text(&random);
        folder::write_private_atomic(root, EMAIL_KEY_FILE, ".email-key.", text.as_bytes())?;
        Ok(text.trim_end().to_owned())
    }
}

impl Vault for FileVault {
    fn accounts(&mut self) -> Accounts {
        if let Some(cache) = &self.cache {
            return cache.clone();
        }
        let root = self.root();
        let sealed = root
            .as_ref()
            .ok()
            .and_then(|root| Self::read(root, EMAIL_FILE).ok().flatten());
        let key = root
            .as_ref()
            .ok()
            .and_then(|root| Self::read(root, EMAIL_KEY_FILE).ok().flatten());
        let key = key.map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
        let (accounts, opened) = Accounts::open(sealed.as_deref(), key.as_deref());
        if opened == Opened::Unreadable && !self.warned {
            eprintln!("Email: the saved mailboxes could not be opened; connect them again");
            self.warned = true;
        }
        self.cache = Some(accounts.clone());
        accounts
    }

    fn save(&mut self, accounts: &Accounts) -> Result<(), Unavailable> {
        let saved = (|| {
            let root = self.root()?;
            if accounts.0.is_empty() {
                return folder::remove(&root, EMAIL_FILE);
            }
            let key = Self::key(&root)?;
            let mut nonce = [0u8; 12];
            getrandom::fill(&mut nonce).map_err(|_| io::Error::other("random"))?;
            folder::write_private_atomic(
                &root,
                EMAIL_FILE,
                ".email.json.enc.",
                &accounts.sealed(&key, &nonce),
            )
        })();
        saved.map_err(|_| Unavailable)?;
        self.cache = Some(accounts.clone());
        Ok(())
    }
}

/// An autoconfig file over https only: a redirect, a status outside 200..=299, a slow or oversized answer is none.
struct Web;

impl Fetch for Web {
    fn text<'a>(&'a self, url: &'a str) -> Fut<'a, Option<String>> {
        Box::pin(async move {
            if !url.starts_with("https://") {
                return None;
            }
            let mut call = Call::new(hyper::Method::GET, url);
            call.headers
                .push(("accept", "text/xml,application/xml".to_owned()));
            call.within = FETCH_WITHIN;
            call.limit = FETCH_MAX;
            let answer = send(call).await.ok()?;
            (200..300)
                .contains(&answer.status)
                .then(|| String::from_utf8_lossy(&answer.body).into_owned())
        })
    }
}

#[derive(Clone)]
struct EmailRoutes {
    desktop: Arc<Desktop>,
    service: Arc<Service>,
}

pub(super) fn router(desktop: Arc<Desktop>, directory: PathBuf) -> Router {
    let vault = FileVault {
        directory,
        cache: None,
        warned: false,
    };
    Router::new()
        .route("/api/email", any(serve))
        .route("/api/email/{*rest}", any(serve))
        .with_state(EmailRoutes {
            desktop,
            service: Arc::new(Service::new(Box::new(vault), Arc::new(Live), Arc::new(Web))),
        })
}

fn answer(status: StatusCode, body: Value) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

fn error(status: StatusCode, text: &str) -> Response {
    answer(status, json!({ "error": text }))
}

fn served(result: Result<Value, Unavailable>) -> Response {
    match result {
        Ok(body) => answer(StatusCode::OK, body),
        Err(Unavailable) => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "The mailboxes could not be read or saved",
        ),
    }
}

fn json_type(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.to_ascii_lowercase().starts_with("application/json"))
}

/// Node's `readBody(req, 20_480)`: an empty body is `{}`.
async fn read_body(body: Body) -> Result<Value, Box<Response>> {
    let too_large = || error(StatusCode::PAYLOAD_TOO_LARGE, "body too large");
    let bytes = to_bytes(body, MAX_BODY + 1)
        .await
        .map_err(|_| too_large())?;
    if bytes.len() > MAX_BODY {
        return Err(Box::new(too_large()));
    }
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    omb_backend::json_input::from_str::<Value>(&String::from_utf8_lossy(&bytes))
        .map_err(|_| error(StatusCode::BAD_REQUEST, "invalid JSON body"))
        .map_err(Box::new)
}

fn user_error(key: &str, text: &str) -> Response {
    answer(
        StatusCode::BAD_REQUEST,
        json!({ "error": text, "errorKey": key }),
    )
}

fn account_path() -> &'static Regex {
    static RULE: OnceLock<Regex> = OnceLock::new();
    RULE.get_or_init(|| {
        Regex::new(r"^/api/email/accounts/([^/]{3,960})(?:/(outgoing|test))?$")
            .expect("account path")
    })
}

/// A paired device reaches the mailboxes only with the admin scope; the owner's own session always does. A device
/// without it is refused as Node's request-auth refuses it (403, serverError.auth.lacksScope).
fn admitted(
    desktop: &Desktop,
    headers: &HeaderMap,
    method: &Method,
) -> Result<Option<SessionRead>, Box<Response>> {
    let reading = *method == Method::GET || *method == Method::HEAD;
    if let Some(sessions) = desktop.session_authority() {
        let session = if reading {
            sessions.read_workspace_session(headers, true)
        } else {
            sessions.write_admin_session(headers)
        };
        if let Some(session) = session? {
            return Ok(Some(session));
        }
    }
    let gate = if reading {
        desktop.authorize_read(headers).map(drop)
    } else {
        desktop.authorize_write(headers)
    };
    gate.map_err(|refusal| Box::new(crate::protocol::refusal_response(refusal)))?;
    Ok(None)
}

async fn serve(
    State(routes): State<EmailRoutes>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let grant = match admitted(&routes.desktop, &headers, &method) {
        Ok(grant) => grant,
        Err(refusal) => return *refusal,
    };
    let mut response = handle(&routes, method, uri, headers, body).await;
    if let Some(grant) = grant {
        grant.apply_renewal(&mut response);
    }
    response
}

async fn handle(
    routes: &EmailRoutes,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let path = uri.path().to_owned();
    let not_allowed = || error(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
    let wrong_type = || {
        error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "content-type must be application/json",
        )
    };
    let service = &routes.service;
    if path == "/api/email" {
        return if method == Method::GET {
            answer(StatusCode::OK, service.status())
        } else {
            not_allowed()
        };
    }
    if path == "/api/email/accounts" {
        if method != Method::POST {
            return not_allowed();
        }
        if !json_type(&headers) {
            return wrong_type();
        }
        let body = match read_body(body).await {
            Ok(body) => body,
            Err(response) => return *response,
        };
        let Some(request) = parse_connect(&body) else {
            return user_error(
                "serverError.mailbox.addressAndPassword",
                "Enter your email address and password.",
            );
        };
        return served(service.connect(&request).await);
    }
    let one = account_path().captures(&path);
    let address = one
        .as_ref()
        .and_then(|c| c.get(1))
        .and_then(|m| decode_uri_component(m.as_str()));
    let (Some(one), Some(address)) = (one.as_ref(), address.filter(|a| !a.is_empty())) else {
        return error(StatusCode::NOT_FOUND, "not found");
    };
    let Some(action) = one.get(2).map(|m| m.as_str()) else {
        return if method == Method::DELETE {
            served(service.disconnect(&address))
        } else {
            not_allowed()
        };
    };
    if method != Method::POST {
        return not_allowed();
    }
    if !json_type(&headers) {
        return wrong_type();
    }
    if action == "test" {
        return served(service.send_test(&address).await);
    }
    let body = match read_body(body).await {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let Some(fields) = parse_outgoing(&body) else {
        return user_error(
            "serverError.mailbox.outgoingFields",
            "Check the outgoing server: a name like mail.example.com, a port from 1 to 65535, and SSL/TLS or STARTTLS.",
        );
    };
    served(service.check_outgoing(&address, &fields).await)
}
