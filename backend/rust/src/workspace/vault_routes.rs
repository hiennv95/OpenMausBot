//! `/api/vault*` and `/api/logins*` as pinned Node serves them on a personal computer. No answer carries a saved
//! value: a saved secret is only ever replaced.
use super::{CompanionRead, folder};
use crate::desktop::Desktop;
use axum::Extension;
use axum::Json;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use omb_backend::js_data;
use omb_backend::login_site::plain_host;
use omb_backend::registry::{Part, read_leased_part};
use omb_backend::vault::store::{
    LoginPatch, NewLogin, NewSecret, SecretPatch, Source, TEAM_READER, Totp, Updated, Vault,
    VaultError, VaultFiles, login_place,
};
use omb_backend::vault::{
    Bots, LOGIN_FIELD_MAX, Secret, VAULT_SECRET_NAME_MAX, VAULT_VALUE_BODY_MAX_BYTES,
    VAULT_VALUE_MAX_BYTES, js_len,
};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Map, Value, json};
use std::fs::File;
use std::io;
use std::sync::Arc;
use tokio::sync::Mutex;

const MAX_FILE: usize = 64 * 1024 * 1024;
const SMALL_BODY: usize = 16_384;
const ITEMS_BODY: usize = 262_144;
const SECRETS: &str = "/api/vault/secrets";

const NAME_ERROR: &str = "Give the secret a name of at most 80 characters.";
const LINKED_GAP: &str = "This backend does not read 1Password or Bitwarden yet";

mod errors {
    pub const SITE: &str = "Enter the address of the login page, such as accounts.example.com.";
    pub const PASSWORD: &str = "Enter the password.";
    pub const LONG: &str = "Usernames and passwords can be at most 512 characters.";
    pub const TOTP: &str = "That 2FA key is not valid. Paste the setup key (letters A–Z and digits 2–7) or the otpauth:// address from the site's QR code.";
    pub const BOTS: &str = "Choose every bot, or bots that exist.";
    pub const TOKEN: &str = "Paste a 1Password service account token. It starts with ops_.";
    pub const NOT_SERVICE_ACCOUNT: &str = "That is not a 1Password service account token: those start with ops_. Make one in 1Password under Developer → Service accounts. A Connect token, an account password or a Secret Key does not work here.";
    pub const EXACT_HOST: &str = "exactHost must be true or false.";
    pub const READ_ONLY: &str = "This login is in 1Password. Change or remove it there.";
    pub const TAKEN: &str = "A login with this username is already saved for that site. Change or delete that one instead.";
    pub const BITWARDEN_READ_ONLY: &str = "This login is in Bitwarden. Change or remove it there.";
    pub const BITWARDEN_SECRETS_READ_ONLY: &str =
        "This login is in Bitwarden Secrets Manager. Change or remove it there.";
}

#[derive(Clone)]
struct Vaults {
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
}

pub(super) fn router(desktop: Arc<Desktop>, lease: Arc<Mutex<WorkspaceLease>>) -> Router {
    Router::new()
        .route("/api/vault", any(serve))
        .route("/api/vault/{*rest}", any(serve))
        .route("/api/logins", any(serve))
        .route("/api/logins/{*rest}", any(serve))
        .with_state(Vaults { desktop, lease })
}

/// Whether pinned Companion lets a paired phone send this request.
#[cfg(feature = "companion-direct")]
pub(super) fn phone_may_reach(method: &Method, path: &str) -> bool {
    omb_backend::companion::direct::origin::secrets_route(method, path)
}

#[cfg(not(feature = "companion-direct"))]
pub(super) fn phone_may_reach(_: &Method, _: &str) -> bool {
    false
}

struct RootFiles<'a>(&'a File);

impl VaultFiles for RootFiles<'_> {
    fn read(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
        match folder::read(self.0, name, MAX_FILE) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn exists(&self, name: &str) -> bool {
        rustix::fs::statat(self.0, name, rustix::fs::AtFlags::empty()).is_ok()
    }

    fn write(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        folder::write_private_atomic(self.0, name, &format!(".{name}."), bytes)
    }
}

fn answer(status: StatusCode, body: Value) -> Response {
    (
        status,
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        Json(body),
    )
        .into_response()
}

fn error(status: StatusCode, text: &str) -> Response {
    answer(status, json!({ "error": text }))
}

fn not_allowed() -> Response {
    error(StatusCode::METHOD_NOT_ALLOWED, "method not allowed")
}

fn gap() -> Response {
    error(StatusCode::NOT_IMPLEMENTED, LINKED_GAP)
}

/// A store error never carries a value: its text names only the file.
fn failed(refusal: VaultError) -> Response {
    error(StatusCode::INTERNAL_SERVER_ERROR, &refusal.to_string())
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

fn is_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned())
        .unwrap_or_default()
        .split(';')
        .next()
        .is_some_and(|kind| js_data::trim(kind).to_lowercase() == "application/json")
}

