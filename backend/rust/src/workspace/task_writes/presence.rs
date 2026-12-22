use super::super::FixtureRouter;
use super::error;
use axum::body::to_bytes;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::{Json, Router};
use omb_backend::companion::direct::origin::CompanionPresence;
use serde_json::{Map, Value, json};
use std::io;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

const BODY_LIMIT: usize = 4096;
const BRIEF_FILE: &str = "brief.json";
const PEOPLE_FILE: &str = "person-languages.json";
const PEOPLE_KEY: &str = "this-computer";
const MAX_PEOPLE: usize = 500;
const AWAY_MS: u64 = 3 * 60 * 60 * 1000;
const PERSIST_EVERY_MS: u64 = 60_000;
const SKEW_MS: u64 = 5 * 60_000;

#[derive(Clone)]
pub(super) struct Presence {
    app: FixtureRouter,
    shared: Arc<Mutex<Shared>>,
}

pub(super) fn router(app: FixtureRouter, dir: &Path) -> Router {
    let shared = Arc::new(Mutex::new(Shared::load(dir)));
    Router::new()
        .route("/api/presence/active", any(active))
        .with_state(Presence { app, shared })
}

struct Shared {
    dir: PathBuf,
    brief: Map<String, Value>,
    order: Vec<String>,
    people: Vec<Person>,
    people_dirty: bool,
    persisted_at: Option<u64>,
}

struct Person {
    name: String,
    language: String,
    at: u64,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

fn iana_zone(value: &str) -> bool {
    if value == "UTC" {
        return true;
    }
    let mut segments = value.split('/');
    let Some(first) = segments.next() else {
        return false;
    };
    let mut head = first.chars();
    if !head.next().is_some_and(|next| next.is_ascii_alphabetic()) {
        return false;
    }
    if !head.all(|next| next.is_ascii_alphanumeric() || matches!(next, '_' | '+' | '-')) {
        return false;
    }
    let mut slash = false;
    for segment in segments {
        slash = true;
        if segment.is_empty()
            || !segment
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'+' | b'-'))
        {
            return false;
        }
    }
    slash
}

fn valid_zone(value: &str) -> Option<String> {
    jiff::tz::TimeZone::get(value)
        .ok()
        .map(|_| value.to_owned())
}

fn language_tag(value: &str) -> bool {
    let mut parts = value.split('-');
    let head = parts.next().unwrap_or_default();
    if !(2..=3).contains(&head.len()) || !head.bytes().all(|byte| byte.is_ascii_alphabetic()) {
        return false;
    }
    let mut groups = 0;
    for part in parts {
        groups += 1;
        if groups > 3
            || !(2..=8).contains(&part.len())
            || !part.bytes().all(|byte| byte.is_ascii_alphanumeric())
        {
            return false;
        }
    }
    true
}

fn local_date(at: u64, zone: &str) -> String {
    let stamp = jiff::Timestamp::from_millisecond(at as i64).unwrap_or(jiff::Timestamp::UNIX_EPOCH);
    let zone = jiff::tz::TimeZone::get(zone).unwrap_or(jiff::tz::TimeZone::UTC);
    stamp.to_zoned_datetime(zone).date().to_string()
}

fn as_ms(value: Option<&Value>) -> Option<u64> {
    match value {
        Some(Value::Number(id)) => id.as_u64().or_else(|| {
            id.as_f64()
                .filter(|ms| ms.is_finite() && *ms >= 0.0)
                .map(|ms| ms as u64)
        }),
        _ => None,
    }
}

fn default_brief() -> Map<String, Value> {
    Map::from_iter([
        ("version".to_owned(), json!(1)),
        ("important".to_owned(), json!([])),
        ("dismissed".to_owned(), json!([])),
        ("preps".to_owned(), json!([])),
    ])
}

fn is_version_one(value: Option<&Value>) -> bool {
    value.and_then(Value::as_u64) == Some(1)
}

fn load_brief(dir: &Path) -> Map<String, Value> {
    let Ok(bytes) = std::fs::read(dir.join(BRIEF_FILE)) else {
        return default_brief();
    };
    let Ok(Value::Object(saved)) = serde_json::from_slice::<Value>(&bytes) else {
        return default_brief();
    };
    if !brief_shape_ok(&saved) {
        return default_brief();
    }
    saved
}

