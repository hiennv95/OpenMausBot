//! Published apps and owner-only pages (pinned Node server/routes/published-apps.ts, server/host/published-apps.ts and
//! server/routes/published-pages.ts with server/pages/owner-links.ts):
//! - GET /api/published-apps: the pages this server published and the sites bots published to Netlify;
//! - POST /api/published-apps/delete `{ id }`: takes one of them down;
//! - GET /api/published-apps/framing: refused past its checks, as this backend fetches no page to read its framing;
//! - POST /api/published-pages/<id>/unpublish: a page card's Unpublish;
//! - GET|HEAD /api/published-pages/<id>/… and POST …/open: an owner-only page at its stable link, for the owner;
//! - GET|HEAD /api/owner-page-files/<token>/…: its files, ahead of the sign-in gate, the token its whole authority.
//!
//! Security: this backend serves one desktop owner, who sees every app here and may delete each; nothing names an app
//! a member could not see because there are no members. A Netlify token is read from the Vault only for the one
//! Delete, sent only to Netlify (or a stand-in on 127.0.0.1), and never answered or logged.
use super::admin_caller::admitted;
use super::integration_http::{Call, send};
use super::{CompanionRead, folder};
use crate::desktop::Desktop;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Extension, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use omb_backend::pages::netlify::{self, Deleted, Site};
use omb_backend::pages::owner_files::OwnerFiles;
use omb_backend::pages::owner_links::{self, Asked, Links, Reply};
use omb_backend::pages::store::{FILE_MAX, OWNER_FILE, PUBLIC_FILE, PageFile, Pages, Which};
use omb_backend::pages::{access, page_id, vault_token};
use omb_backend::registry::{Part, read_leased_part};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Map, Value, json};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

const DELETE_BODY_MAX: usize = 4_096;
const MAX_LISTED: usize = 500;
const DELETE_WITHIN: Duration = Duration::from_secs(20);

#[derive(Clone)]
struct PageRoutes {
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
    held: Arc<Mutex<Option<Pages>>>,
    links: Arc<std::sync::Mutex<Links>>,
}

pub(super) fn router(desktop: Arc<Desktop>, lease: Arc<Mutex<WorkspaceLease>>) -> Router {
    Router::new()
        .route("/api/published-apps", any(apps))
        .route("/api/published-apps/{*rest}", any(apps))
        .route("/api/published-pages/{*rest}", any(pages))
        .route("/api/owner-page-files/{*rest}", any(owner_files))
        .with_state(PageRoutes {
            desktop,
            lease,
            held: Arc::new(Mutex::new(None)),
            links: Arc::new(std::sync::Mutex::new(Links::default())),
        })
}

fn answer(status: u16, body: Value) -> Response {
    (
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        axum::Json(body),
    )
        .into_response()
}

fn no_route(method: &Method, path: &str) -> Response {
    answer(
        404,
        json!({ "error": format!("no route: {method} {path}") }),
    )
}

fn unavailable() -> Response {
    answer(
        503,
        json!({ "error": "Published pages could not be read or saved" }),
    )
}

fn reply(reply: Reply) -> Response {
    let mut response = Response::builder().status(reply.status);
    for (name, value) in reply.headers {
        response = response.header(name, value);
    }
    response
        .body(Body::from(reply.body))
        .unwrap_or_else(|_| unavailable())
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

fn header_text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok()
}

/// `requestOrigin`.
fn request_origin(headers: &HeaderMap) -> Option<String> {
    let host = header_text(headers, "host")?.trim();
    if host.is_empty() {
        return None;
    }
    let proto = match header_text(headers, "x-forwarded-proto")
        .and_then(|value| value.split(',').next())
        .map(|value| value.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("https") => "https",
        _ => "http",
    };
    Some(format!("{proto}://{}", host.to_ascii_lowercase()))
}

/// `http://127.0.0.1:<PORT>`, the address Node's owner-only links name when no public address is set.
fn page_origin(headers: &HeaderMap) -> String {
    let port = header_text(headers, "host")
        .and_then(|host| host.rsplit_once(':'))
        .map(|(_, port)| port.to_owned())
        .unwrap_or_default();
    if port.is_empty() {
        "http://127.0.0.1".into()
    } else {
        format!("http://127.0.0.1:{port}")
    }
}

