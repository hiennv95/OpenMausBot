//! How an owner-only page opens (pinned Node server/pages/owner-links.ts). No reusable secret ever sits in an address
//! bar:
//! - The page's address is its stable link, /api/published-pages/<id>/. It answers only the owner: a request the sign-in
//!   gate vouches for, or a browser holding the page's own cookie.
//! - That cookie comes from a one-time code (POST .../open), spent on first use and good for two minutes; the answer
//!   moves the browser to the link without it. The cookie is HttpOnly, scoped to that page's path, and answers only
//!   while the page is still owner-only.
//! - The page runs in an opaque-origin sandbox, which sends no cookie with its own files, so its relative URLs resolve to
//!   a token folder (/api/owner-page-files/<token>/) through a <base> written ahead of the page. That token lives only in
//!   the page's markup: opening a token URL as a page moves the browser back to the stable link, and the files answer
//!   cross-origin reads only to the sandbox's own (null) origin.
use super::owner_files::OwnerFiles;
use super::{encode_component, extension, page_file_path, page_file_type, page_id};
use base64::Engine;

pub const FILES_PREFIX: &str = "/api/owner-page-files/";
pub const PAGE_PREFIX: &str = "/api/published-pages/";
pub const COOKIE: &str = "omb_owner_page";
pub const CODE: &str = "omb_page_code";
const DAY_MS: u64 = 24 * 60 * 60_000;
const CODE_MS: u64 = 2 * 60_000;
const MAX_TOKENS: usize = 2_000;
const MAX_CODES: usize = 200;

/// Must match shared/app-frame/csp.ts `BOT_HTML_CDNS`, `FONT_STYLES` and `FONT_FILES`.
const CDNS: &str = "https://cdnjs.cloudflare.com https://cdn.jsdelivr.net https://unpkg.com";
const FONT_STYLES: &str = "https://fonts.googleapis.com";
const FONT_FILES: &str = "https://fonts.gstatic.com";

/// Must match shared/app-frame/csp.ts `BOT_HTML_CSP`.
fn bot_html_csp() -> [String; 13] {
    [
        "default-src 'none'".into(),
        format!("script-src 'unsafe-inline' 'unsafe-eval' 'wasm-unsafe-eval' {CDNS}"),
        format!("style-src 'unsafe-inline' {CDNS} {FONT_STYLES}"),
        format!("font-src data: {CDNS} {FONT_FILES}"),
        format!("img-src data: blob: {CDNS}"),
        "media-src data: blob:".into(),
        format!("connect-src {CDNS}"),
        "worker-src blob:".into(),
        "frame-src 'none'".into(),
        "object-src 'none'".into(),
        "base-uri 'none'".into(),
        "form-action 'none'".into(),
        "manifest-src 'none'".into(),
    ]
}

/// `ownerPageCsp`: its own files load, inline code runs, and it stays in an opaque origin, so it can reach neither the
/// app's cookies nor its API.
pub fn csp(origin: &str) -> String {
    let mut out: Vec<String> = bot_html_csp()
        .into_iter()
        .map(|directive| {
            let name = directive.split(' ').next().unwrap_or("");
            if [
                "script-src",
                "style-src",
                "font-src",
                "img-src",
                "media-src",
                "connect-src",
                "worker-src",
            ]
            .contains(&name)
            {
                format!("{directive} {origin}")
            } else if directive == "base-uri 'none'" {
                format!("base-uri {origin}{FILES_PREFIX}")
            } else if directive == "default-src 'none'" {
                format!("default-src {origin}")
            } else {
                directive
            }
        })
        .collect();
    out.push("sandbox allow-scripts allow-forms allow-modals allow-downloads allow-top-navigation-by-user-activation".into());
    out.join("; ")
}