/// Node's `readBody`: 413 past the limit, 400 for text that is not JSON, `{}` for an empty body.
async fn read_body(body: Body, limit: usize) -> Result<Value, Box<Response>> {
    let too_large = || error(StatusCode::PAYLOAD_TOO_LARGE, "body too large");
    let bytes = to_bytes(body, limit + 1).await.map_err(|_| too_large())?;
    if bytes.len() > limit {
        return Err(too_large().into());
    }
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    omb_backend::json_input::from_str::<Value>(&String::from_utf8_lossy(&bytes))
        .map_err(|_| error(StatusCode::BAD_REQUEST, "invalid JSON body").into())
}

fn id_shaped(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// `parseBots`: absent leaves it.
fn parse_bots(value: Option<&Value>, exists: &dyn Fn(&str) -> bool) -> Result<Option<Bots>, ()> {
    match value {
        None => Ok(None),
        Some(Value::String(text)) if text == "all" => Ok(Some(Bots::All)),
        Some(Value::Array(items)) if items.len() <= 500 => {
            let mut ids: Vec<String> = Vec::new();
            for item in items {
                let id = item
                    .as_str()
                    .filter(|id| id_shaped(id) && exists(id))
                    .ok_or(())?;
                if !ids.iter().any(|known| known == id) {
                    ids.push(id.to_owned());
                }
            }
            Ok(Some(Bots::Some(ids)))
        }
        Some(_) => Err(()),
    }
}

/// `body.bots ?? "all"`.
fn bots_or_all_parsed(
    body: &Map<String, Value>,
    exists: &dyn Fn(&str) -> bool,
) -> Result<Bots, ()> {
    match body.get("bots") {
        None | Some(Value::Null) => Ok(Bots::All),
        value => parse_bots(value, exists).map(|bots| bots.unwrap_or(Bots::All)),
    }
}

fn parse_name(raw: Option<&Value>) -> Result<Option<String>, ()> {
    let Some(raw) = raw else { return Ok(None) };
    let name: String = raw
        .as_str()
        .map(|text| {
            text.chars()
                .map(|ch| {
                    if (ch as u32) < 0x20 || ch == '\u{7f}' {
                        ' '
                    } else {
                        ch
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let name = js_data::trim(&name).to_owned();
    (!name.is_empty() && js_len(&name) <= VAULT_SECRET_NAME_MAX)
        .then_some(Some(name))
        .ok_or(())
}

fn parse_value(raw: Option<&Value>) -> Result<Option<Secret>, ()> {
    let Some(raw) = raw else { return Ok(None) };
    let value = raw.as_str().map(js_data::trim).unwrap_or_default();
    (!value.is_empty() && value.len() <= VAULT_VALUE_MAX_BYTES)
        .then(|| Some(Secret::new(value)))
        .ok_or(())
}

fn value_error() -> String {
    format!("Enter the secret. It can be at most {VAULT_VALUE_MAX_BYTES} bytes.")
}

/// `normalizeLoginHost`: a page address or a bare domain; anything not plain http(s) is refused.
pub(super) fn normalize_login_host(raw: Option<&Value>) -> Option<String> {
    let text = js_data::trim(raw?.as_str()?);
    if text.is_empty()
        || js_len(text) > 2048
        || text
            .chars()
            .any(|ch| (ch as u32) <= 0x20 || ch == '\u{7f}' || ch == '\\')
    {
        return None;
    }
    let scheme = {
        let mut chars = text.chars();
        chars.next().is_some_and(|c| c.is_ascii_alphabetic())
            && text.find(':').is_some_and(|end| {
                text[1..end]
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
            })
    };
    let address = if scheme {
        text.to_owned()
    } else {
        format!("https://{text}")
    };
    let url = url::Url::parse(&address).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let host = plain_host(url.host_str().filter(|host| !host.is_empty())?);
    if !host.contains('.') && host != "localhost" && !host.starts_with('[') {
        return None;
    }
    Some(host)
}

/// RFC 4648 base32 as pinned Node decodes a 2FA key: case-insensitive, spaces, dashes and padding ignored.
fn base32_clean(text: &str) -> Option<(String, usize)> {
    let stripped: String = text
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect();
    let clean = stripped.trim_end_matches('=').to_uppercase();
    if clean.is_empty()
        || !clean
            .bytes()
            .all(|b| matches!(b, b'A'..=b'Z' | b'2'..=b'7'))
    {
        return None;
    }
    let bits = clean.len() * 5;
    if bits % 8 >= 5 {
        return None;
    }
    Some((clean, bits / 8))
}

/// `parseTotpKey`.
fn parse_totp_key(raw: &str) -> Option<Totp> {
    let text = js_data::trim(raw);
    if text.is_empty() || js_len(text) > 2048 {
        return None;
    }
    let mut secret = text.to_owned();
    let mut algorithm = "SHA1";
    let mut digits = 6.0;
    let mut period = 30.0;
    if text.len() >= 8 && text[..8].eq_ignore_ascii_case("otpauth:") {
        let url = url::Url::parse(text).ok()?;
        if url.host_str().map(str::to_lowercase).as_deref() != Some("totp") {
            return None;
        }
        let param = |name: &str| {
            url.query_pairs()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.into_owned())
        };
        secret = param("secret").unwrap_or_default();
        let named = param("algorithm")
            .unwrap_or_else(|| "SHA1".into())
            .to_uppercase()
            .replacen('-', "", 1);
        algorithm = match named.as_str() {
            "SHA1" => "SHA1",
            "SHA256" => "SHA256",
            "SHA512" => "SHA512",
            _ => return None,
        };
        digits = param("digits").map_or(6.0, |raw| js_data::number(&raw));
        period = param("period").map_or(30.0, |raw| js_data::number(&raw));
    }
    let integer = |n: f64| n.is_finite() && n.fract() == 0.0;
    if !integer(digits) || !(6.0..=8.0).contains(&digits) {
        return None;
    }
    if !integer(period) || !(10.0..=300.0).contains(&period) {
        return None;
    }
    let (clean, bytes) = base32_clean(&secret)?;
    if bytes < 10 {
        return None;
    }
    Some(Totp {
        secret: Secret::new(clean),
        algorithm,
        digits: digits as u8,
        period: period as u16,
    })
}

/// `parseTotpField`: absent leaves it, "" or null clears it.
fn parse_totp_field(value: Option<&Value>) -> Result<Option<Option<Totp>>, &'static str> {
    match value {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(Value::String(text)) if js_data::trim(text).is_empty() => Ok(Some(None)),
        Some(Value::String(text)) => parse_totp_key(text)
            .map(|key| Some(Some(key)))
            .ok_or(errors::TOTP),
        Some(_) => Err(errors::TOTP),
    }
}

/// `parseLoginFields`.
fn parse_login_fields(
    body: &Map<String, Value>,
    password_required: bool,
) -> Result<(Option<String>, Option<Secret>), &'static str> {
    let username = match body.get("username") {
        None => None,
        Some(Value::String(text)) => Some(text.as_str()),
        Some(_) => return Err("username must be text"),
    };
    let password = match body.get("password") {
        None => None,
        Some(Value::String(text)) => Some(text.as_str()),
        Some(_) => return Err(errors::PASSWORD),
    };
    if password.is_none_or(str::is_empty) && (password_required || password.is_some()) {
        return Err(errors::PASSWORD);
    }
    if username.map_or(0, js_len) > LOGIN_FIELD_MAX || password.map_or(0, js_len) > LOGIN_FIELD_MAX
    {
        return Err(errors::LONG);
    }
    Ok((
        username.map(|name| js_data::trim(name).to_owned()),
        password.map(Secret::new),
    ))
}

/// `onePasswordKeyShape`.
fn one_password_key_shape(key: &str) -> Option<&'static str> {
    let text = js_data::trim(key);
    if text.is_empty() {
        return Some("empty");
    }
    if !text.starts_with("ops_") {
        return Some("wrong-kind");
    }
    (text.chars().any(char::is_whitespace) || js_len(text) > 8192).then_some("incomplete")
}

fn roster_ids(lease: &WorkspaceLease) -> io::Result<Vec<String>> {
    let bots = read_leased_part(lease, Part::Bots).map_err(|_| io::Error::other("roster"))?;
    Ok(bots
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|bot| bot.get("id").and_then(Value::as_str).map(str::to_owned))
        .collect())
}

fn disconnected() -> Value {
    json!({ "connected": false })
}

fn linked(vault: &Vault) -> bool {
    vault.has_one_password() || vault.has_bitwarden() || vault.has_bitwarden_secrets()
}

fn object(body: &Value) -> Option<&Map<String, Value>> {
    body.as_object()
}

async fn serve(
    State(state): State<Vaults>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    body: Body,
) -> Response {
    let path = uri.path().to_owned();
    let authorized = if companion.is_some() {
        if !phone_may_reach(&method, &path) {
            return StatusCode::NOT_FOUND.into_response();
        }
        Ok(())
    } else if method == Method::GET {
        state.desktop.authorize_read(&headers).map(|_| ())
    } else {
        state.desktop.authorize_write(&headers)
    };
    if let Err(refusal) = authorized {
        return crate::protocol::refusal_response(refusal);
    }
    let lease = state.lease.lock().await;
    if lease.ensure_current().is_err() {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "The Vault could not be read",
        );
    }
    let Ok(root) = lease.open_root() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "The Vault could not be read",
        );
    };
    let files = RootFiles(&root);
    let mut vault = Vault::open(&files);
    let ids = roster_ids(&lease).unwrap_or_default();
    let exists = |id: &str| ids.iter().any(|known| known == id);
    let request = Request {
        method: &method,
        path: &path,
        headers: &headers,
        files: &files,
        exists: &exists,
    };
    if path == "/api/vault" || path.starts_with("/api/vault/") {
        vault_route(&request, &mut vault, body).await
    } else {
        login_route(&request, &mut vault, body).await
    }
}