/// The raw query with its `?`, as `req.url` carries it.
fn raw_search(uri: &Uri) -> String {
    uri.query()
        .map_or_else(String::new, |query| format!("?{query}"))
}

/// `url.search`: empty for an empty query.
fn url_search(uri: &Uri) -> String {
    uri.query()
        .filter(|query| !query.is_empty())
        .map_or_else(String::new, |query| format!("?{query}"))
}

fn read_file(root: &std::fs::File, name: &str) -> Option<Vec<u8>> {
    folder::read(root, name, FILE_MAX).ok()
}

/// Node reads both files once, at start; so are they read here, on the first ask.
fn load(lease: &WorkspaceLease) -> io::Result<Pages> {
    lease.ensure_current()?;
    let root = lease.open_root()?;
    Ok(Pages {
        public: PageFile::parse(read_file(&root, PUBLIC_FILE).as_deref()),
        owner: PageFile::parse(read_file(&root, OWNER_FILE).as_deref()),
    })
}

fn save(lease: &WorkspaceLease, pages: &Pages, which: Which) -> io::Result<()> {
    lease.ensure_current()?;
    let root = lease.open_root()?;
    let name = which.file();
    folder::write_private_atomic(
        &root,
        name,
        &format!(".{name}."),
        pages.file(which).text().as_bytes(),
    )
}

async fn held_pages(routes: &PageRoutes, lease: &WorkspaceLease) -> io::Result<Pages> {
    let mut held = routes.held.lock().await;
    if held.is_none() {
        *held = Some(load(lease)?);
    }
    Ok(held.clone().expect("loaded"))
}

/// `unpublishNow` for a card's Unpublish and a Delete. The cards that show a page are re-drawn in their conversations
/// by Node; this backend does not patch conversation messages yet, so a page some card shows is refused before
/// anything changes.
async fn unpublish(routes: &PageRoutes, page: &str) -> Response {
    let lease = routes.lease.lock().await;
    let mut held = routes.held.lock().await;
    if held.is_none() {
        match load(&lease) {
            Ok(pages) => *held = Some(pages),
            Err(_) => return unavailable(),
        }
    }
    let pages = held.as_mut().expect("loaded");
    let files = OwnerFiles::new(lease.directory());
    let record = pages.get(page).cloned();
    let owner = match &record {
        Some(record) => record["visibility"] == "owner",
        None => files.has(page),
    };
    if !owner {
        let (status, words) = access::no_access(access::desktop_parent());
        return answer(status, json!({ "error": words }));
    }
    if record
        .as_ref()
        .and_then(|record| record["cards"].as_array())
        .is_some_and(|cards| !cards.is_empty())
    {
        return answer(
            501,
            json!({ "error": "This backend does not unpublish a page a conversation shows yet" }),
        );
    }
    if files.remove(page).is_err() {
        return unavailable();
    }
    let mut next = pages.clone();
    let card = match next.forget(page) {
        Some((record, which)) => {
            if save(&lease, &next, which).is_err() {
                return unavailable();
            }
            let mut card = Map::new();
            card.insert("state".into(), json!("unpublished"));
            if let Some(title) = record.get("title") {
                card.insert("title".into(), title.clone());
            }
            card.insert("pageId".into(), json!(page));
            card.insert("url".into(), record["url"].clone());
            if truthy(&record["visibility"]) {
                card.insert("visibility".into(), record["visibility"].clone());
            }
            Value::Object(card)
        }
        None => {
            json!({ "state": "unpublished", "title": page, "pageId": page, "visibility": "owner" })
        }
    };
    *pages = next;
    answer(200, json!({ "ok": true, "card": card }))
}

fn truthy(value: &Value) -> bool {
    omb_backend::routines::object::truthy(Some(value))
}

/// One thing on the Published apps page, and how a Delete takes it down.
enum Remove {
    Page(String),
    Site {
        bot: String,
        site: Site,
        roots: Vec<PathBuf>,
    },
}

