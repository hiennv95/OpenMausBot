use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::fs::Permissions;
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tempfile::NamedTempFile;
use tokio::sync::{broadcast, watch};

pub const FILE: &str = "phones.json";
pub const MAX_PHONES: usize = 20;
pub const MAX_BLOCKED: usize = 200;
const MAX_SAVED: usize = 200;
const MAX_KEY: usize = 300;
pub const ONLINE_MS: u64 = 60_000;
const SEEN_WRITE_MS: u64 = 60_000;
pub const POLL_MS: u64 = 20_000;
pub const REMOVED_TEXT: &str =
    "This phone was removed on the computer. Pair it again to use its apps.";
pub const EXPIRED_JOB_TEXT: &str = "This job expired; it will not be replayed.";
const CAPABILITIES: [&str; 6] = [
    "calendar",
    "reminders",
    "contacts",
    "location",
    "home",
    "messages",
];
const PLATFORMS: [&str; 2] = ["ios", "android"];

fn js_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn text_within(value: Option<&Value>, min: usize, max: usize) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .filter(|text| (min..=max).contains(&js_len(text)))
}

fn key_ok(key: &str) -> bool {
    (1..=MAX_KEY).contains(&js_len(key))
}

/// A phone's registration as pinned Node's `phoneRegistration` reads it: fields it does not know are stripped, an app
/// it does not know is dropped, anything else wrong refuses the whole registration.
pub fn registration(value: &Value) -> Option<Map<String, Value>> {
    let input = value.as_object()?;
    let install_id = input
        .get("installId")
        .and_then(Value::as_str)
        .filter(|id| {
            (8..=64).contains(&id.len())
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
        })?;
    let name = text_within(input.get("name"), 1, 120)?;
    let platform = input
        .get("platform")
        .and_then(Value::as_str)
        .filter(|platform| PLATFORMS.contains(platform))?;
    let app_version = text_within(input.get("appVersion"), 0, 40)?;
    let time_zone = text_within(input.get("timeZone"), 0, 64)?;
    let mut capabilities = Map::new();
    for (capability, grant) in input.get("capabilities")?.as_object()? {
        if CAPABILITIES.contains(&capability.as_str()) {
            let grant = text_within(Some(grant), 1, 32)?;
            capabilities.insert(capability.clone(), Value::String(grant.to_owned()));
        }
    }
    let mut out = Map::new();
    out.insert("installId".into(), install_id.into());
    out.insert("name".into(), name.into());
    out.insert("platform".into(), platform.into());
    out.insert("appVersion".into(), app_version.into());
    out.insert("timeZone".into(), time_zone.into());
    out.insert("capabilities".into(), Value::Object(capabilities));
    Some(out)
}