/// `stripDocumentPreamble` (shared/app-frame/document.ts): an unterminated comment swallows the rest, as a browser's
/// parser would.
pub fn strip_preamble(html: &str) -> &str {
    let mut rest = html;
    loop {
        let before = rest;
        rest = rest
            .trim_start_matches(|c: char| c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}'));
        if let Some(after) = rest.strip_prefix("<!--") {
            rest = after.find("-->").map_or("", |end| &after[end + 3..]);
        } else if rest.starts_with("<!") || rest.starts_with("<?") {
            rest = rest.find('>').map_or("", |end| &rest[end + 1..]);
        }
        if rest.len() == before.len() {
            return rest;
        }
    }
}

fn escape_attribute(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// An answer, written by the route.
#[derive(Debug, PartialEq)]
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

fn text(status: u16, words: &str) -> Reply {
    Reply {
        status,
        headers: vec![
            ("content-type", "text/plain; charset=utf-8".into()),
            ("cache-control", "private, no-store".into()),
            ("x-content-type-options", "nosniff".into()),
        ],
        body: words.as_bytes().to_vec(),
    }
}

fn redirect(status: u16, location: String) -> Reply {
    Reply {
        status,
        headers: vec![
            ("location", location),
            ("cache-control", "private, no-store".into()),
            ("referrer-policy", "no-referrer".into()),
        ],
        body: Vec::new(),
    }
}

/// What the route reads of the request.
pub struct Asked<'a> {
    pub method: &'a str,
    pub path: &'a str,
    /// The raw query, with its `?`, or empty.
    pub search: &'a str,
    /// `requestOrigin`: `http://<host>` (https when a proxy said so), or None without a Host.
    pub origin: Option<String>,
    pub cookie: Option<&'a str>,
    pub fetch_mode: Option<&'a str>,
    pub fetch_dest: Option<&'a str>,
    pub request_origin_header: Option<&'a str>,
}

#[derive(Clone)]
struct Grant {
    page: String,
    viewer: String,
    used: u64,
}

/// Token folders, page cookies and one-time codes, each keyed by a random 32-byte token, oldest first.
#[derive(Default)]
pub struct Links {
    folders: Vec<(String, Grant)>,
    cookies: Vec<(String, Grant)>,
    codes: Vec<(String, Grant)>,
}

fn token() -> String {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("the system random source");
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn token_shape(value: &str) -> bool {
    value.len() == 43
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn sweep(map: &mut Vec<(String, Grant)>, now: u64, ttl: u64, max: usize) {
    map.retain(|(_, grant)| now.saturating_sub(grant.used) <= ttl);
    while map.len() >= max {
        map.remove(0);
    }
}

fn cookie_value<'a>(header: &'a str, name: &str) -> Option<&'a str> {
    header.split(';').find_map(|part| {
        let at = part.find('=').filter(|at| *at > 0)?;
        (part[..at].trim() == name).then(|| part[at + 1..].trim())
    })
}

impl Links {
    fn live(
        grant: Option<&Grant>,
        page: Option<&str>,
        now: u64,
        ttl: u64,
        owner_page: &dyn Fn(&str) -> bool,
    ) -> bool {
        grant.is_some_and(|grant| {
            page.is_none_or(|page| grant.page == page)
                && now.saturating_sub(grant.used) <= ttl
                && owner_page(&grant.page)
        })
    }

    /// The token folder this viewer's copy of the page loads its files from; the same token while it is in use.
    pub fn folder(&mut self, page: &str, viewer: &str, now: u64) -> String {
        if let Some((key, grant)) = self
            .folders
            .iter_mut()
            .find(|(_, grant)| grant.page == page && grant.viewer == viewer)
        {
            grant.used = now;
            return format!("{FILES_PREFIX}{key}/");
        }
        sweep(&mut self.folders, now, DAY_MS, MAX_TOKENS);
        let minted = token();
        self.folders.push((
            minted.clone(),
            Grant {
                page: page.into(),
                viewer: viewer.into(),
                used: now,
            },
        ));
        format!("{FILES_PREFIX}{minted}/")
    }