struct Entry {
    app: Map<String, Value>,
    thread: Option<String>,
    key: Option<String>,
    remove: Remove,
}

fn text_of(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// `messageFileRootsForThread` without the attachment store: the conversation's folder (a task's own, else the bot's
/// working folder), then the bot's own workspace.
fn bot_roots(bot: &Value, data: &Path) -> Vec<PathBuf> {
    let id = bot["id"].as_str().unwrap_or("");
    let attachments = data.join("attachments");
    let tasks = bot["tasks"].as_array().map_or(&[][..], Vec::as_slice);
    let threads =
        std::iter::once(&bot["threadId"]).chain(tasks.iter().map(|task| &task["threadId"]));
    let mut roots: Vec<PathBuf> = Vec::new();
    for thread in threads.filter_map(Value::as_str) {
        let task = tasks.iter().find(|task| task["threadId"] == thread);
        let conversation = match task.and_then(|task| task.get("cwd")) {
            None => bot["cwd"].as_str(),
            Some(pinned) => pinned.as_str(),
        };
        for root in conversation
            .map(PathBuf::from)
            .into_iter()
            .chain([data.join("workspaces").join(id)])
        {
            if root != attachments && !roots.contains(&root) {
                roots.push(root);
            }
        }
    }
    roots
}

fn listing(
    bots: &[Value],
    pages: &Pages,
    data: &Path,
    home: Option<&Path>,
    base: &str,
) -> Vec<Entry> {
    let name_of = |id: &Value| {
        bots.iter()
            .find(|bot| bot["id"] == *id)
            .and_then(|bot| bot.get("name").filter(|name| !name.is_null()).cloned())
            .unwrap_or_else(|| json!(""))
    };
    let mut entries: Vec<Entry> = pages
        .list()
        .map(|page| {
            let page_id = page["pageId"].as_str().unwrap_or("").to_owned();
            let mut app = Map::new();
            app.insert("id".into(), json!(format!("page-{page_id}")));
            app.insert("source".into(), json!("page"));
            app.insert(
                "title".into(),
                if truthy(&page["title"]) {
                    page["title"].clone()
                } else {
                    json!(page_id)
                },
            );
            app.insert("url".into(), page["url"].clone());
            let mut bot = Map::new();
            bot.insert("id".into(), page["botId"].clone());
            bot.insert("name".into(), name_of(&page["botId"]));
            app.insert("bot".into(), Value::Object(bot));
            if let Some(at) = page.get("updatedAt").filter(|at| !at.is_null()) {
                app.insert("publishedAt".into(), at.clone());
            }
            app.insert(
                "access".into(),
                json!(if page["visibility"] == "owner" {
                    "owner"
                } else {
                    "link"
                }),
            );
            let thread = page["cards"]
                .as_array()
                .and_then(|cards| cards.last())
                .and_then(|card| text_of(&card["threadId"]));
            Entry {
                app,
                thread,
                key: None,
                remove: Remove::Page(page_id),
            }
        })
        .collect();
    let mut sites: Vec<(bool, Entry)> = Vec::new();
    for bot in bots {
        let roots = bot_roots(bot, data);
        let id = bot["id"].as_str().unwrap_or("").to_owned();
        let own: Vec<&str> = std::iter::once(&bot["threadId"])
            .chain(
                bot["tasks"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|task| &task["threadId"]),
            )
            .filter_map(Value::as_str)
            .collect();
        for site in netlify::find_sites(&roots, home, base)
            .into_iter()
            .filter(|site| !site.included)
        {
            let folder = netlify::resolve(&site.file);
            let folder = folder.parent().unwrap_or(Path::new("/"));
            let home_thread = own
                .iter()
                .find(|thread| {
                    netlify::within(
                        folder,
                        &netlify::resolve(&data.join("task-workspaces").join(&id).join(thread)),
                    )
                })
                .map(|thread| (*thread).to_owned());
            let mut app = Map::new();
            app.insert("id".into(), json!(format!("netlify-{id}-{}", site.site_id)));
            app.insert("source".into(), json!("netlify"));
            app.insert("title".into(), json!(site.title));
            app.insert("url".into(), json!(site.url));
            let mut owner = Map::new();
            owner.insert("id".into(), bot["id"].clone());
            if let Some(name) = bot.get("name") {
                owner.insert("name".into(), name.clone());
            }
            app.insert("bot".into(), Value::Object(owner));
            app.insert("publishedAt".into(), js_number(site.published_at));
            app.insert("access".into(), json!(site.access.word()));
            if let Some(manage) = &site.manage_url {
                app.insert("manageUrl".into(), json!(manage));
            }
            let entry = Entry {
                app,
                thread: home_thread.clone(),
                key: Some(format!("netlify-{}", site.site_id)),
                remove: Remove::Site {
                    bot: id.clone(),
                    site,
                    roots: roots.clone(),
                },
            };
            sites.push((home_thread.is_some(), entry));
        }
    }
    sites.sort_by_key(|(home, _)| !home);
    entries.extend(sites.into_iter().map(|(_, entry)| entry));
    let mut listed = std::collections::HashSet::new();
    entries.retain(|entry| {
        entry
            .key
            .as_ref()
            .is_none_or(|key| listed.insert(key.clone()))
    });
    for entry in &mut entries {
        if let Some(thread) = &entry.thread {
            entry.app.insert("threadId".into(), json!(thread));
        }
        entry.app.insert("canDelete".into(), json!(true));
    }
    let at = |entry: &Entry| entry.app.get("publishedAt").and_then(Value::as_f64);
    entries.sort_by(|a, b| match (at(a), at(b)) {
        (Some(a), Some(b)) => b.partial_cmp(&a).unwrap_or(std::cmp::Ordering::Equal),
        _ => std::cmp::Ordering::Equal,
    });
    entries.truncate(MAX_LISTED);
    entries
}

/// A whole number of milliseconds is written as JavaScript writes it, without a fraction.
fn js_number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
        json!(value as i64)
    } else {
        json!(value)
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
}