struct Request<'a> {
    method: &'a Method,
    path: &'a str,
    headers: &'a HeaderMap,
    files: &'a RootFiles<'a>,
    exists: &'a (dyn Fn(&str) -> bool + Sync),
}

fn saved(vault: &Vault, files: &RootFiles<'_>, status: StatusCode, body: Value) -> Response {
    match vault.save(files) {
        Ok(()) => answer(status, body),
        Err(refusal) => failed(refusal),
    }
}

async fn vault_route(request: &Request<'_>, vault: &mut Vault, body: Body) -> Response {
    let (method, path) = (request.method, request.path);
    if path == "/api/vault" {
        if method != Method::GET {
            return not_allowed();
        }
        if linked(vault) {
            return gap();
        }
        return answer(
            StatusCode::OK,
            json!({
                "logins": vault.list(),
                "secrets": vault.list_secrets(&TEAM_READER),
                "onePassword": disconnected(),
                "bitwarden": disconnected(),
                "bitwardenSecrets": disconnected(),
            }),
        );
    }
    if path != SECRETS && !path.starts_with(&format!("{SECRETS}/")) {
        return error(StatusCode::NOT_FOUND, "not found");
    }
    if method != Method::GET && method != Method::DELETE && !is_json(request.headers) {
        return error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "content-type must be application/json",
        );
    }
    let now = now_ms();
    if path == SECRETS {
        if method != Method::POST {
            return not_allowed();
        }
        let raw = match read_body(body, VAULT_VALUE_BODY_MAX_BYTES).await {
            Ok(raw) => raw,
            Err(response) => return *response,
        };
        let Some(fields) = object(&raw) else {
            return error(StatusCode::BAD_REQUEST, "send the secret as a JSON object");
        };
        let Ok(Some(name)) = parse_name(fields.get("name")) else {
            return error(StatusCode::BAD_REQUEST, NAME_ERROR);
        };
        let Ok(Some(value)) = parse_value(fields.get("value")) else {
            return error(StatusCode::BAD_REQUEST, &value_error());
        };
        let Ok(bots) = bots_or_all_parsed(fields, request.exists) else {
            return error(StatusCode::BAD_REQUEST, errors::BOTS);
        };
        let Some(id) = fields.get("id") else {
            let input = NewSecret {
                name,
                value,
                source: Source::Settings,
                bots,
                ref_only: false,
                person: None,
            };
            return match vault.save_secret(input, now) {
                Ok((secret, _)) => saved(
                    vault,
                    request.files,
                    StatusCode::CREATED,
                    json!({ "secret": secret }),
                ),
                Err(refusal) => failed(refusal),
            };
        };
        let Some(id) = id.as_str().filter(|id| id_shaped(id)) else {
            return error(StatusCode::BAD_REQUEST, "send the secret's id");
        };
        let input = NewSecret {
            name,
            value,
            source: if fields.get("source").and_then(Value::as_str) == Some("card") {
                Source::Card
            } else {
                Source::Settings
            },
            bots,
            ref_only: fields.get("refOnly") == Some(&Value::Bool(true)),
            person: None,
        };
        return match vault.receive_secret(id, input, now) {
            Ok(Some(secret)) => saved(
                vault,
                request.files,
                StatusCode::CREATED,
                json!({ "secret": secret }),
            ),
            Ok(None) => error(StatusCode::NOT_FOUND, "no such secret"),
            Err(refusal) => failed(refusal),
        };
    }
    let id = &path[SECRETS.len() + 1..];
    let readable = vault
        .secret(id)
        .is_some_and(|secret| secret.readable(&TEAM_READER));
    if !id_shaped(id) || !readable {
        return error(StatusCode::NOT_FOUND, "no such secret");
    }
    if method == Method::DELETE {
        let keys_off = vault.servers_using_key(id);
        return match vault.remove_secret(id) {
            Ok(false) => error(StatusCode::NOT_FOUND, "no such secret"),
            Ok(true) => {
                let mut out = json!({ "ok": true });
                if !keys_off.is_empty() {
                    out["keysOff"] = json!(keys_off);
                }
                saved(vault, request.files, StatusCode::OK, out)
            }
            Err(refusal) => failed(refusal),
        };
    }
    if method != Method::PATCH {
        return not_allowed();
    }
    let raw = match read_body(body, VAULT_VALUE_BODY_MAX_BYTES).await {
        Ok(raw) => raw,
        Err(response) => return *response,
    };
    let Some(fields) = object(&raw) else {
        return error(StatusCode::BAD_REQUEST, "send the change as a JSON object");
    };
    let Ok(name) = parse_name(fields.get("name")) else {
        return error(StatusCode::BAD_REQUEST, NAME_ERROR);
    };
    let Ok(value) = parse_value(fields.get("value")) else {
        return error(StatusCode::BAD_REQUEST, &value_error());
    };
    let Ok(bots) = parse_bots(fields.get("bots"), request.exists) else {
        return error(StatusCode::BAD_REQUEST, errors::BOTS);
    };
    match vault.update_secret(id, SecretPatch { name, value, bots }, now) {
        Ok(Some(secret)) => saved(
            vault,
            request.files,
            StatusCode::OK,
            json!({ "secret": secret }),
        ),
        Ok(None) => error(StatusCode::NOT_FOUND, "no such secret"),
        Err(refusal) => failed(refusal),
    }
}