    /// `openUrl`: a one-time code that opens the page in a browser.
    pub fn open_url(&mut self, page: &str, viewer: &str, page_origin: &str, now: u64) -> String {
        sweep(&mut self.codes, now, CODE_MS, MAX_CODES);
        let code = token();
        self.codes.push((
            code.clone(),
            Grant {
                page: page.into(),
                viewer: viewer.into(),
                used: now,
            },
        ));
        format!(
            "{}{PAGE_PREFIX}{page}/?{CODE}={code}",
            page_origin.trim_end_matches('/')
        )
    }

    /// `servePage`: one file of the page at its stable link. An HTML file's relative URLs resolve to the viewer's
    /// token folder.
    #[allow(clippy::too_many_arguments)]
    pub fn serve_page(
        &mut self,
        files: &OwnerFiles,
        method: &str,
        page: &str,
        rest: Option<&str>,
        search: &str,
        origin: Option<&str>,
        viewer: &str,
        now: u64,
    ) -> Reply {
        let base = format!("{PAGE_PREFIX}{page}");
        let Some(rest) = rest else {
            return redirect(308, format!("{base}/{search}"));
        };
        let raw = &rest[1..];
        let wanted = if raw.is_empty() || raw.ends_with('/') {
            format!("{raw}index.html")
        } else {
            raw.to_owned()
        };
        let Some(file) = page_file_path(&wanted) else {
            return text(400, "Not a file of this page.");
        };
        let Some(body) = files.read(page, &file) else {
            return text(404, "Not found.");
        };
        let kind = extension(&file);
        let sent = if kind == "html" || kind == "htm" {
            let dir = match file.rfind('/') {
                Some(at) => format!(
                    "{}/",
                    file[..at]
                        .split('/')
                        .map(encode_component)
                        .collect::<Vec<_>>()
                        .join("/")
                ),
                None => String::new(),
            };
            let folder = self.folder(page, viewer, now);
            let html = String::from_utf8_lossy(&body);
            format!(
                "<!DOCTYPE html><base href=\"{}\">{}",
                escape_attribute(&format!("{folder}{dir}")),
                strip_preamble(&html)
            )
            .into_bytes()
        } else {
            body
        };
        Reply {
            status: 200,
            headers: vec![
                (
                    "content-security-policy",
                    csp(origin.unwrap_or("http://127.0.0.1")),
                ),
                ("x-content-type-options", "nosniff".into()),
                ("referrer-policy", "no-referrer".into()),
                ("cache-control", "private, no-store".into()),
                (
                    "content-type",
                    page_file_type(&kind)
                        .unwrap_or("application/octet-stream")
                        .into(),
                ),
                ("content-length", sent.len().to_string()),
            ],
            body: if method == "HEAD" { Vec::new() } else { sent },
        }
    }