fn brief_shape_ok(saved: &Map<String, Value>) -> bool {
    is_version_one(saved.get("version"))
        && ["important", "dismissed", "preps"]
            .iter()
            .all(|key| saved.get(*key).is_some_and(Value::is_array))
        && saved
            .get("timeZone")
            .is_none_or(|zone| zone.as_str().is_some_and(|zone| zone.len() <= 128))
        && saved.get("language").is_none_or(|language| {
            language
                .as_str()
                .is_some_and(|language| language.len() <= 35)
        })
        && saved
            .get("lastActiveAt")
            .is_none_or(|at| as_ms(Some(at)).is_some())
}

fn load_people(dir: &Path) -> Vec<Person> {
    let Ok(bytes) = std::fs::read(dir.join(PEOPLE_FILE)) else {
        return Vec::new();
    };
    let Ok(Value::Object(saved)) = serde_json::from_slice::<Value>(&bytes) else {
        return Vec::new();
    };
    if !is_version_one(saved.get("version")) {
        return Vec::new();
    }
    let Some(Value::Object(people)) = saved.get("people") else {
        return Vec::new();
    };
    let mut loaded = Vec::with_capacity(people.len());
    for (name, entry) in people {
        let Some(language) = entry.get("language").and_then(Value::as_str) else {
            return Vec::new();
        };
        if language.bytes().any(|byte| byte.is_ascii_uppercase()) || !language_tag(language) {
            return Vec::new();
        }
        let Some(at) = as_ms(entry.get("at")) else {
            return Vec::new();
        };
        if name.is_empty() || name.len() > 200 {
            return Vec::new();
        }
        loaded.push(Person {
            name: name.clone(),
            language: language.to_owned(),
            at,
        });
    }
    loaded
}

fn doc_body(pairs: &[(String, String)]) -> String {
    let mut out = String::from("{");
    for (index, (key, fragment)) in pairs.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(&serde_json::to_string(key).expect("document key"));
        out.push(':');
        out.push_str(fragment);
    }
    out.push('}');
    out
}

fn write_bytes(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let mut staged = tempfile::NamedTempFile::new_in(dir)?;
    staged
        .as_file()
        .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    staged.as_file_mut().write_all(bytes)?;
    staged.as_file_mut().write_all(b"\n")?;
    staged.as_file().sync_all()?;
    staged.persist(dir.join(name))?;
    Ok(())
}

impl Shared {
    fn load(dir: &Path) -> Self {
        let brief = load_brief(dir);
        const FIRST: &[&str] = &[
            "version",
            "important",
            "dismissed",
            "preps",
            "lastActiveAt",
            "language",
            "timeZone",
        ];
        let mut order: Vec<String> = FIRST
            .iter()
            .filter(|key| brief.contains_key(**key))
            .map(|key| key.to_string())
            .collect();
        for key in brief.keys() {
            if !order.iter().any(|seen| seen == key) {
                order.push(key.clone());
            }
        }
        Self {
            dir: dir.to_owned(),
            brief,
            order,
            people: load_people(dir),
            people_dirty: false,
            persisted_at: None,
        }
    }

    fn language(&self) -> Option<&str> {
        self.brief.get("language").and_then(Value::as_str)
    }

    fn set_brief(&mut self, key: &str, value: Value) {
        if !self.order.iter().any(|seen| seen == key) {
            self.order.push(key.to_owned());
        }
        self.brief.insert(key.to_owned(), value);
    }

    fn brief_bytes(&self) -> Vec<u8> {
        let mut pairs = Vec::with_capacity(self.brief.len());
        for key in self.order.iter().chain(
            self.brief
                .keys()
                .filter(|key| !self.order.iter().any(|seen| seen == *key)),
        ) {
            if let Some(value) = self.brief.get(key) {
                pairs.push((
                    key.clone(),
                    serde_json::to_string(value).expect("brief value"),
                ));
            }
        }
        doc_body(&pairs).into_bytes()
    }

    fn people_bytes(&self) -> Vec<u8> {
        let mut members = Vec::with_capacity(self.people.len());
        for person in &self.people {
            members.push((
                person.name.clone(),
                format!(
                    "{{\"language\":{},\"at\":{}}}",
                    serde_json::to_string(&person.language).expect("person language"),
                    person.at
                ),
            ));
        }
        let pairs = vec![
            ("version".to_owned(), "1".to_owned()),
            ("people".to_owned(), doc_body(&members)),
        ];
        doc_body(&pairs).into_bytes()
    }