/// Whether a phone's answer to a job has the shape pinned Node's `phoneJobOutcome` accepts.
pub fn job_outcome(value: &Value) -> bool {
    let Some(outcome) = value.as_object() else {
        return false;
    };
    match outcome.get("ok") {
        Some(Value::Bool(true)) => outcome.contains_key("result"),
        Some(Value::Bool(false)) => outcome
            .get("error")
            .and_then(Value::as_str)
            .is_some_and(|error| js_len(error) <= 2000),
        _ => false,
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Phone {
    key: String,
    owner: String,
    registration: Map<String, Value>,
    registered_at: u64,
    seen: u64,
    last_used_at: Option<u64>,
}

impl Phone {
    fn to_json(&self) -> Value {
        json!({
            "key": self.key,
            "owner": self.owner,
            "registration": self.registration,
            "registeredAt": self.registered_at,
            "seen": self.seen,
            "lastUsedAt": self.last_used_at,
        })
    }

    fn parse(value: &Value) -> Option<Self> {
        let record = value.as_object()?;
        const FIELDS: [&str; 6] = [
            "key",
            "owner",
            "registration",
            "registeredAt",
            "seen",
            "lastUsedAt",
        ];
        if record.keys().any(|field| !FIELDS.contains(&field.as_str())) {
            return None;
        }
        let key = text_within(record.get("key"), 1, MAX_KEY)?;
        let owner = text_within(record.get("owner"), 1, MAX_KEY)?;
        let last_used_at = match record.get("lastUsedAt")? {
            Value::Null => None,
            at => Some(at.as_u64()?),
        };
        Some(Self {
            key: key.to_owned(),
            owner: owner.to_owned(),
            registration: registration(record.get("registration")?)?,
            registered_at: record.get("registeredAt")?.as_u64()?,
            seen: record.get("seen")?.as_u64()?,
            last_used_at,
        })
    }
}

fn parse_file(bytes: &[u8]) -> Option<(Vec<Phone>, Vec<String>)> {
    let file: Value = serde_json::from_slice(bytes).ok()?;
    if file.get("version").and_then(Value::as_f64) != Some(1.0) {
        return None;
    }
    let saved = file.get("phones")?.as_array()?;
    if saved.len() > MAX_SAVED {
        return None;
    }
    let mut phones = Vec::new();
    for phone in saved {
        put(&mut phones, Phone::parse(phone)?);
    }
    let mut blocked: Vec<String> = Vec::new();
    if let Some(keys) = file.get("blocked") {
        let keys = keys.as_array()?;
        if keys.len() > MAX_BLOCKED {
            return None;
        }
        for key in keys {
            let key = text_within(Some(key), 1, MAX_KEY)?;
            if !blocked.iter().any(|known| known == key) {
                blocked.push(key.to_owned());
            }
        }
    }
    Some((phones, blocked))
}

/// Replaces the record under the same key where it stands, else appends it, as a JavaScript `Map` keeps order.
fn put(phones: &mut Vec<Phone>, phone: Phone) {
    match phones.iter_mut().find(|known| known.key == phone.key) {
        Some(known) => *known = phone,
        None => phones.push(phone),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    Removed,
    Full,
}

impl Refusal {
    pub fn status(self) -> u16 {
        match self {
            Self::Removed => 403,
            Self::Full => 409,
        }
    }

    pub fn text(self) -> &'static str {
        match self {
            Self::Removed => REMOVED_TEXT,
            Self::Full => "Too many phones",
        }
    }
}

/// The paired phones that offer their apps here, saved in `phones.json` in the bytes pinned Node writes.
pub struct Registry {
    file: PathBuf,
    phones: Vec<Phone>,
    written: HashMap<String, u64>,
    removal_pending: bool,
    removed: Vec<String>,
}

impl Registry {
    /// The saved phones, and whether the saved record could be read.
    pub fn open(file: PathBuf) -> (Self, bool) {
        let (phones, removed, readable) = match std::fs::read(&file) {
            Ok(bytes) => match parse_file(&bytes) {
                Some((phones, removed)) => (phones, removed, true),
                None => (Vec::new(), Vec::new(), false),
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => (Vec::new(), Vec::new(), true),
            Err(_) => (Vec::new(), Vec::new(), false),
        };
        (
            Self {
                file,
                phones,
                written: HashMap::new(),
                removal_pending: false,
                removed,
            },
            readable,
        )
    }

    fn save(&mut self) -> io::Result<()> {
        let file = json!({
            "version": 1,
            "phones": self.phones.iter().map(Phone::to_json).collect::<Vec<_>>(),
            "blocked": self.removed,
        });
        let directory = self.file.parent().unwrap_or(Path::new("."));
        let mut staged = NamedTempFile::new_in(directory)?;
        staged
            .as_file()
            .set_permissions(Permissions::from_mode(0o600))?;
        staged.write_all(format!("{file}\n").as_bytes())?;
        staged.as_file().sync_all()?;
        staged.persist(&self.file).map_err(|taken| taken.error)?;
        self.removal_pending = false;
        Ok(())
    }

    fn save_or_warn(&mut self) {
        if let Err(error) = self.save() {
            eprintln!(
                "phones: could not save the record of paired phones: {}",
                error.kind()
            );
        }
    }

    /// Same key: update. Same owner and install under another key: that record is replaced, keeping its history. A
    /// key the computer removed is refused.
    pub fn register(
        &mut self,
        key: &str,
        owner: &str,
        registration: Map<String, Value>,
        now: u64,
    ) -> Result<(), Refusal> {
        if self.removed.iter().any(|removed| removed == key) {
            return Err(Refusal::Removed);
        }
        let install = registration.get("installId");
        let twin = self.phones.iter().position(|phone| {
            phone.key != key
                && phone.owner == owner
                && phone.registration.get("installId") == install
        });
        let previous = self
            .phones
            .iter()
            .find(|phone| phone.key == key)
            .or_else(|| twin.map(|index| &self.phones[index]))
            .map(|phone| (phone.registered_at, phone.last_used_at));
        if previous.is_none() && self.phones.len() >= MAX_PHONES {
            return Err(Refusal::Full);
        }
        if let Some(index) = twin {
            let gone = self.phones.remove(index);
            self.written.remove(&gone.key);
        }
        put(
            &mut self.phones,
            Phone {
                key: key.to_owned(),
                owner: owner.to_owned(),
                registration,
                registered_at: previous.map_or(now, |(at, _)| at),
                seen: now,
                last_used_at: previous.and_then(|(_, at)| at),
            },
        );
        self.written.insert(key.to_owned(), now);
        self.save_or_warn();
        Ok(())
    }

    pub fn contains(&self, key: &str) -> bool {
        self.phones.iter().any(|phone| phone.key == key)
    }

    pub fn seen(&mut self, key: &str, now: u64) {
        let Some(phone) = self.phones.iter_mut().find(|phone| phone.key == key) else {
            return;
        };
        phone.seen = now;
        if now.saturating_sub(self.written.get(key).copied().unwrap_or(0)) < SEEN_WRITE_MS {
            return;
        }
        self.written.insert(key.to_owned(), now);
        self.save_or_warn();
    }

    /// `block`: removed on the computer, so the key stays refused until the phone pairs again. A save that fails is
    /// retried by the next removal.
    pub fn remove(&mut self, key: &str, block: bool) -> io::Result<bool> {
        let removed = match self.phones.iter().position(|phone| phone.key == key) {
            Some(index) => {
                self.phones.remove(index);
                self.written.remove(key);
                true
            }
            None => false,
        };
        let blocking = block && !self.removed.iter().any(|known| known == key) && key_ok(key);
        if blocking {
            self.removed.push(key.to_owned());
            let over = self.removed.len().saturating_sub(MAX_BLOCKED);
            self.removed.drain(..over);
        }
        if removed || blocking {
            self.removal_pending = true;
        }
        if self.removal_pending {
            self.save()?;
        }
        Ok(removed)
    }

    /// What the owner's UI and the phone itself see, newest seen first; no owner lists every phone.
    pub fn list(&self, owner: Option<&str>, now: u64, busy: impl Fn(&str) -> bool) -> Vec<Value> {
        let mut phones: Vec<&Phone> = self
            .phones
            .iter()
            .filter(|phone| owner.is_none_or(|owner| phone.owner == owner))
            .collect();
        phones.sort_by_key(|phone| std::cmp::Reverse(phone.seen));
        phones
            .into_iter()
            .map(|phone| {
                json!({
                    "key": phone.key,
                    "registration": phone.registration,
                    "registeredAt": phone.registered_at,
                    "seen": phone.seen,
                    "lastUsedAt": phone.last_used_at,
                    "online": now.saturating_sub(phone.seen) < ONLINE_MS,
                    "busy": busy(&phone.key),
                })
            })
            .collect()
    }
}

struct Poller {
    polls: u64,
    wake: watch::Sender<u64>,
}

/// The rendezvous a phone long-polls for jobs: the newest poll from a phone wins, and removing the phone or stopping
/// the server answers its open poll at once.
#[derive(Default)]
pub struct Jobs {
    phones: Mutex<HashMap<String, Poller>>,
    closed: AtomicBool,
}

struct PollDone<'a> {
    jobs: &'a Jobs,
    key: &'a str,
    mine: u64,
}

impl Drop for PollDone<'_> {
    fn drop(&mut self) {
        let mut phones = self.jobs.lock();
        if phones
            .get(self.key)
            .is_some_and(|poller| poller.polls == self.mine)
        {
            phones.remove(self.key);
        }
    }
}

impl Jobs {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Poller>> {
        self.phones.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Known open risk: no job is ever queued for a phone here, since a bot's phone tool needs dispatch; the poll
    /// only waits, up to `POLL_MS`.
    pub async fn poll(&self, key: &str) {
        if self.closed.load(Ordering::SeqCst) {
            return;
        }
        let (mine, mut woken) = {
            let mut phones = self.lock();
            let poller = phones.entry(key.to_owned()).or_insert_with(|| Poller {
                polls: 0,
                wake: watch::channel(0).0,
            });
            poller.polls += 1;
            poller.wake.send_modify(|wakes| *wakes += 1);
            (poller.polls, poller.wake.subscribe())
        };
        let _done = PollDone {
            jobs: self,
            key,
            mine,
        };
        if self.closed.load(Ordering::SeqCst) {
            return;
        }
        let _ = tokio::time::timeout(Duration::from_millis(POLL_MS), woken.changed()).await;
    }

    /// The phone's access changed: its open poll answers now.
    pub fn drop_phone(&self, key: &str) {
        if let Some(poller) = self.lock().get(key) {
            poller.wake.send_modify(|wakes| *wakes += 1);
        }
    }

    /// The server is stopping: every open poll answers now and later ones at once.
    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        for poller in self.lock().values() {
            poller.wake.send_modify(|wakes| *wakes += 1);
        }
    }
}

pub struct Phones {
    registry: Mutex<Registry>,
    jobs: Jobs,
}

impl Phones {
    /// The phones saved in `directory`, and whether their record could be read.
    pub fn open(directory: &Path) -> (Arc<Self>, bool) {
        let (registry, readable) = Registry::open(directory.join(FILE));
        (
            Arc::new(Self {
                registry: Mutex::new(registry),
                jobs: Jobs::default(),
            }),
            readable,
        )
    }

    pub fn registry(&self) -> MutexGuard<'_, Registry> {
        self.registry.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn jobs(&self) -> &Jobs {
        &self.jobs
    }

    /// Removes the phone and answers its open poll, even when the removal could not be saved.
    pub fn remove(&self, key: &str, block: bool) -> io::Result<bool> {
        let removed = self.registry().remove(key, block);
        self.jobs.drop_phone(key);
        removed
    }

    /// A session that ended takes its phone with it; a Companion device keeps its registration, as in pinned Node.
    pub async fn forget_gone(self: Arc<Self>, mut gone: broadcast::Receiver<String>) {
        loop {
            match gone.recv().await {
                Ok(key) if key.starts_with("session:") => {
                    if let Err(error) = self.remove(&key, false) {
                        eprintln!("phones: could not forget a phone: {}", error.kind());
                    }
                }
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NODE: &str = r#"{"version":1,"phones":[{"key":"session:a","owner":"owner","registration":{"installId":"install-1","name":"Phone \"A\" é","platform":"ios","appVersion":"1.2","timeZone":"Europe/Berlin","capabilities":{"calendar":"full","messages":"send"}},"registeredAt":1000,"seen":1000,"lastUsedAt":null},{"key":"companion:dev","owner":"owner","registration":{"installId":"install-2","name":"B","platform":"android","appVersion":"","timeZone":"","capabilities":{}},"registeredAt":2000,"seen":2000,"lastUsedAt":null}],"blocked":["session:gone"]}
"#;

    fn phone(install: &str) -> Map<String, Value> {
        registration(&json!({
            "installId": install, "name": "P", "platform": "ios", "appVersion": "1", "timeZone": "UTC",
            "capabilities": { "calendar": "full" },
        }))
        .unwrap()
    }

    fn fresh() -> (tempfile::TempDir, Registry) {
        let dir = tempfile::tempdir().unwrap();
        let (registry, readable) = Registry::open(dir.path().join(FILE));
        assert!(readable);
        (dir, registry)
    }

    #[test]
    fn writes_and_reads_the_bytes_pinned_node_writes() {
        let (dir, mut registry) = fresh();
        let first = registration(&json!({
            "installId": "install-1", "name": "Phone \"A\" é", "platform": "ios", "appVersion": "1.2",
            "timeZone": "Europe/Berlin", "capabilities": { "calendar": "full", "messages": "send" },
        }))
        .unwrap();
        let second = registration(&json!({
            "installId": "install-2", "name": "B", "platform": "android", "appVersion": "", "timeZone": "",
            "capabilities": {},
        }))
        .unwrap();
        registry
            .register("session:a", "owner", first, 1000)
            .unwrap();
        registry
            .register("companion:dev", "owner", second, 2000)
            .unwrap();
        registry.remove("session:gone", true).unwrap();
        let file = dir.path().join(FILE);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), NODE);
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let other = tempfile::tempdir().unwrap();
        let saved = other.path().join(FILE);
        std::fs::write(&saved, NODE).unwrap();
        let (mut loaded, readable) = Registry::open(saved.clone());
        assert!(readable);
        assert_eq!(
            loaded.list(None, 2000, |_| false),
            registry.list(None, 2000, |_| false)
        );
        assert_eq!(
            loaded.register("session:gone", "owner", phone("install-3"), 3000),
            Err(Refusal::Removed)
        );
        let second = registration(&json!({
            "installId": "install-2", "name": "B", "platform": "android", "appVersion": "", "timeZone": "",
            "capabilities": {},
        }))
        .unwrap();
        loaded
            .register("companion:dev", "owner", second, 2000)
            .unwrap();
        assert_eq!(std::fs::read_to_string(&saved).unwrap(), NODE);
    }

    #[test]
    fn reads_a_registration_as_pinned_node_does() {
        let read = registration(&json!({
            "capabilities": { "messages": "send", "bogus": "x", "calendar": "full" }, "timeZone": "UTC", "extra": 1,
            "appVersion": "1", "platform": "ios", "name": "P", "installId": "abcdefgh",
        }))
        .unwrap();
        assert_eq!(
            serde_json::to_string(&read).unwrap(),
            r#"{"installId":"abcdefgh","name":"P","platform":"ios","appVersion":"1","timeZone":"UTC","capabilities":{"messages":"send","calendar":"full"}}"#
        );
        let with = |field: &str, value: Value| {
            let mut input = json!({
                "installId": "abcdefgh", "name": "P", "platform": "ios", "appVersion": "1", "timeZone": "UTC",
                "capabilities": {},
            });
            input[field] = value;
            registration(&input)
        };
        assert!(with("installId", json!("short")).is_none());
        assert!(with("installId", json!("ééééééééé")).is_none());
        assert!(with("installId", json!("a".repeat(65))).is_none());
        assert!(with("platform", json!("web")).is_none());
        assert!(with("name", json!("")).is_none());
        assert!(with("name", json!("😀".repeat(60))).is_some());
        assert!(with("name", json!("😀".repeat(61))).is_none());
        assert!(with("capabilities", json!([])).is_none());
        assert!(with("capabilities", json!({ "calendar": "" })).is_none());
        assert!(with("capabilities", json!({ "calendar": 1 })).is_none());
        assert!(with("capabilities", json!({ "bogus": 1 })).is_some());
        assert!(registration(&json!([])).is_none());
    }

    #[test]
    fn reads_a_job_outcome_as_pinned_node_does() {
        assert!(!job_outcome(&json!({ "ok": true })));
        assert!(job_outcome(&json!({ "ok": true, "result": null })));
        assert!(!job_outcome(&json!({ "ok": false })));
        assert!(job_outcome(
            &json!({ "ok": false, "error": "x", "code": 5 })
        ));
        assert!(!job_outcome(
            &json!({ "ok": false, "error": "x".repeat(2001) })
        ));
        assert!(!job_outcome(&json!({ "ok": "true", "result": 1 })));
        assert!(!job_outcome(&json!(null)));
    }

    #[test]
    fn a_twin_install_replaces_its_old_record_and_keeps_its_history() {
        let (_dir, mut registry) = fresh();
        registry
            .register("session:old", "owner", phone("install-1"), 1000)
            .unwrap();
        registry
            .register("session:other", "owner", phone("install-2"), 1500)
            .unwrap();
        registry
            .register("session:new", "owner", phone("install-1"), 2000)
            .unwrap();
        let listed = registry.list(None, 2000, |_| false);
        let keys: Vec<_> = listed.iter().map(|phone| phone["key"].clone()).collect();
        assert_eq!(keys, [json!("session:new"), json!("session:other")]);
        assert_eq!(listed[0]["registeredAt"], 1000);
        assert_eq!(listed[0]["seen"], 2000);
        assert!(listed[0].get("owner").is_none());
        assert!(!registry.contains("session:old"));
    }

    #[test]
    fn the_computer_blocks_a_removed_key_and_forgets_the_oldest_block() {
        let (_dir, mut registry) = fresh();
        registry
            .register("session:a", "owner", phone("install-1"), 1)
            .unwrap();
        assert!(registry.remove("session:a", false).unwrap());
        registry
            .register("session:a", "owner", phone("install-1"), 2)
            .unwrap();
        assert!(registry.remove("session:a", true).unwrap());
        assert_eq!(
            registry.register("session:a", "owner", phone("install-1"), 3),
            Err(Refusal::Removed)
        );
        for index in 0..MAX_BLOCKED {
            registry.remove(&format!("session:{index}"), true).unwrap();
        }
        assert_eq!(registry.removed.len(), MAX_BLOCKED);
        registry
            .register("session:a", "owner", phone("install-1"), 4)
            .unwrap();
        assert!(!registry.remove(&"k".repeat(301), true).unwrap());
        assert!(!registry.removed.contains(&"k".repeat(301)));
    }

    #[test]
    fn refuses_a_phone_past_the_limit_but_updates_a_known_one() {
        let (_dir, mut registry) = fresh();
        for index in 0..MAX_PHONES {
            registry
                .register(
                    &format!("session:{index}"),
                    "owner",
                    phone(&format!("install-{index}")),
                    1,
                )
                .unwrap();
        }
        assert_eq!(
            registry.register("session:x", "owner", phone("install-x"), 2),
            Err(Refusal::Full)
        );
        registry
            .register("session:0", "owner", phone("install-0"), 2)
            .unwrap();
        registry
            .register("session:moved", "owner", phone("install-1"), 3)
            .unwrap();
        assert_eq!(registry.list(None, 3, |_| false).len(), MAX_PHONES);
    }

    #[test]
    fn lists_newest_seen_first_with_presence_and_owner_filter() {
        let (_dir, mut registry) = fresh();
        registry
            .register("session:a", "owner", phone("install-1"), 1000)
            .unwrap();
        registry
            .register("session:b", "someone", phone("install-2"), 2000)
            .unwrap();
        registry.seen("session:a", 70_000);
        let all = registry.list(None, 70_000, |key| key == "session:b");
        assert_eq!(all[0]["key"], "session:a");
        assert_eq!(all[0]["online"], true);
        assert_eq!(all[1]["online"], false);
        assert_eq!(all[1]["busy"], true);
        let mine = registry.list(Some("owner"), 70_000, |_| false);
        assert_eq!(mine.len(), 1);
    }

    #[test]
    fn an_unreadable_record_starts_empty() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(FILE);
        let strict = NODE.replace(r#""lastUsedAt":null}"#, r#""lastUsedAt":null,"extra":1}"#);
        for text in [
            "not json",
            r#"{"version":2,"phones":[]}"#,
            strict.as_str(),
            r#"{"version":1,"phones":[],"blocked":null}"#,
        ] {
            std::fs::write(&file, text).unwrap();
            let (registry, readable) = Registry::open(file.clone());
            assert!(!readable, "{text}");
            assert!(registry.list(None, 0, |_| false).is_empty());
        }
        std::fs::write(&file, r#"{"version":1,"phones":[]}"#).unwrap();
        assert!(Registry::open(file).1);
    }

    async fn settle() {
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_poll_waits_its_window_and_wakes_when_the_phone_is_dropped() {
        let jobs = Arc::new(Jobs::default());
        let started = tokio::time::Instant::now();
        jobs.poll("k").await;
        assert!(started.elapsed() >= Duration::from_millis(POLL_MS));
        assert!(jobs.lock().is_empty());

        let waiting = tokio::spawn({
            let jobs = jobs.clone();
            async move { jobs.poll("k").await }
        });
        settle().await;
        jobs.drop_phone("k");
        tokio::time::timeout(Duration::from_millis(10), waiting)
            .await
            .expect("the dropped phone's poll answered")
            .unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn the_newest_poll_wins() {
        let jobs = Arc::new(Jobs::default());
        let first = tokio::spawn({
            let jobs = jobs.clone();
            async move { jobs.poll("k").await }
        });
        settle().await;
        let second = tokio::spawn({
            let jobs = jobs.clone();
            async move { jobs.poll("k").await }
        });
        tokio::time::timeout(Duration::from_millis(10), first)
            .await
            .expect("the older poll answered")
            .unwrap();
        assert!(!second.is_finished());
        jobs.close();
        tokio::time::timeout(Duration::from_millis(10), second)
            .await
            .expect("closing answered the open poll")
            .unwrap();
        let started = tokio::time::Instant::now();
        jobs.poll("k").await;
        assert_eq!(started.elapsed(), Duration::ZERO);
    }

    #[tokio::test]
    async fn an_ended_session_takes_its_phone_and_a_companion_device_keeps_it() {
        let dir = tempfile::tempdir().unwrap();
        let (phones, readable) = Phones::open(dir.path());
        assert!(readable);
        phones
            .registry()
            .register("session:a", "owner", phone("install-1"), 1)
            .unwrap();
        phones
            .registry()
            .register("companion:b", "owner", phone("install-2"), 1)
            .unwrap();
        let (gone, receiver) = broadcast::channel(8);
        let forgetting = tokio::spawn(phones.clone().forget_gone(receiver));
        gone.send("companion:b".into()).unwrap();
        gone.send("session:a".into()).unwrap();
        drop(gone);
        forgetting.await.unwrap();
        assert!(!phones.registry().contains("session:a"));
        assert!(phones.registry().contains("companion:b"));
        let saved = std::fs::read_to_string(dir.path().join(FILE)).unwrap();
        assert!(!saved.contains("session:a") && saved.contains("companion:b"));
    }
}
