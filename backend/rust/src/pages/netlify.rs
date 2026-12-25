//! The sites a bot published to Netlify, found from the records its publish helper leaves in the bot's own folders
//! (skills/publish-to-netlify/site-record.md), and the request that deletes one (pinned Node server/host/netlify-sites.ts).
//!
//! Security: a record is whatever a bot wrote. Whose it is comes from the folder it was found in, never from what it
//! says; it is read only as a small regular file (never through a link); and its addresses are shown only when they are
//! plain https ones, the account page only on Netlify's own host. The token goes only to Netlify, or to a stand-in on
//! 127.0.0.1, and never into an answer, an error or a log.
use super::{js_length, js_space_or_control};
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use url::Url;

pub const SITE_FILE: &str = ".netlify-site.json";
pub const TOKEN_LABEL: &str = "Netlify personal access token";
pub const API: &str = "https://api.netlify.com/api/v1";
const ADMIN_HOST: &str = "app.netlify.com";
pub const DEPTH: usize = 4;
pub const FOLDERS: usize = 400;
pub const SITES: usize = 50;
pub const RECORD_BYTES: u64 = 16_384;
const SKIPPED: [&str; 1] = ["node_modules"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Public,
    NetlifyTeam,
    Unknown,
}

impl Access {
    pub fn word(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::NetlifyTeam => "netlify-team",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Site {
    pub site_id: String,
    pub file: PathBuf,
    pub title: String,
    pub url: String,
    pub manage_url: Option<String>,
    /// Milliseconds, fractional when it came from the record's modification time, as Node's `mtimeMs`.
    pub published_at: f64,
    pub access: Access,
    /// An app on the plan's included hosting: whose it is and where it answers come from the relay, never the record.
    pub included: bool,
}

/// `netlifyApiBase`: must match skills/publish-to-netlify/deploy.mjs `apiBase`; only a stand-in on 127.0.0.1 may replace
/// Netlify's address, so a token can never be pointed at another host.
pub fn api_base(override_value: Option<&str>) -> String {
    let Some(value) = override_value else {
        return API.into();
    };
    let Some(rest) = value.strip_prefix("http://127.0.0.1:") else {
        return API.into();
    };
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let path = &rest[digits..];
    let path_ok = path.is_empty()
        || (path.starts_with('/')
            && path[1..]
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_/.-".contains(&byte)));
    if (1..=5).contains(&digits) && path_ok {
        value.strip_suffix('/').unwrap_or(value).to_owned()
    } else {
        API.into()
    }
}

pub fn api_base_from_env() -> String {
    api_base(std::env::var("OMB_NETLIFY_API_URL").ok().as_deref())
}

/// The stand-in's origin while one replaces Netlify, else None.
fn stand_in_origin(base: &str) -> Option<String> {
    if base == API {
        return None;
    }
    Url::parse(base)
        .ok()
        .map(|url| url.origin().ascii_serialization())
}

fn web_address(value: Option<&str>, stand_in: Option<&str>, host: Option<&str>) -> Option<String> {
    let value = value.filter(|value| !value.is_empty())?;
    let url = Url::parse(value).ok()?;
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    if stand_in.is_some_and(|origin| url.origin().ascii_serialization() == origin) {
        return Some(url.into());
    }
    (url.scheme() == "https" && host.is_none_or(|host| url.host_str() == Some(host)))
        .then(|| url.into())
}

/// `oneLine`: controls and runs of white space become one space, and the ends are trimmed.
fn one_line(value: Option<&str>) -> String {
    let mut out = String::new();
    let mut gap = false;
    for c in value.unwrap_or("").chars() {
        if js_space_or_control(c) {
            gap = true;
        } else {
            if gap && !out.is_empty() {
                out.push(' ');
            }
            gap = false;
            out.push(c);
        }
    }
    out
}

/// `Date.parse` for the forms a record writes: an ISO 8601 instant, a date alone (UTC midnight), or a date and time
/// with no offset (this computer's local time). Other forms Node's parser also takes read as no time here.
pub fn parse_time(value: Option<&str>) -> Option<f64> {
    let value = value?.trim();
    if let Ok(at) = value.parse::<jiff::Timestamp>() {
        return Some(at.as_millisecond() as f64);
    }
    if let Ok(date) = value.parse::<jiff::civil::Date>()
        && value.len() == 10
    {
        return date
            .to_zoned_datetime(jiff::tz::TimeZone::UTC)
            .ok()
            .map(|at| at.timestamp().as_millisecond() as f64);
    }
    let local = value.parse::<jiff::civil::DateTime>().ok()?;
    local
        .to_zoned_datetime(jiff::tz::TimeZone::system())
        .ok()
        .map(|at| at.timestamp().as_millisecond() as f64)
}

/// `text(max)`: a string of at most `max` UTF-16 units, else absent.
fn text(record: &Value, key: &str, max: usize) -> Option<String> {
    record[key]
        .as_str()
        .filter(|value| js_length(value) <= max)
        .map(str::to_owned)
}

fn site_id_ok(value: &str) -> bool {
    (1..=80).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// `parseSiteRecord`. `base` is the Netlify address in use (`api_base`).
pub fn parse_record(raw: &[u8], file: &Path, modified_at: f64, base: &str) -> Option<Site> {
    let raw = String::from_utf8_lossy(raw);
    let record: Value = crate::json_input::from_str(&raw).ok()?;
    if !record.is_object() {
        return None;
    }
    let site_id = record["siteId"]
        .as_str()
        .filter(|id| site_id_ok(id))?
        .to_owned();
    let raw_url = record["url"]
        .as_str()
        .filter(|url| js_length(url) <= 2_000)?;
    let stand_in = stand_in_origin(base);
    let included = text(&record, "hosting", 20).as_deref() == Some("included");
    let url = match web_address(Some(raw_url), stand_in.as_deref(), None) {
        Some(url) => url,
        None if included => String::new(),
        None => return None,
    };
    let manage_url = if included {
        None
    } else {
        web_address(
            text(&record, "adminUrl", 2_000).as_deref(),
            stand_in.as_deref(),
            Some(ADMIN_HOST),
        )
    };
    let host = || {
        Url::parse(&url)
            .ok()
            .map_or_else(String::new, |url| match (url.host_str(), url.port()) {
                (Some(host), Some(port)) => format!("{host}:{port}"),
                (Some(host), None) => host.to_owned(),
                _ => String::new(),
            })
    };
    let title = [
        one_line(text(&record, "title", 200).as_deref()),
        one_line(text(&record, "name", 200).as_deref()),
    ]
    .into_iter()
    .find(|title| !title.is_empty())
    .unwrap_or_else(|| {
        if url.is_empty() {
            String::new()
        } else {
            host()
        }
    });
    let published_at = parse_time(text(&record, "publishedAt", 40).as_deref())
        .or_else(|| parse_time(text(&record, "createdAt", 40).as_deref()))
        .unwrap_or(modified_at);
    let access = match text(&record, "access", 20).as_deref() {
        Some("public") => Access::Public,
        Some("private") => Access::NetlifyTeam,
        _ => Access::Unknown,
    };
    Some(Site {
        site_id,
        file: file.to_path_buf(),
        title,
        url,
        manage_url,
        published_at,
        access,
        included,
    })
}

/// `within`: the folder is the root or inside it, by path alone.
pub fn within(folder: &Path, root: &Path) -> bool {
    folder.starts_with(root)
}

/// `resolve`: absolute, with `.` and `..` taken out by text; links are not followed.
pub fn resolve(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    let mut out = PathBuf::from("/");
    for part in joined.components() {
        match part {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::Normal(name) => out.push(name),
            _ => {}
        }
    }
    out
}

fn modified_ms(metadata: &std::fs::Metadata) -> f64 {
    metadata
        .modified()
        .ok()
        .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0.0, |since| {
            since.as_secs() as f64 * 1e3 + f64::from(since.subsec_nanos()) / 1e6
        })
}

/// `readSite`: a regular file of at most `RECORD_BYTES`, looked at without following a link.
pub fn read_site(file: &Path, base: &str) -> Option<Site> {
    let metadata = std::fs::symlink_metadata(file).ok()?;
    if !metadata.is_file() || metadata.len() > RECORD_BYTES {
        return None;
    }
    let bytes = std::fs::read(file).ok()?;
    parse_record(&bytes, file, modified_ms(&metadata), base)
}

/// `findNetlifySites`: the records under these folders, at most `DEPTH` deep and `FOLDERS` wide, no hidden folders,
/// nothing through a link. A folder that holds the person's whole home, or more, is not searched.
pub fn find_sites(roots: &[PathBuf], home: Option<&Path>, base: &str) -> Vec<Site> {
    let home = home.map(resolve);
    let mut unique: Vec<PathBuf> = Vec::new();
    for root in roots.iter().map(|root| resolve(root)) {
        if !unique.contains(&root) {
            unique.push(root);
        }
    }
    let mut queue: std::collections::VecDeque<(PathBuf, usize)> = unique
        .into_iter()
        .filter(|root| !home.as_deref().is_some_and(|home| within(home, root)))
        .map(|root| (root, 0))
        .collect();
    let mut sites: Vec<Site> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut folders = 0;
    while folders < FOLDERS && sites.len() < SITES {
        let Some((folder, depth)) = queue.pop_front() else {
            break;
        };
        if !seen.insert(folder.clone()) {
            continue;
        }
        folders += 1;
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name == SITE_FILE && kind.is_file() {
                if let Some(site) = read_site(&entry.path(), base)
                    && (site.included
                        || !sites
                            .iter()
                            .any(|other| !other.included && other.site_id == site.site_id))
                {
                    sites.push(site);
                }
            } else if kind.is_dir()
                && depth < DEPTH
                && !name.starts_with('.')
                && !SKIPPED.contains(&name.as_ref())
            {
                queue.push_back((entry.path(), depth + 1));
            }
        }
    }
    sites.truncate(SITES);
    sites
}

/// What a Delete on Netlify came to (`NetlifyDelete`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Deleted {
    Done,
    TokenRefused,
    Failed,
}

/// The status Netlify answered a `DELETE /sites/<id>` with, read: a site it no longer has counts as deleted.
pub fn deleted(status: u16) -> Deleted {
    match status {
        200..=299 | 404 => Deleted::Done,
        401 | 403 => Deleted::TokenRefused,
        _ => Deleted::Failed,
    }
}

/// The address of the site's `DELETE`.
pub fn delete_url(base: &str, site_id: &str) -> String {
    format!("{base}/sites/{}", super::encode_component(site_id))
}

/// `forgetSiteRecord`: removes a deleted site's record, when it still names that site and is inside one of the folders,
/// so the next publish from the project makes a new one.
pub fn forget_record(site: &Site, roots: &[PathBuf], base: &str) -> bool {
    let file = resolve(&site.file);
    let Some(folder) = file.parent() else {
        return false;
    };
    if !roots.iter().any(|root| within(folder, &resolve(root))) {
        return false;
    }
    if read_site(&site.file, base).is_none_or(|current| current.site_id != site.site_id) {
        return false;
    }
    std::fs::remove_file(&site.file).is_ok()
}

/// `isNetlifySiteUrl` (shared/published-apps.ts): a site's own address, https://<name>.netlify.app with only a path.
pub fn is_site_url(value: &str) -> bool {
    let Ok(url) = Url::parse(value) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    let Some(name) = host
        .to_ascii_lowercase()
        .strip_suffix(".netlify.app")
        .map(str::to_owned)
    else {
        return false;
    };
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && (1..=63).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && !name.starts_with('-')
        && !name.ends_with('-')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Option<Site> {
        parse_record(
            text.as_bytes(),
            Path::new("/w/.netlify-site.json"),
            1_000.5,
            API,
        )
    }

    #[test]
    fn only_a_stand_in_on_127_0_0_1_replaces_netlify() {
        assert_eq!(api_base(None), API);
        assert_eq!(
            api_base(Some("http://127.0.0.1:4000/api/v1/")),
            "http://127.0.0.1:4000/api/v1"
        );
        assert_eq!(
            api_base(Some("http://127.0.0.1:4000")),
            "http://127.0.0.1:4000"
        );
        for refused in [
            "http://localhost:4000/api/v1",
            "https://127.0.0.1:4000/api/v1",
            "http://127.0.0.1:123456",
            "http://127.0.0.1:4000/a?b",
            "http://127.0.0.1:4000@evil.example/",
            "http://127.0.0.1:/x",
        ] {
            assert_eq!(api_base(Some(refused)), API, "{refused}");
        }
    }

    #[test]
    fn a_record_shows_only_https_addresses_and_the_account_page_only_on_netlifys_host() {
        let site = parse(r#"{"siteId":"s-1","url":"https://a.netlify.app","adminUrl":"https://evil.example/x","title":" My\n\tsite "}"#).unwrap();
        assert_eq!(site.url, "https://a.netlify.app/");
        assert_eq!(site.manage_url, None);
        assert_eq!(site.title, "My site");
        assert_eq!(site.published_at, 1_000.5);
        assert_eq!(site.access, Access::Unknown);
        let site = parse(r#"{"siteId":"s","url":"https://a.netlify.app/x","adminUrl":"https://app.netlify.com/sites/a","access":"private","publishedAt":"2026-01-02T03:04:05.006Z"}"#).unwrap();
        assert_eq!(
            site.manage_url.as_deref(),
            Some("https://app.netlify.com/sites/a")
        );
        assert_eq!(site.access, Access::NetlifyTeam);
        assert_eq!(site.published_at, 1_767_323_045_006.0);
        assert_eq!(site.title, "a.netlify.app");
        assert!(parse(r#"{"siteId":"s","url":"http://a.netlify.app"}"#).is_none());
        assert!(parse(r#"{"siteId":"s","url":"https://u:p@a.netlify.app"}"#).is_none());
        assert!(parse(r#"{"siteId":"s/1","url":"https://a.netlify.app"}"#).is_none());
        assert!(parse(r#"{"url":"https://a.netlify.app"}"#).is_none());
        assert!(parse("[]").is_none());
    }

    #[test]
    fn an_included_app_needs_no_address_and_has_no_account_page() {
        let site = parse(r#"{"siteId":"key","url":"","hosting":"included","adminUrl":"https://app.netlify.com/x"}"#).unwrap();
        assert!(site.included);
        assert_eq!(site.url, "");
        assert_eq!(site.manage_url, None);
        assert_eq!(site.title, "");
    }

    #[test]
    fn a_text_field_too_long_or_not_text_is_dropped_but_keeps_the_record() {
        let long = "x".repeat(201);
        let site = parse(&format!(
            r#"{{"siteId":"s","url":"https://a.netlify.app","title":"{long}","name":7}}"#
        ))
        .unwrap();
        assert_eq!(site.title, "a.netlify.app");
    }

    #[test]
    fn a_stand_in_address_is_shown_while_it_replaces_netlify() {
        let base = "http://127.0.0.1:4000/api/v1";
        let site = parse_record(
            br#"{"siteId":"s","url":"http://127.0.0.1:4000/live/s/","adminUrl":"http://127.0.0.1:4000/admin"}"#,
            Path::new("/f"),
            0.0,
            base,
        )
        .unwrap();
        assert_eq!(site.url, "http://127.0.0.1:4000/live/s/");
        assert_eq!(
            site.manage_url.as_deref(),
            Some("http://127.0.0.1:4000/admin")
        );
        assert_eq!(site.title, "127.0.0.1:4000");
    }

    #[test]
    fn netlifys_answer_to_a_delete_is_read_as_node_reads_it() {
        assert_eq!(deleted(204), Deleted::Done);
        assert_eq!(deleted(404), Deleted::Done);
        assert_eq!(deleted(401), Deleted::TokenRefused);
        assert_eq!(deleted(403), Deleted::TokenRefused);
        assert_eq!(deleted(500), Deleted::Failed);
        assert_eq!(
            delete_url(API, "a b"),
            "https://api.netlify.com/api/v1/sites/a%20b"
        );
    }

    #[test]
    fn the_scan_skips_hidden_folders_links_the_home_and_a_second_record_of_one_site() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("w");
        let record = r#"{"siteId":"s","url":"https://a.netlify.app"}"#;
        for folder in ["a", "b", ".hidden", "node_modules/x"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
            std::fs::write(root.join(folder).join(SITE_FILE), record).unwrap();
        }
        std::fs::create_dir_all(root.join("c")).unwrap();
        std::os::unix::fs::symlink(
            root.join("a").join(SITE_FILE),
            root.join("c").join(SITE_FILE),
        )
        .unwrap();
        let sites = find_sites(std::slice::from_ref(&root), None, API);
        assert_eq!(sites.len(), 1);
        assert!(find_sites(std::slice::from_ref(&root), Some(&root.join("a")), API).is_empty());
    }

    #[test]
    fn a_record_is_forgotten_only_inside_the_folders_and_while_it_names_the_site() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(SITE_FILE);
        std::fs::write(&file, r#"{"siteId":"s","url":"https://a.netlify.app"}"#).unwrap();
        let site = read_site(&file, API).unwrap();
        assert!(!forget_record(&site, &[PathBuf::from("/elsewhere")], API));
        let other = Site {
            site_id: "t".into(),
            ..site.clone()
        };
        assert!(!forget_record(&other, &[dir.path().to_path_buf()], API));
        assert!(forget_record(&site, &[dir.path().to_path_buf()], API));
        assert!(!file.exists());
    }

    #[test]
    fn a_netlify_site_url_is_https_on_one_netlify_app_name() {
        assert!(is_site_url("https://my-site.netlify.app/x"));
        assert!(!is_site_url("https://a.b.netlify.app"));
        assert!(!is_site_url("https://-a.netlify.app"));
        assert!(!is_site_url("https://a.netlify.app:444"));
        assert!(!is_site_url("http://a.netlify.app"));
    }

    #[test]
    fn dates_read_as_node_reads_the_forms_a_record_writes() {
        assert_eq!(parse_time(Some("2026-01-02")), Some(1_767_312_000_000.0));
        assert_eq!(
            parse_time(Some("2026-01-02T00:00:00+01:00")),
            Some(1_767_308_400_000.0)
        );
        assert_eq!(parse_time(Some("soon")), None);
    }
}