const ONE_PASSWORD: &str = "/api/logins/1password";
const BITWARDEN: &str = "/api/logins/bitwarden";
const ITEMS: &str = "/api/logins/1password/items";

fn segment_pair(rest: &str) -> Option<(&str, &str)> {
    let (vault, item) = rest.split_once('/')?;
    (id_shaped(vault) && id_shaped(item)).then_some((vault, item))
}

async fn login_route(request: &Request<'_>, vault: &mut Vault, body: Body) -> Response {
    let (method, path) = (request.method, request.path);
    if path == "/api/logins" && method == Method::GET {
        if linked(vault) {
            return gap();
        }
        return answer(
            StatusCode::OK,
            json!({
                "logins": vault.list(),
                "onePassword": disconnected(),
                "bitwarden": disconnected(),
                "bitwardenSecrets": disconnected(),
            }),
        );
    }
    if method != Method::GET && method != Method::DELETE && !is_json(request.headers) {
        return error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "content-type must be application/json",
        );
    }
    let now = now_ms();
    if (path == ONE_PASSWORD || path == format!("{ONE_PASSWORD}/check")) && method == Method::POST {
        let raw = match read_body(body, SMALL_BODY).await {
            Ok(raw) => raw,
            Err(response) => return *response,
        };
        let token = raw.get("token").and_then(Value::as_str).unwrap_or_default();
        if let Some(shape) = one_password_key_shape(token) {
            let text = if shape == "wrong-kind" {
                errors::NOT_SERVICE_ACCOUNT
            } else {
                errors::TOKEN
            };
            return answer(
                StatusCode::BAD_REQUEST,
                json!({ "error": text, "code": shape }),
            );
        }
        return gap();
    }
    if path == format!("{ONE_PASSWORD}/refresh") && method == Method::POST {
        if vault.has_one_password() {
            return gap();
        }
        return answer(StatusCode::OK, json!({ "onePassword": disconnected() }));
    }
    if path == BITWARDEN
        || path.starts_with(&format!("{BITWARDEN}/"))
        || path == format!("{BITWARDEN}-secrets")
        || path.starts_with(&format!("{BITWARDEN}-secrets/"))
    {
        return gap();
    }
    if path == ONE_PASSWORD && method == Method::DELETE {
        return match vault.clear_one_password() {
            Ok(()) => saved(
                vault,
                request.files,
                StatusCode::OK,
                json!({ "onePassword": disconnected() }),
            ),
            Err(refusal) => failed(refusal),
        };
    }
    if let Some(id) = path.strip_prefix(&format!("{ONE_PASSWORD}/vaults/"))
        && id_shaped(id)
        && method == Method::PATCH
    {
        let raw = match read_body(body, SMALL_BODY).await {
            Ok(raw) => raw,
            Err(response) => return *response,
        };
        let bots = parse_bots(
            object(&raw).and_then(|fields| fields.get("bots")),
            request.exists,
        );
        if !matches!(bots, Ok(Some(_))) {
            return error(StatusCode::BAD_REQUEST, errors::BOTS);
        }
        if vault.has_one_password() {
            return gap();
        }
        return error(StatusCode::NOT_FOUND, "no such vault");
    }
    if let Some((vault_id, item_id)) = path
        .strip_prefix(&format!("{ITEMS}/"))
        .and_then(segment_pair)
        && method == Method::PATCH
    {
        let raw = match read_body(body, SMALL_BODY).await {
            Ok(raw) => raw,
            Err(response) => return *response,
        };
        let value = object(&raw).and_then(|fields| fields.get("bots"));
        let clearing = value == Some(&Value::Null);
        if !clearing && !matches!(parse_bots(value, request.exists), Ok(Some(_))) {
            return error(StatusCode::BAD_REQUEST, errors::BOTS);
        }
        if !clearing || vault.has_one_password() {
            return gap();
        }
        return match vault.clear_one_password_item_grant(&format!("{vault_id}:{item_id}")) {
            Ok(()) => saved(
                vault,
                request.files,
                StatusCode::OK,
                json!({ "logins": [], "onePassword": disconnected() }),
            ),
            Err(refusal) => failed(refusal),
        };
    }
    if path == ITEMS && method == Method::PUT {
        let raw = match read_body(body, ITEMS_BODY).await {
            Ok(raw) => raw,
            Err(response) => return *response,
        };
        let Some(items) = raw.get("items").and_then(Value::as_object) else {
            return error(
                StatusCode::BAD_REQUEST,
                "send items as an object of item ids to bots",
            );
        };
        let mut grants = Vec::with_capacity(items.len());
        for (key, value) in items {
            let shaped = key
                .split_once(':')
                .is_some_and(|(v, i)| id_shaped(v) && id_shaped(i));
            match parse_bots(Some(value), request.exists) {
                Ok(Some(bots)) if shaped => grants.push((key.clone(), bots)),
                _ => return error(StatusCode::BAD_REQUEST, errors::BOTS),
            }
        }
        let count = grants.len();
        let keep = raw.get("keep") == Some(&Value::Bool(true));
        return match vault.set_one_password_item_grants(grants, keep) {
            Ok(had) => saved(
                vault,
                request.files,
                StatusCode::OK,
                json!({ "items": count, "had": had }),
            ),
            Err(refusal) => failed(refusal),
        };
    }
    if path == ONE_PASSWORD || path.starts_with(&format!("{ONE_PASSWORD}/")) {
        return not_allowed();
    }
    if path == "/api/logins" && method == Method::POST {
        let raw = match read_body(body, SMALL_BODY).await {
            Ok(raw) => raw,
            Err(response) => return *response,
        };
        let Some(fields) = object(&raw) else {
            return error(StatusCode::BAD_REQUEST, "send the login as a JSON object");
        };
        let Some(host) = normalize_login_host(fields.get("site")) else {
            return error(StatusCode::BAD_REQUEST, errors::SITE);
        };
        let (username, password) = match parse_login_fields(fields, true) {
            Ok(parsed) => parsed,
            Err(text) => return error(StatusCode::BAD_REQUEST, text),
        };
        let totp = match parse_totp_field(fields.get("totp")) {
            Ok(totp) => totp.flatten(),
            Err(text) => return error(StatusCode::BAD_REQUEST, text),
        };
        let Ok(bots) = bots_or_all_parsed(fields, request.exists) else {
            return error(StatusCode::BAD_REQUEST, errors::BOTS);
        };
        let exact = match fields.get("exactHost") {
            None => false,
            Some(Value::Bool(exact)) => *exact,
            Some(_) => return error(StatusCode::BAD_REQUEST, errors::EXACT_HOST),
        };
        let (site, hosts, exact_host) = login_place(&host, &[], exact);
        let Some(password) = password else {
            return error(StatusCode::BAD_REQUEST, errors::PASSWORD);
        };
        let input = NewLogin {
            site,
            hosts,
            exact_host,
            username: username.unwrap_or_default(),
            password,
            totp,
            source: Source::Settings,
            bots,
        };
        return match vault.create_login(input, now) {
            Ok(login) => saved(
                vault,
                request.files,
                StatusCode::CREATED,
                json!({ "login": login }),
            ),
            Err(refusal) => failed(refusal),
        };
    }
    let id = path.strip_prefix("/api/logins/").unwrap_or_default();
    let lowered = id.to_lowercase();
    let linked_id = |prefix: &str| {
        lowered.starts_with(&format!("{prefix}:")) || lowered.starts_with(&format!("{prefix}%3a"))
    };
    if linked_id("1password") {
        return error(StatusCode::CONFLICT, errors::READ_ONLY);
    }
    if linked_id("bitwarden") {
        return error(StatusCode::CONFLICT, errors::BITWARDEN_READ_ONLY);
    }
    if linked_id("bitwarden-secrets") {
        return error(StatusCode::CONFLICT, errors::BITWARDEN_SECRETS_READ_ONLY);
    }
    if !id_shaped(id) {
        return error(StatusCode::NOT_FOUND, "no such login");
    }
    if method == Method::DELETE {
        return match vault.remove_login(id) {
            Ok(true) => saved(vault, request.files, StatusCode::OK, json!({ "ok": true })),
            Ok(false) => error(StatusCode::NOT_FOUND, "no such login"),
            Err(refusal) => failed(refusal),
        };
    }
    if method != Method::PATCH {
        return not_allowed();
    }
    let raw = match read_body(body, SMALL_BODY).await {
        Ok(raw) => raw,
        Err(response) => return *response,
    };
    let Some(fields) = object(&raw) else {
        return error(StatusCode::BAD_REQUEST, "send the change as a JSON object");
    };
    let (username, password) = match parse_login_fields(fields, false) {
        Ok(parsed) => parsed,
        Err(text) => return error(StatusCode::BAD_REQUEST, text),
    };
    let totp = match parse_totp_field(fields.get("totp")) {
        Ok(totp) => totp,
        Err(text) => return error(StatusCode::BAD_REQUEST, text),
    };
    let Ok(bots) = parse_bots(fields.get("bots"), request.exists) else {
        return error(StatusCode::BAD_REQUEST, errors::BOTS);
    };
    let exact_host = match fields.get("exactHost") {
        None => None,
        Some(Value::Bool(exact)) => Some(*exact),
        Some(_) => return error(StatusCode::BAD_REQUEST, errors::EXACT_HOST),
    };
    let site = match fields.get("site") {
        None => None,
        Some(raw) => match normalize_login_host(Some(raw)) {
            Some(site) => Some(site),
            None => return error(StatusCode::BAD_REQUEST, errors::SITE),
        },
    };
    let patch = LoginPatch {
        site,
        username,
        password,
        totp,
        bots,
        exact_host,
    };
    match vault.update_login(id, patch, now) {
        Ok(Updated::Done(login)) => saved(
            vault,
            request.files,
            StatusCode::OK,
            json!({ "login": login }),
        ),
        Ok(Updated::Missing) => error(StatusCode::NOT_FOUND, "no such login"),
        Ok(Updated::Taken) => error(StatusCode::CONFLICT, errors::TAKEN),
        Err(refusal) => failed(refusal),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "companion-direct")]
    #[test]
    fn a_phone_reaches_only_what_pinned_companion_allows() {
        let id = "0123abcd-0123-4567-89ab-0123456789ab";
        for (method, path) in [
            (Method::GET, "/api/vault".to_owned()),
            (Method::POST, "/api/vault/secrets".to_owned()),
            (Method::PATCH, format!("/api/vault/secrets/{id}")),
            (Method::DELETE, format!("/api/logins/{id}")),
            (Method::POST, "/api/logins".to_owned()),
        ] {
            assert!(phone_may_reach(&method, &path), "{method} {path}");
        }
        for (method, path) in [
            (Method::GET, "/api/logins".to_owned()),
            (Method::GET, "/api/vault/secrets".to_owned()),
            (Method::POST, "/api/vault/1password/connect".to_owned()),
            (Method::PUT, "/api/vault/1password/items".to_owned()),
            (Method::DELETE, "/api/vault/1password".to_owned()),
            (Method::PATCH, "/api/vault/secrets/s1".to_owned()),
            (Method::PATCH, format!("/api/logins/{}", id.to_uppercase())),
            (Method::PUT, format!("/api/logins/{id}")),
        ] {
            assert!(!phone_may_reach(&method, &path), "{method} {path}");
        }
    }

    #[test]
    fn login_hosts_follow_node() {
        let host = |raw: &str| normalize_login_host(Some(&json!(raw)));
        assert_eq!(
            host("accounts.example.com").as_deref(),
            Some("accounts.example.com")
        );
        assert_eq!(
            host("https://Example.COM./login?x=1").as_deref(),
            Some("example.com")
        );
        assert_eq!(host("http://localhost:3000").as_deref(), Some("localhost"));
        assert_eq!(host("http://[::1]:8080/").as_deref(), Some("[::1]"));
        assert_eq!(host("intranet"), None);
        assert_eq!(host("ftp://example.com"), None);
        assert_eq!(host("https://user:pw@example.com"), None);
        assert_eq!(host("exa mple.com"), None);
        assert_eq!(host("a\\b.com"), None);
        assert_eq!(normalize_login_host(Some(&json!(5))), None);
    }

    #[test]
    fn totp_keys_follow_node() {
        let key = parse_totp_key("jbsw y3dp ehpk 3pxp").unwrap();
        assert_eq!(key.secret.expose(), "JBSWY3DPEHPK3PXP");
        assert_eq!((key.algorithm, key.digits, key.period), ("SHA1", 6, 30));
        let url = parse_totp_key(
            "otpauth://totp/Ex:me?secret=JBSWY3DPEHPK3PXP&algorithm=sha-256&digits=8&period=60",
        )
        .unwrap();
        assert_eq!((url.algorithm, url.digits, url.period), ("SHA256", 8, 60));
        assert!(parse_totp_key("otpauth://hotp/x?secret=JBSWY3DPEHPK3PXP").is_none());
        assert!(parse_totp_key("JBSWY3DP").is_none());
        assert!(parse_totp_key("JBSWY3DPEHPK3PXPA").is_none());
        assert!(parse_totp_key("not base32!").is_none());
        assert!(!format!("{key:?}").contains("JBSWY3DP"));
    }

    #[test]
    fn names_values_and_bots_follow_node() {
        assert_eq!(
            parse_name(Some(&json!(" a\u{1}b "))),
            Ok(Some("a b".into()))
        );
        assert_eq!(parse_name(Some(&json!(""))), Err(()));
        assert_eq!(parse_name(Some(&json!("x".repeat(81)))), Err(()));
        assert_eq!(parse_name(None), Ok(None));
        assert!(parse_value(Some(&json!("  "))).is_err());
        assert!(parse_value(Some(&json!("x".repeat(VAULT_VALUE_MAX_BYTES + 1)))).is_err());
        let exists = |id: &str| id == "a" || id == "b";
        assert_eq!(
            parse_bots(Some(&json!(["a", "a", "b"])), &exists),
            Ok(Some(Bots::Some(vec!["a".into(), "b".into()])))
        );
        assert_eq!(parse_bots(Some(&json!(["c"])), &exists), Err(()));
        assert_eq!(parse_bots(Some(&json!("some")), &exists), Err(()));
        assert_eq!(parse_bots(Some(&Value::Null), &exists), Err(()));
        let fields = json!({ "bots": null });
        assert_eq!(
            bots_or_all_parsed(fields.as_object().unwrap(), &exists),
            Ok(Bots::All)
        );
    }

    #[test]
    fn login_fields_follow_node() {
        let fields = |value: Value| value.as_object().unwrap().clone();
        assert_eq!(
            parse_login_fields(&fields(json!({})), true).err(),
            Some(errors::PASSWORD)
        );
        assert_eq!(
            parse_login_fields(&fields(json!({ "password": "" })), false).err(),
            Some(errors::PASSWORD)
        );
        assert_eq!(
            parse_login_fields(&fields(json!({ "username": 1 })), false).err(),
            Some("username must be text")
        );
        assert_eq!(
            parse_login_fields(&fields(json!({ "password": "x".repeat(513) })), false).err(),
            Some(errors::LONG)
        );
        let (user, pass) = parse_login_fields(
            &fields(json!({ "username": " me ", "password": "fake" })),
            true,
        )
        .unwrap();
        assert_eq!(user.as_deref(), Some("me"));
        assert_eq!(pass.unwrap().expose(), "fake");
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        path: std::path::PathBuf,
        root: File,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        let root =
            File::from(rustix::fs::open(&path, folder::DIR, rustix::fs::Mode::empty()).unwrap());
        Fixture {
            _dir: dir,
            path,
            root,
        }
    }

    async fn call(
        fixture: &Fixture,
        method: Method,
        path: &str,
        body: Value,
    ) -> (StatusCode, String) {
        let files = RootFiles(&fixture.root);
        let mut vault = Vault::open(&files);
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
        let exists = |id: &str| id == "sales";
        let request = Request {
            method: &method,
            path,
            headers: &headers,
            files: &files,
            exists: &exists,
        };
        let body = Body::from(body.to_string());
        let response = if path.starts_with("/api/vault") {
            vault_route(&request, &mut vault, body).await
        } else {
            login_route(&request, &mut vault, body).await
        };
        let status = response.status();
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, String::from_utf8(bytes.to_vec()).unwrap())
    }

    const VALUE: &str = "fake-crm-token-0123456789";
    const PASSWORD: &str = "fake-password-9876";

    #[tokio::test]
    async fn no_answer_carries_a_saved_value_and_files_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let fixture = fixture();
        let (status, text) = call(
            &fixture,
            Method::POST,
            SECRETS,
            json!({ "name": "CRM", "value": VALUE, "bots": ["sales"] }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{text}");
        assert!(!text.contains(VALUE));
        let id = serde_json::from_str::<Value>(&text).unwrap()["secret"]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let (status, text) = call(&fixture, Method::POST, "/api/logins", json!({ "site": "https://accounts.example.com/x", "username": "me", "password": PASSWORD, "totp": "JBSWY3DPEHPK3PXP" })).await;
        assert_eq!(status, StatusCode::CREATED, "{text}");
        assert!(!text.contains(PASSWORD) && !text.contains("JBSWY3DP"));
        assert!(text.contains("\"site\":\"example.com\""), "{text}");
        let (status, listed) = call(&fixture, Method::GET, "/api/vault", json!({})).await;
        assert_eq!(status, StatusCode::OK);
        for secret in [VALUE, PASSWORD, "JBSWY3DP"] {
            assert!(!listed.contains(secret), "{listed}");
        }
        for name in ["logins.json.enc", "logins-key"] {
            let mode = std::fs::metadata(fixture.path.join(name))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "{name}");
            let bytes = std::fs::read(fixture.path.join(name)).unwrap();
            assert!(!String::from_utf8_lossy(&bytes).contains(VALUE));
        }
        let (status, text) = call(
            &fixture,
            Method::PATCH,
            &format!("{SECRETS}/{id}"),
            json!({ "value": "fake-new-value-1" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(!text.contains("fake-new-value-1"));
        let (status, _) = call(
            &fixture,
            Method::DELETE,
            &format!("{SECRETS}/{id}"),
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = call(
            &fixture,
            Method::DELETE,
            &format!("{SECRETS}/{id}"),
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn refusals_follow_node() {
        let fixture = fixture();
        let (status, _) = call(
            &fixture,
            Method::POST,
            SECRETS,
            json!({ "name": "x", "value": VALUE, "bots": ["support"] }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = call(&fixture, Method::PUT, "/api/vault", json!({})).await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
        let (status, _) = call(&fixture, Method::GET, "/api/vault/other", json!({})).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = call(
            &fixture,
            Method::PATCH,
            "/api/logins/1password:abc",
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        let (status, _) = call(&fixture, Method::POST, "/api/logins/bitwarden", json!({})).await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
        let (status, text) = call(
            &fixture,
            Method::POST,
            "/api/logins/1password",
            json!({ "token": "nope" }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(text.contains("wrong-kind"));
    }

    #[tokio::test]
    async fn an_unreadable_vault_is_never_written_over() {
        let fixture = fixture();
        std::fs::write(
            fixture.path.join("logins.json.enc"),
            b"damaged and longer than twenty-nine bytes",
        )
        .unwrap();
        let (status, text) = call(
            &fixture,
            Method::POST,
            SECRETS,
            json!({ "name": "x", "value": VALUE }),
        )
        .await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(text.contains("could not be opened") && !text.contains(VALUE));
        assert_eq!(
            std::fs::read(fixture.path.join("logins.json.enc")).unwrap(),
            b"damaged and longer than twenty-nine bytes"
        );
        assert!(!fixture.path.join("logins-key").exists());
    }

    #[test]
    fn one_password_shapes() {
        assert_eq!(one_password_key_shape(" "), Some("empty"));
        assert_eq!(one_password_key_shape("abc"), Some("wrong-kind"));
        assert_eq!(one_password_key_shape("ops_a b"), Some("incomplete"));
        assert_eq!(one_password_key_shape("ops_fake"), None);
    }
}