    fn heard(&mut self, language: &str) {
        let at = now_ms();
        if let Some(index) = self
            .people
            .iter()
            .position(|person| person.name == PEOPLE_KEY)
        {
            if self.people[index].language == language {
                self.people[index].at = at;
            } else {
                let mut person = self.people.remove(index);
                person.language = language.to_owned();
                person.at = at;
                self.people.push(person);
                self.people_dirty = true;
            }
        } else {
            self.people.push(Person {
                name: PEOPLE_KEY.to_owned(),
                language: language.to_owned(),
                at,
            });
            self.people_dirty = true;
        }
        while self.people.len() > MAX_PEOPLE {
            self.people.remove(0);
        }
        if self.people_dirty {
            match write_bytes(&self.dir, PEOPLE_FILE, &self.people_bytes()) {
                Ok(()) => self.people_dirty = false,
                Err(cause) => eprintln!("fixture person languages save failed: {cause}"),
            }
        }
    }

    fn arrive(&mut self, zone: Option<String>, language: Option<String>) -> bool {
        let at = now_ms();
        if let Some(zone) = zone
            && self.brief.get("timeZone").and_then(Value::as_str) != Some(zone.as_str())
        {
            self.set_brief("timeZone", json!(zone));
        }
        let relabel = language
            .as_deref()
            .is_some_and(|tag| Some(tag) != self.language());
        if let Some(language) = language {
            self.set_brief("language", json!(language));
        }
        let previous = as_ms(self.brief.get("lastActiveAt"));
        self.set_brief("lastActiveAt", json!(at));
        let skewed = previous.is_some_and(|seen| seen > at.saturating_add(SKEW_MS));
        let returned = previous.is_some_and(|seen| !skewed && at.saturating_sub(seen) >= AWAY_MS);
        let zone = self
            .brief
            .get("timeZone")
            .and_then(Value::as_str)
            .and_then(valid_zone)
            .unwrap_or_else(crate::time_zone::current_time_zone);
        let first_today =
            previous.is_none_or(|seen| !skewed && local_date(seen, &zone) != local_date(at, &zone));
        if relabel
            || returned
            || first_today
            || self.persisted_at.is_none()
            || at.saturating_sub(self.persisted_at.unwrap_or(0)) >= PERSIST_EVERY_MS
        {
            self.persisted_at = match write_bytes(&self.dir, BRIEF_FILE, &self.brief_bytes()) {
                Ok(()) => Some(at),
                Err(cause) => {
                    eprintln!("fixture brief save failed: {cause}");
                    None
                }
            };
        }
        returned
    }
}

async fn active(State(presence): State<Presence>, request: Request) -> Response {
    if request.method() != Method::POST {
        return (
            StatusCode::NOT_FOUND,
            Json(
                json!({ "error": format!("no route: {} /api/presence/active", request.method()) }),
            ),
        )
            .into_response();
    }
    // A paired device counts like the desktop app: the pinned host grants
    // companion loopback full scopes, so ownerOrAdmin holds for both peers.
    if request.extensions().get::<CompanionPresence>().is_none()
        && let Err(refusal) = presence
            .app
            .desktop
            .authorize_fixture_mutation(request.headers())
    {
        return crate::protocol::refusal_response(refusal);
    }
    let bytes = match to_bytes(request.into_body(), BODY_LIMIT).await {
        Ok(bytes) => bytes,
        Err(_) => return error(StatusCode::PAYLOAD_TOO_LARGE, "body too large"),
    };
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        match serde_json::from_slice::<Value>(&bytes) {
            Ok(body) => body,
            Err(_) => return error(StatusCode::BAD_REQUEST, "invalid JSON body"),
        }
    };
    let shared = presence.shared.clone();
    tokio::task::spawn_blocking(move || ping(&shared, &body))
        .await
        .unwrap_or_else(|_| {
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "couldn't record presence",
            )
        })
}