async fn shown(routes: &PageRoutes) -> io::Result<(Vec<Entry>, PathBuf)> {
    let lease = routes.lease.lock().await;
    let pages = held_pages(routes, &lease).await?;
    let bots = read_leased_part(&lease, Part::Bots).map_err(|_| io::Error::other("roster"))?;
    let bots = bots.as_array().cloned().unwrap_or_default();
    let data = lease.configured_directory().to_path_buf();
    let real = lease.directory().to_path_buf();
    drop(lease);
    let base = netlify::api_base_from_env();
    let home = home_dir();
    let entries =
        tokio::task::spawn_blocking(move || listing(&bots, &pages, &data, home.as_deref(), &base))
            .await
            .map_err(io::Error::other)?;
    Ok((entries, real))
}

/// Must match src/lib/page-open.ts `isPublishedPageUrl`.
fn is_page_url(value: &str) -> bool {
    let Ok(url) = url::Url::parse(value) else {
        return false;
    };
    let Some(host) = url.host_str().map(str::to_ascii_lowercase) else {
        return false;
    };
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && host.strip_suffix(".mausbot.page").is_some_and(page_id)
}

/// `lists`: an address inside an app this viewer is shown.
/// `lists`: whether an app shown to this viewer holds the address. `Err` where Node's `new URL` throws on a listed app's
/// address before one matches, which pinned Node answers as a 500.
fn lists(entries: &[Entry], asked: &str) -> Result<bool, ()> {
    let Ok(asked) = url::Url::parse(asked) else {
        return Ok(false);
    };
    for entry in entries {
        let Some(base) = entry
            .app
            .get("url")
            .and_then(Value::as_str)
            .filter(|url| !url.is_empty())
        else {
            continue;
        };
        let base = url::Url::parse(base).map_err(drop)?;
        if asked.origin() == base.origin() && asked.path().starts_with(base.path()) {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn body_json(body: Body, limit: usize) -> Result<Value, Box<Response>> {
    let too_large = || Box::new(answer(413, json!({ "error": "body too large" })));
    let bytes = to_bytes(body, limit + 1).await.map_err(|_| too_large())?;
    if bytes.len() > limit {
        return Err(too_large());
    }
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    let text = String::from_utf8_lossy(&bytes);
    omb_backend::json_input::from_str::<Value>(&text)
        .map_err(|_| Box::new(answer(400, json!({ "error": "invalid JSON body" }))))
}

fn refusal(status: u16, error: &str, code: &str, manage: Option<&str>) -> Response {
    let mut body = json!({ "error": error, "code": code });
    if let Some(manage) = manage {
        body["manageUrl"] = json!(manage);
    }
    answer(status, body)
}

/// `deleteNetlifySite`: the token goes in the one request's header and nowhere else.
async fn delete_site(site_id: &str, token: &str) -> Deleted {
    let url = netlify::delete_url(&netlify::api_base_from_env(), site_id);
    let mut call = Call::new(Method::DELETE, &url);
    call.headers
        .push(("authorization", format!("Bearer {token}")));
    call.headers.push(("accept", "*/*".into()));
    call.within = DELETE_WITHIN;
    call.limit = 64 * 1024;
    match send(call).await {
        Ok(answer) => netlify::deleted(answer.status),
        Err(_) => Deleted::Failed,
    }
}

async fn delete(routes: &PageRoutes, body: Body) -> Response {
    let body = match body_json(body, DELETE_BODY_MAX).await {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let id = body
        .as_object()
        .filter(|object| object.len() == 1)
        .and_then(|object| object.get("id"))
        .and_then(Value::as_str)
        .filter(|id| (1..=300).contains(&id.encode_utf16().count()))
        .map(str::to_owned);
    let Some(id) = id else {
        return answer(
            400,
            json!({ "error": "Delete takes id, the published app to delete." }),
        );
    };
    let (entries, data) = match shown(routes).await {
        Ok(shown) => shown,
        Err(_) => return unavailable(),
    };
    let Some(found) = entries
        .into_iter()
        .find(|entry| entry.app.get("id") == Some(&json!(id)))
    else {
        return refusal(404, "No such published app.", "gone", None);
    };
    let manage = found
        .app
        .get("manageUrl")
        .and_then(Value::as_str)
        .map(str::to_owned);
    match found.remove {
        Remove::Page(page) => {
            let outcome = unpublish(routes, &page).await;
            if outcome.status() == StatusCode::OK {
                answer(200, json!({ "ok": true }))
            } else if outcome.status() == StatusCode::NOT_IMPLEMENTED {
                outcome
            } else {
                refusal(
                    502,
                    "The app could not be deleted. Try again.",
                    "failed",
                    None,
                )
            }
        }
        Remove::Site { bot, site, roots } => {
            let reading = data.clone();
            let token =
                tokio::task::spawn_blocking(move || vault_token::netlify_token(&reading, &bot))
                    .await
                    .ok()
                    .flatten();
            let Some(token) = token else {
                return refusal(
                    409,
                    "No saved Netlify token can be used for this, so the app can't be deleted from here. Delete it on Netlify.",
                    "no_token",
                    manage.as_deref(),
                );
            };
            match delete_site(&site.site_id, &token).await {
                Deleted::Done => {
                    let base = netlify::api_base_from_env();
                    let _ = tokio::task::spawn_blocking(move || {
                        netlify::forget_record(&site, &roots, &base)
                    })
                    .await;
                    answer(200, json!({ "ok": true }))
                }
                Deleted::TokenRefused => refusal(
                    409,
                    "Netlify refused the saved token, so the app can't be deleted from here. Delete it on Netlify.",
                    "token_refused",
                    manage.as_deref(),
                ),
                Deleted::Failed => refusal(
                    502,
                    "The app could not be deleted. Try again.",
                    "failed",
                    None,
                ),
            }
        }
    }
}

async fn apps(
    State(routes): State<PageRoutes>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    body: Body,
) -> Response {
    let caller = match admitted(&routes.desktop, &headers, &companion, &method) {
        Ok(caller) => caller,
        Err(refusal) => return *refusal,
    };
    let answered = published_apps(&routes, method, uri, body).await;
    caller.respond(answered)
}

/// Every app this workspace shows. A client session, which Node shows only its own bots' apps, is refused before this.
async fn published_apps(routes: &PageRoutes, method: Method, uri: Uri, body: Body) -> Response {
    let path = uri.path().to_owned();
    match (&method, path.as_str()) {
        (&Method::GET, "/api/published-apps") => match shown(routes).await {
            Ok((entries, _)) => {
                let apps: Vec<Value> = entries
                    .into_iter()
                    .map(|entry| Value::Object(entry.app))
                    .collect();
                answer(200, json!({ "apps": apps }))
            }
            Err(_) => unavailable(),
        },
        (&Method::GET, "/api/published-apps/framing") => {
            let query: Vec<(String, String)> =
                url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
                    .map(|(key, value)| (key.into_owned(), value.into_owned()))
                    .collect();
            let get = |name: &str| {
                query
                    .iter()
                    .find(|(key, _)| key == name)
                    .map(|(_, value)| value.clone())
                    .filter(|value| !value.is_empty())
            };
            let (Some(page), Some(_origin)) = (get("url"), get("origin")) else {
                return answer(400, json!({ "error": "url and origin are required." }));
            };
            if !netlify::is_site_url(&page) && !is_page_url(&page) {
                match shown(routes).await {
                    Ok((entries, _)) => match lists(&entries, &page) {
                        Ok(true) => {}
                        Ok(false) => {
                            return answer(404, json!({ "error": "No such published app." }));
                        }
                        Err(()) => return answer(500, json!({ "error": "Invalid URL" })),
                    },
                    Err(_) => return unavailable(),
                }
            }
            answer(
                501,
                json!({ "error": "This backend does not check a published app's framing yet" }),
            )
        }
        (&Method::POST, "/api/published-apps/delete") => delete(routes, body).await,
        _ => no_route(&method, &path),
    }
}

async fn pages(
    State(routes): State<PageRoutes>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let path = uri.path().to_owned();
    let owner_page = |held: &Option<Pages>, page: &str| {
        held.as_ref().is_some_and(|pages| pages.owner_only(page))
    };
    if method == Method::GET || method == Method::HEAD {
        let (held, files) = {
            let lease = routes.lease.lock().await;
            match held_pages(&routes, &lease).await {
                Ok(pages) => (Some(pages), OwnerFiles::new(lease.directory())),
                Err(_) => return unavailable(),
            }
        };
        let search = raw_search(&uri);
        let asked = Asked {
            method: method.as_str(),
            path: &path,
            search: &search,
            origin: request_origin(&headers),
            cookie: header_text(&headers, "cookie"),
            fetch_mode: header_text(&headers, "sec-fetch-mode"),
            fetch_dest: header_text(&headers, "sec-fetch-dest"),
            request_origin_header: header_text(&headers, "origin"),
        };
        let early = {
            let mut links = routes
                .links
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            links.serve(&files, &asked, &|page| owner_page(&held, page), now_ms())
        };
        if let Some(early) = early {
            return reply(early);
        }
    }
    let authorized = if method == Method::GET || method == Method::HEAD {
        routes.desktop.authorize_read(&headers).map(|_| ())
    } else {
        routes.desktop.authorize_write(&headers)
    };
    if let Err(refusal) = authorized {
        return crate::protocol::refusal_response(refusal);
    }
    let Some((page, tail)) = owner_links::page_path(&path) else {
        return no_route(&method, &path);
    };
    if method == Method::POST && tail == Some("/unpublish") {
        return unpublish(&routes, page).await;
    }
    let open = method == Method::POST && tail == Some("/open");
    if !(open || method == Method::GET || method == Method::HEAD) {
        return no_route(&method, &path);
    }
    let held = {
        let lease = routes.lease.lock().await;
        match held_pages(&routes, &lease).await {
            Ok(pages) => pages,
            Err(_) => return unavailable(),
        }
    };
    if !held.owner_only(page) {
        return no_route(&method, &path);
    }
    let viewer = "loopback";
    let files = {
        let lease = routes.lease.lock().await;
        OwnerFiles::new(lease.directory())
    };
    let origin = request_origin(&headers);
    let mut links = routes
        .links
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if open {
        return answer(
            200,
            json!({ "url": links.open_url(page, viewer, &page_origin(&headers), now_ms()) }),
        );
    }
    reply(links.serve_page(
        &files,
        method.as_str(),
        page,
        tail,
        &url_search(&uri),
        origin.as_deref(),
        viewer,
        now_ms(),
    ))
}

async fn owner_files(
    State(routes): State<PageRoutes>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let path = uri.path().to_owned();
    let (held, files) = {
        let lease = routes.lease.lock().await;
        match held_pages(&routes, &lease).await {
            Ok(pages) => (pages, OwnerFiles::new(lease.directory())),
            Err(_) => return unavailable(),
        }
    };
    let search = raw_search(&uri);
    let asked = Asked {
        method: method.as_str(),
        path: &path,
        search: &search,
        origin: request_origin(&headers),
        cookie: None,
        fetch_mode: header_text(&headers, "sec-fetch-mode"),
        fetch_dest: header_text(&headers, "sec-fetch-dest"),
        request_origin_header: header_text(&headers, "origin"),
    };
    let mut links = routes
        .links
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match links.serve(&files, &asked, &|page| held.owner_only(page), now_ms()) {
        Some(early) => reply(early),
        None => no_route(&method, &path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "abcdefghij0123456789";

    #[test]
    fn the_listing_shows_pages_and_sites_newest_first_each_site_once() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let site = data.join("task-workspaces/b1/t2/site");
        std::fs::create_dir_all(&site).unwrap();
        std::fs::write(site.join(".netlify-site.json"), r#"{"siteId":"s1","url":"https://a.netlify.app","publishedAt":"2026-01-02T00:00:00Z","adminUrl":"https://app.netlify.com/sites/a"}"#).unwrap();
        let again = data.join("workspaces/b1/older/copy");
        std::fs::create_dir_all(&again).unwrap();
        std::fs::write(
            again.join(".netlify-site.json"),
            r#"{"siteId":"s1","url":"https://a.netlify.app"}"#,
        )
        .unwrap();
        let bots = vec![
            json!({"id": "b1", "name": "Ann", "threadId": "t1", "tasks": [{"threadId": "t2", "cwd": data.join("task-workspaces/b1/t2")}]}),
        ];
        let pages = Pages {
            public: PageFile {
                records: vec![
                    json!({"pageId": ID, "url": "https://x.mausbot.page", "botId": "b1", "title": "", "updatedAt": 5, "cards": [{"threadId": "t1", "messageId": "m"}]}),
                ],
            },
            owner: PageFile::default(),
        };
        let entries = listing(&bots, &pages, data, None, netlify::API);
        let apps: Vec<Value> = entries
            .into_iter()
            .map(|entry| Value::Object(entry.app))
            .collect();
        assert_eq!(
            serde_json::to_string(&apps).unwrap(),
            serde_json::to_string(&json!([
                {"id": "netlify-b1-s1", "source": "netlify", "title": "a.netlify.app", "url": "https://a.netlify.app/", "bot": {"id": "b1", "name": "Ann"},
                 "publishedAt": 1_767_312_000_000_i64, "access": "unknown", "manageUrl": "https://app.netlify.com/sites/a", "threadId": "t2", "canDelete": true},
                {"id": format!("page-{ID}"), "source": "page", "title": ID, "url": "https://x.mausbot.page", "bot": {"id": "b1", "name": "Ann"},
                 "publishedAt": 5, "access": "link", "threadId": "t1", "canDelete": true},
            ]))
            .unwrap()
        );
    }

    #[test]
    fn a_page_url_is_one_label_of_mausbot_page_over_https() {
        assert!(is_page_url(&format!("https://{ID}.mausbot.page/x")));
        assert!(!is_page_url(&format!("http://{ID}.mausbot.page/")));
        assert!(!is_page_url("https://short.mausbot.page/"));
    }

    #[test]
    fn a_whole_millisecond_count_has_no_fraction() {
        assert_eq!(js_number(5.0).to_string(), "5");
        assert_eq!(js_number(5.25).to_string(), "5.25");
    }
}