    /// `serve`, ahead of the sign-in gate: the token folders, a code being spent, and the stable link for a browser
    /// holding the page's cookie. None leaves the request to the gate and the route.
    pub fn serve(
        &mut self,
        files: &OwnerFiles,
        asked: &Asked,
        owner_page: &dyn Fn(&str) -> bool,
        now: u64,
    ) -> Option<Reply> {
        if let Some(rest) = asked.path.strip_prefix(FILES_PREFIX) {
            let (key, after) = match rest.find('/') {
                Some(slash) => (&rest[..slash], Some(&rest[slash + 1..])),
                None => (rest, None),
            };
            if asked.method != "GET" && asked.method != "HEAD" {
                return Some(text(405, "Read only."));
            }
            let found = token_shape(key)
                .then(|| self.folders.iter().position(|(held, _)| held == key))
                .flatten();
            let grant = found.map(|at| self.folders[at].1.clone());
            let (Some(at), Some(after)) = (found, after) else {
                return Some(text(404, "Not found."));
            };
            if !Self::live(grant.as_ref(), None, now, DAY_MS, owner_page) {
                return Some(text(404, "Not found."));
            }
            let page = grant.map(|grant| grant.page).unwrap_or_default();
            if asked.fetch_mode == Some("navigate") && asked.fetch_dest == Some("document") {
                return Some(redirect(
                    303,
                    format!("{PAGE_PREFIX}{page}/{after}{}", asked.search),
                ));
            }
            self.folders[at].1.used = now;
            let Some(file) = page_file_path(after) else {
                return Some(text(400, "Not a file of this page."));
            };
            let Some(body) = files.read(&page, &file) else {
                return Some(text(404, "Not found."));
            };
            let mut headers = vec![
                (
                    "content-type",
                    page_file_type(&extension(&file))
                        .unwrap_or("application/octet-stream")
                        .to_owned(),
                ),
                ("content-length", body.len().to_string()),
                (
                    "content-security-policy",
                    csp(asked.origin.as_deref().unwrap_or("http://127.0.0.1")),
                ),
                ("x-content-type-options", "nosniff".into()),
                ("referrer-policy", "no-referrer".into()),
                ("cache-control", "private, no-store".into()),
                ("vary", "origin".into()),
            ];
            if asked.request_origin_header == Some("null") {
                headers.push(("access-control-allow-origin", "null".into()));
            }
            return Some(Reply {
                status: 200,
                headers,
                body: if asked.method == "HEAD" {
                    Vec::new()
                } else {
                    body
                },
            });
        }
        let (page, tail) = page_path(asked.path)?;
        if (asked.method != "GET" && asked.method != "HEAD") || !owner_page(page) {
            return None;
        }
        let query = asked.search.strip_prefix('?').unwrap_or(asked.search);
        let params: Vec<(String, String)> = url::form_urlencoded::parse(query.as_bytes())
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        let code = params
            .iter()
            .find(|(key, _)| key == CODE)
            .map(|(_, value)| value.clone());
        if let Some(code) = &code {
            let granted = self
                .codes
                .iter()
                .position(|(held, _)| held == code)
                .map(|at| self.codes.remove(at).1);
            if Self::live(granted.as_ref(), Some(page), now, CODE_MS, owner_page)
                && let Some(grant) = granted
            {
                sweep(&mut self.cookies, now, DAY_MS, MAX_TOKENS);
                let cookie = token();
                self.cookies
                    .push((cookie.clone(), Grant { used: now, ..grant }));
                let kept: Vec<_> = params.iter().filter(|(key, _)| key != CODE).collect();
                let rest = url::form_urlencoded::Serializer::new(String::new())
                    .extend_pairs(kept)
                    .finish();
                let secure = asked
                    .origin
                    .as_deref()
                    .is_some_and(|origin| origin.starts_with("https://"));
                let mut reply = redirect(
                    303,
                    format!(
                        "{PAGE_PREFIX}{page}{}{}",
                        tail.unwrap_or("/"),
                        if rest.is_empty() {
                            String::new()
                        } else {
                            format!("?{rest}")
                        }
                    ),
                );
                let mut parts = vec![
                    format!("{COOKIE}={cookie}"),
                    format!("Path={PAGE_PREFIX}{page}/"),
                    "HttpOnly".into(),
                    "SameSite=Lax".into(),
                    format!("Max-Age={}", DAY_MS / 1000),
                ];
                if secure {
                    parts.push("Secure".into());
                }
                reply.headers.push(("set-cookie", parts.join("; ")));
                return Some(reply);
            }
        }
        let held = asked
            .cookie
            .and_then(|header| cookie_value(header, COOKIE))
            .filter(|held| token_shape(held))?;
        let at = self.cookies.iter().position(|(key, _)| key == held)?;
        if !Self::live(
            Some(&self.cookies[at].1),
            Some(page),
            now,
            DAY_MS,
            owner_page,
        ) {
            return None;
        }
        self.cookies[at].1.used = now;
        let viewer = format!("cookie:{held}");
        Some(self.serve_page(
            files,
            asked.method,
            page,
            tail,
            asked.search,
            asked.origin.as_deref(),
            &viewer,
            now,
        ))
    }
}