fn ping(shared: &Mutex<Shared>, body: &Value) -> Response {
    let given = body.as_object();
    let time_zone = given
        .and_then(|given| given.get("timeZone"))
        .and_then(Value::as_str)
        .filter(|zone| zone.len() <= 128 && iana_zone(zone))
        .and_then(valid_zone);
    let language = given
        .and_then(|given| given.get("language"))
        .and_then(Value::as_str)
        .filter(|tag| language_tag(tag))
        .map(|tag| tag.to_lowercase());
    let mut shared = shared.lock().expect("presence lock");
    if let Some(language) = &language {
        shared.heard(language);
    }
    let returned = shared.arrive(time_zone, language);
    Json(json!({ "ok": true, "returned": returned })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zone_names_match_the_pinned_route_pattern() {
        // The route pattern bounds shape only: depth and overall length are
        // checked separately, and existence in the zone database after that.
        for zone in [
            "UTC",
            "Asia/Kolkata",
            "America/Argentina/Buenos_Aires",
            "Etc/GMT+5",
            "A/B",
            "Asia/Kolkata/Extra/Deep/Deeper",
            &format!("A/{}", "B".repeat(200)),
        ] {
            assert!(iana_zone(zone), "{zone}");
        }
        for bad in [
            "",
            "Asia",
            "1Asia/Kolkata",
            "Asia//Kolkata",
            "Asia/Kolkata/",
            "/Asia/Kolkata",
            "../etc/passwd",
            "Asia/Kol kata",
            "UTC/",
            "A",
        ] {
            assert!(!iana_zone(bad), "{bad:?}");
        }
    }

    #[test]
    fn language_tags_match_the_pinned_route_pattern() {
        for tag in ["en", "pt-BR", "de-DE", "es", "zh-Hant-HK"] {
            assert!(language_tag(tag), "{tag}");
        }
        for bad in [
            "",
            "e",
            "abcdef",
            "not a tag",
            "en-",
            "-en",
            "en--us",
            "e1",
            "en-u",
            "en-toolongtoolong",
            "en-a-b-c-d",
            "a12-b3456789",
        ] {
            assert!(!language_tag(bad), "{bad:?}");
        }
    }

    #[test]
    fn brief_round_trip_preserves_pinned_shape_and_key_order() {
        let dir = tempfile::tempdir().unwrap();
        let away = now_ms().saturating_sub(4 * 3_600_000);
        std::fs::write(
            dir.path().join(BRIEF_FILE),
            format!(
                "{{\"version\":1,\"important\":[],\"dismissed\":[],\"preps\":[],\"lastActiveAt\":{away}}}\n"
            ),
        )
        .unwrap();
        let brief = load_brief(dir.path());
        assert_eq!(as_ms(brief.get("lastActiveAt")), Some(away));
        for bad in [
            "{\"version\":2}",
            "{\"version\":1}",
            "{\"version\":1,\"important\":[],\"dismissed\":[],\"preps\":[],\"lastActiveAt\":\"yesterday\"}",
            "not json",
        ] {
            std::fs::write(dir.path().join(BRIEF_FILE), bad).unwrap();
            assert_eq!(
                load_brief(dir.path()),
                default_brief(),
                "{bad:?} must reset like the pinned parser"
            );
        }
    }

    #[test]
    fn presence_retries_failed_writes_on_the_next_ping() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = Shared::load(dir.path());
        state.heard("en");
        state.arrive(None, Some("en".to_owned()));
        for name in [BRIEF_FILE, PEOPLE_FILE] {
            let file = dir.path().join(name);
            std::fs::remove_file(&file).unwrap();
            std::fs::create_dir(&file).unwrap();
        }
        state.heard("vi");
        state.arrive(None, Some("vi".to_owned()));
        for name in [BRIEF_FILE, PEOPLE_FILE] {
            std::fs::remove_dir(dir.path().join(name)).unwrap();
        }
        state.heard("vi");
        state.arrive(None, Some("vi".to_owned()));
        let reopened = Shared::load(dir.path());
        assert_eq!(reopened.language(), Some("vi"));
        assert_eq!(
            reopened
                .people
                .first()
                .map(|person| person.language.as_str()),
            Some("vi")
        );
    }

    #[test]
    fn ping_without_language_keeps_the_brief_write_throttle() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = Shared::load(dir.path());
        state.arrive(None, Some("vi".to_owned()));
        let file = dir.path().join(BRIEF_FILE);
        std::fs::remove_file(&file).unwrap();
        state.arrive(None, None);
        assert_eq!(state.language(), Some("vi"));
        assert!(!file.exists());
    }

    #[test]
    fn bundled_zone_database_days_match_known_boundaries() {
        assert_eq!(local_date(0, "UTC"), "1970-01-01");
        assert_eq!(local_date(0, "Asia/Kolkata"), "1970-01-01");
        assert_eq!(local_date(20 * 3_600_000, "Asia/Kolkata"), "1970-01-02");
        assert_eq!(local_date(20 * 3_600_000, "America/New_York"), "1970-01-01");
        assert!(valid_zone("Asia/Kolkata").is_some());
        assert!(valid_zone("Mars/Olympus_Mons").is_none());
    }
}