/// `/^\/api\/published-pages\/([a-z0-9]{20,63})(\/.*)?$/`: the page id and the rest of the path.
pub fn page_path(path: &str) -> Option<(&str, Option<&str>)> {
    let rest = path.strip_prefix(PAGE_PREFIX)?;
    let (page, tail) = match rest.find('/') {
        Some(slash) => (&rest[..slash], Some(&rest[slash..])),
        None => (rest, None),
    };
    page_id(page).then_some((page, tail))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "abcdefghij0123456789";

    fn fixture() -> (tempfile::TempDir, OwnerFiles) {
        let dir = tempfile::tempdir().unwrap();
        let page = dir.path().join("owner-pages").join(ID);
        std::fs::create_dir_all(page.join("sub dir")).unwrap();
        std::fs::write(
            page.join("index.html"),
            "<!-- c --><!doctype html><p>hi</p>",
        )
        .unwrap();
        std::fs::write(page.join("sub dir/x.js"), "1").unwrap();
        let files = OwnerFiles::new(dir.path());
        (dir, files)
    }

    fn asked<'a>(
        method: &'a str,
        path: &'a str,
        search: &'a str,
        cookie: Option<&'a str>,
    ) -> Asked<'a> {
        Asked {
            method,
            path,
            search,
            origin: Some("http://127.0.0.1:5000".into()),
            cookie,
            fetch_mode: None,
            fetch_dest: None,
            request_origin_header: None,
        }
    }

    fn header<'a>(reply: &'a Reply, name: &str) -> Option<&'a str> {
        reply
            .headers
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.as_str())
    }

    #[test]
    fn the_csp_is_node_s_for_the_same_origin() {
        let cdns = "https://cdnjs.cloudflare.com https://cdn.jsdelivr.net https://unpkg.com";
        assert_eq!(
            csp("http://o"),
            format!(
                "default-src http://o; script-src 'unsafe-inline' 'unsafe-eval' 'wasm-unsafe-eval' {cdns} http://o; \
                 style-src 'unsafe-inline' {cdns} https://fonts.googleapis.com http://o; font-src data: {cdns} https://fonts.gstatic.com http://o; \
                 img-src data: blob: {cdns} http://o; media-src data: blob: http://o; connect-src {cdns} http://o; worker-src blob: http://o; \
                 frame-src 'none'; object-src 'none'; base-uri http://o/api/owner-page-files/; form-action 'none'; manifest-src 'none'; \
                 sandbox allow-scripts allow-forms allow-modals allow-downloads allow-top-navigation-by-user-activation"
            )
        );
    }

    #[test]
    fn the_preamble_goes_and_an_unterminated_comment_swallows_the_rest() {
        assert_eq!(
            strip_preamble("\u{feff} <!-- a --> <!DOCTYPE html><?xml?><p>"),
            "<p>"
        );
        assert_eq!(strip_preamble("<!-- open"), "");
        assert_eq!(strip_preamble("<p><!-- kept -->"), "<p><!-- kept -->");
    }

    #[test]
    fn the_page_is_served_with_a_base_at_the_viewers_token_folder() {
        let (_dir, files) = fixture();
        let mut links = Links::default();
        let reply = links.serve_page(
            &files,
            "GET",
            ID,
            Some("/"),
            "",
            Some("http://127.0.0.1:5000"),
            "loopback",
            1,
        );
        assert_eq!(reply.status, 200);
        let body = String::from_utf8(reply.body.clone()).unwrap();
        let folder = links.folder(ID, "loopback", 2);
        assert_eq!(
            body,
            format!("<!DOCTYPE html><base href=\"{folder}\"><p>hi</p>")
        );
        assert_eq!(
            header(&reply, "content-type"),
            Some("text/html; charset=utf-8")
        );
        assert!(
            header(&reply, "content-security-policy")
                .unwrap()
                .ends_with("allow-top-navigation-by-user-activation")
        );
        let moved = links.serve_page(&files, "GET", ID, None, "?a=1", None, "loopback", 1);
        assert_eq!(
            (moved.status, header(&moved, "location")),
            (308, Some(&*format!("/api/published-pages/{ID}/?a=1")))
        );
        assert_eq!(
            links
                .serve_page(&files, "GET", ID, Some("/../x"), "", None, "v", 1)
                .status,
            400
        );
        assert_eq!(
            links
                .serve_page(&files, "GET", ID, Some("/nope.css"), "", None, "v", 1)
                .status,
            404
        );
        let head = links.serve_page(
            &files,
            "HEAD",
            ID,
            Some("/sub%20dir/x.js"),
            "",
            None,
            "v",
            1,
        );
        assert_eq!(
            (
                head.status,
                head.body.len(),
                header(&head, "content-length")
            ),
            (200, 0, Some("1"))
        );
    }

    #[test]
    fn a_code_opens_the_page_once_and_leaves_a_cookie_for_its_path() {
        let (_dir, files) = fixture();
        let mut links = Links::default();
        let owner = |page: &str| page == ID;
        let url = links.open_url(ID, "loopback", "http://127.0.0.1:5000/", 10);
        let search = &url[url.find('?').unwrap()..];
        let path = format!("{PAGE_PREFIX}{ID}/");
        let spent = links
            .serve(&files, &asked("GET", &path, search, None), &owner, 11)
            .unwrap();
        assert_eq!(spent.status, 303);
        assert_eq!(header(&spent, "location"), Some(&*path));
        let cookie = header(&spent, "set-cookie")
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        assert!(
            links
                .serve(&files, &asked("GET", &path, search, None), &owner, 12)
                .is_none()
        );
        let page = links
            .serve(&files, &asked("GET", &path, "", Some(&cookie)), &owner, 13)
            .unwrap();
        assert_eq!(page.status, 200);
        let other = |_: &str| false;
        assert!(
            links
                .serve(&files, &asked("GET", &path, "", Some(&cookie)), &other, 14)
                .is_none()
        );
    }

    #[test]
    fn a_token_folder_serves_files_reads_back_to_the_sandbox_and_sends_a_page_open_back() {
        let (_dir, files) = fixture();
        let mut links = Links::default();
        let owner = |page: &str| page == ID;
        let folder = links.folder(ID, "loopback", 1);
        let path = format!("{folder}sub%20dir/x.js");
        let mut ask = asked("GET", &path, "", None);
        ask.request_origin_header = Some("null");
        let reply = links.serve(&files, &ask, &owner, 2).unwrap();
        assert_eq!(
            (reply.status, header(&reply, "access-control-allow-origin")),
            (200, Some("null"))
        );
        ask.fetch_mode = Some("navigate");
        ask.fetch_dest = Some("document");
        let moved = links.serve(&files, &ask, &owner, 3).unwrap();
        assert_eq!(
            header(&moved, "location"),
            Some(&*format!("{PAGE_PREFIX}{ID}/sub%20dir/x.js"))
        );
        assert_eq!(
            links
                .serve(&files, &asked("POST", &path, "", None), &owner, 4)
                .unwrap()
                .status,
            405
        );
        assert_eq!(
            links
                .serve(&files, &asked("GET", &path, "", None), &owner, 3 + DAY_MS)
                .unwrap()
                .status,
            404
        );
        let unknown = format!("{FILES_PREFIX}{}/x", "a".repeat(43));
        assert_eq!(
            links
                .serve(&files, &asked("GET", &unknown, "", None), &owner, 5)
                .unwrap()
                .status,
            404
        );
    }

    #[test]
    fn the_page_route_matches_node_s_pattern() {
        assert_eq!(page_path(&format!("{PAGE_PREFIX}{ID}")), Some((ID, None)));
        assert_eq!(
            page_path(&format!("{PAGE_PREFIX}{ID}/a/b")),
            Some((ID, Some("/a/b")))
        );
        assert_eq!(page_path("/api/published-pages/short/"), None);
    }
}
