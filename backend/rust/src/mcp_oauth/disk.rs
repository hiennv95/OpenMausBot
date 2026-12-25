//! Where MCP sign-ins are kept on disk (pinned Node server/mcp-oauth-sealed.ts, mcp-oauth-store.ts) and what the
//! manager does with them without a browser (server/mcp-oauth.ts): auth state, a token for a call, refresh, sign-out.
//!
//! - No `OMB_MCP_SIGN_IN_KEY`: `mcp-oauth.json`, owner-only (0600), in plain text.
//! - A 32-byte key: `mcp-oauth.sealed`; a plain file found beside it is merged in and removed.
//! - An empty or unreadable key, in a folder already sealed: nothing secret is read or written; sign-ins show locked.
//!
//! Security invariant: no token, refresh token or client secret reaches a log, an error or an answer. A sealed file this
//! key cannot open is set aside, never overwritten, and a read that failed blocks every write until a read works.
use super::refresh::{self, Outcome, Renewed, SignIns};
use super::sealed::{self, KEPT_ASIDE, Seal, Sealed};
use super::{
    self as mcp_oauth, AuthState, Client, ConfiguredClient, Document, FILE, GOOGLE_ACCOUNT_KEY,
    REFRESH_MARGIN_MS, REFUSED_RENEW_MS, Record, SEALED_FILE, State, form, now_ms,
};
use rustix::fs::{AtFlags, Mode, OFlags, fchmod, openat, renameat, statat, unlinkat};
use rustix::io::Errno;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Write};
use std::sync::{Arc, Mutex};

const MAX_FILE: usize = 16 * 1024 * 1024;
const ASIDE_PREFIX: &str = "mcp-oauth.sealed.unreadable-";
const UNPARSED_PREFIX: &str = "mcp-oauth.json.unparsed-";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lock {
    Keys,
    Read,
}

impl Lock {
    pub fn word(self) -> &'static str {
        match self {
            Lock::Keys => "keys",
            Lock::Read => "read",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Last {
    Absent,
    Open,
    Foreign,
    Failed,
}

enum Found {
    Absent,
    Open(Sealed),
    Foreign,
    Failed,
}

struct SealedState {
    key: zeroize::Zeroizing<[u8; 32]>,
    migrated: Option<String>,
    last: Last,
    plain_left: bool,
    plain_unparsed: bool,
}

enum Backing {
    Plain,
    Locked(Lock, Option<Document>),
    Sealed(SealedState),
}

/// The sign-ins of one data folder, for this process. The backing is chosen on first use, as Node chooses it at start.
pub struct McpSignIns {
    seal: Mutex<Option<Seal>>,
    backing: Mutex<Option<Backing>>,
    refreshing: tokio::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    renewed_after_refusal: Mutex<HashMap<String, f64>>,
}

fn read_bytes(root: &File, name: &str) -> io::Result<Option<Vec<u8>>> {
    let file = match openat(
        root,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => File::from(fd),
        Err(Errno::NOENT) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    if metadata.len() > MAX_FILE as u64 {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE as u64 + 1).read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

fn remove(root: &File, name: &str) -> io::Result<()> {
    match unlinkat(root, name, AtFlags::empty()) {
        Ok(()) | Err(Errno::NOENT) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn exists(root: &File, name: &str) -> bool {
    statat(root, name, AtFlags::SYMLINK_NOFOLLOW).is_ok()
}

/// `writeFileAtomic(path, text, { mode: 0o600 })`: a temp file beside it named as Node names one, then a rename.
fn write_atomic(root: &File, name: &str, bytes: &[u8]) -> io::Result<()> {
    let temp = format!("{name}.{}.{}.tmp", std::process::id(), uuid::Uuid::new_v4());
    let mode = Mode::RUSR | Mode::WUSR;
    let mut file = File::from(openat(
        root,
        temp.as_str(),
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        mode,
    )?);
    let saved = (|| {
        fchmod(&file, mode)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        renameat(root, temp.as_str(), root, name)?;
        Ok(())
    })();
    if saved.is_err() {
        let _ = unlinkat(root, temp.as_str(), AtFlags::empty());
    }
    saved
}

fn copies(root: &File, prefix: &str) -> Vec<(u64, String)> {
    let Ok(dir) = rustix::fs::Dir::read_from(root) else {
        return Vec::new();
    };
    let mut found: Vec<(u64, String)> = dir
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().to_str().ok().map(str::to_owned))
        .filter_map(|name| {
            let rest = name.strip_prefix(prefix)?;
            (!rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
                .then(|| rest.parse::<u64>().ok().map(|at| (at, name.clone())))
                .flatten()
        })
        .collect();
    found.sort_by_key(|found| std::cmp::Reverse(found.0));
    found
}

fn move_aside(root: &File, from: &str, prefix: &str) -> io::Result<()> {
    let mut at = now_ms() as u64;
    while exists(root, &format!("{prefix}{at}")) {
        at += 1;
    }
    renameat(root, from, root, format!("{prefix}{at}").as_str())?;
    Ok(())
}

fn prune(root: &File, prefix: &str) {
    for (_, old) in copies(root, prefix).into_iter().skip(KEPT_ASIDE) {
        let _ = remove(root, &old);
    }
}

fn find(root: &File, key: &[u8; 32], name: &str) -> Found {
    match read_bytes(root, name) {
        Ok(None) => Found::Absent,
        Err(_) => Found::Failed,
        Ok(Some(bytes)) => match sealed::unseal(key, SEALED_FILE, &String::from_utf8_lossy(&bytes))
        {
            Some(opened) => Found::Open(opened),
            None => Found::Foreign,
        },
    }
}

impl SealedState {
    fn load(&mut self, root: &File) -> Option<Document> {
        match find(root, &self.key, SEALED_FILE) {
            Found::Open(opened) => {
                self.last = Last::Open;
                self.migrated = opened.migrated;
                Document::parse(&opened.store)
            }
            Found::Absent => {
                self.last = Last::Absent;
                None
            }
            Found::Foreign => {
                self.last = Last::Foreign;
                None
            }
            Found::Failed => {
                self.last = Last::Failed;
                None
            }
        }
    }

    fn write(&mut self, root: &File, document: &Document) -> io::Result<()> {
        let unread = || {
            io::Error::other("the sealed sign-ins could not be read just now, so nothing was saved")
        };
        if self.last == Last::Failed {
            return Err(unread());
        }
        let now = find(root, &self.key, SEALED_FILE);
        if matches!(now, Found::Failed) {
            return Err(unread());
        }
        if matches!(now, Found::Open(_)) && self.last == Last::Foreign {
            return Err(io::Error::other(
                "the sealed sign-ins changed while they were being saved",
            ));
        }
        if matches!(now, Found::Foreign) {
            move_aside(root, SEALED_FILE, ASIDE_PREFIX)?;
            prune(root, ASIDE_PREFIX);
        }
        let mut iv = [0u8; 12];
        getrandom::fill(&mut iv).map_err(io::Error::other)?;
        let text = sealed::seal(
            &self.key,
            SEALED_FILE,
            &Sealed {
                store: document.to_value(),
                migrated: self.migrated.clone(),
            },
            iv,
        );
        write_atomic(root, SEALED_FILE, text.as_bytes())?;
        self.last = Last::Open;
        if self.plain_left || self.plain_unparsed {
            self.remove_plain(root);
        }
        Ok(())
    }

    fn remove_plain(&mut self, root: &File) {
        let removed = if self.plain_unparsed {
            move_aside(root, FILE, UNPARSED_PREFIX).map(|()| prune(root, UNPARSED_PREFIX))
        } else {
            remove(root, FILE)
        };
        match removed {
            Ok(()) => {
                self.plain_left = false;
                self.plain_unparsed = false;
            }
            Err(error) => {
                if !self.plain_left {
                    eprintln!(
                        "[mcp sign-in] could not remove the plain sign-in file yet; trying again on each change: {:?}",
                        error.kind()
                    );
                }
                self.plain_left = true;
            }
        }
    }

    /// Node's `sealedBacking` setup: an own copy set aside earlier comes back, then a plain file is merged in, read back,
    /// and only then removed.
    fn open(root: &File, key: zeroize::Zeroizing<[u8; 32]>) -> io::Result<Self> {
        let mut state = SealedState {
            key,
            migrated: None,
            last: Last::Absent,
            plain_left: false,
            plain_unparsed: false,
        };
        let mut current = find(root, &state.key, SEALED_FILE);
        if matches!(current, Found::Failed) {
            state.last = Last::Failed;
            return Ok(state);
        }
        if !matches!(current, Found::Open(_)) {
            let own = copies(root, ASIDE_PREFIX)
                .into_iter()
                .find(|(_, name)| matches!(find(root, &state.key, name), Found::Open(_)));
            if let Some((_, own)) = own {
                if matches!(current, Found::Foreign) {
                    move_aside(root, SEALED_FILE, ASIDE_PREFIX)?;
                }
                renameat(root, own.as_str(), root, SEALED_FILE)?;
                prune(root, ASIDE_PREFIX);
                current = find(root, &state.key, SEALED_FILE);
            }
        }
        state.last = match &current {
            Found::Absent => Last::Absent,
            Found::Open(_) => Last::Open,
            Found::Foreign => Last::Foreign,
            Found::Failed => Last::Failed,
        };
        let Ok(Some(plain)) = read_bytes(root, FILE) else {
            return Ok(state);
        };
        let plain = String::from_utf8_lossy(&plain).into_owned();
        let digest = Sha256::digest(plain.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let before = match current {
            Found::Open(opened) => Some(opened),
            _ => None,
        };
        let raw = crate::json_input::from_str::<Value>(&plain).ok();
        let Some(Value::Object(raw)) = raw else {
            state.plain_unparsed = true;
            return Ok(state);
        };
        let mut moved = Document::default();
        let mut lost = false;
        match raw.get("servers") {
            None => {}
            Some(Value::Object(servers)) => {
                for (name, value) in servers {
                    match Record::parse(value) {
                        Some(record) => moved.servers.insert(name, record),
                        None => lost = true,
                    }
                }
            }
            Some(_) => lost = true,
        }
        if let Some(Value::Object(spent)) = raw.get("spentRefresh") {
            for (name, token) in spent {
                if let Some(token) = token.as_str().filter(|token| !token.is_empty()) {
                    moved.spent_refresh.insert(name, token.to_owned());
                }
            }
        }
        if let Some(Value::Object(times)) = raw.get("spentAt") {
            for (name, at) in times {
                if let Some(at) = at.as_f64().filter(|at| at.is_finite()) {
                    moved.spent_at.insert(name, at);
                }
            }
        }
        if before
            .as_ref()
            .and_then(|opened| opened.migrated.as_deref())
            == Some(digest.as_str())
        {
            state.plain_unparsed = lost;
            state.remove_plain(root);
            return Ok(state);
        }
        let held = before
            .as_ref()
            .and_then(|opened| Document::parse(&opened.store));
        let merged = sealed::merge(held.as_ref(), &moved);
        state.migrated = Some(digest.clone());
        state.write(root, &merged)?;
        let read_back = match find(root, &state.key, SEALED_FILE) {
            Found::Open(after) => {
                after.migrated.as_deref() == Some(digest.as_str())
                    && Document::parse(&after.store) == Some(merged.clone())
            }
            _ => false,
        };
        if !read_back {
            return Err(io::Error::other("the sealed sign-ins did not read back"));
        }
        state.plain_unparsed = lost;
        state.remove_plain(root);
        Ok(state)
    }
}

impl Backing {
    fn choose(root: &File, seal: Seal) -> Backing {
        match seal {
            Seal::Plain => Backing::Plain,
            Seal::Locked if exists(root, SEALED_FILE) => Backing::Locked(Lock::Keys, None),
            Seal::Locked => Backing::Plain,
            Seal::Sealed(key) => match SealedState::open(root, key) {
                Ok(state) => Backing::Sealed(state),
                Err(error) if exists(root, SEALED_FILE) || !exists(root, FILE) => {
                    eprintln!(
                        "[mcp sign-in] the sealed sign-ins could not be read this launch: {:?}",
                        error.kind()
                    );
                    Backing::Locked(Lock::Read, None)
                }
                Err(error) => {
                    eprintln!(
                        "[mcp sign-in] could not seal sign-ins, kept in the owner-only file this launch: {:?}",
                        error.kind()
                    );
                    Backing::Plain
                }
            },
        }
    }

    fn lock(&self) -> Option<Lock> {
        match self {
            Backing::Plain => None,
            Backing::Locked(lock, _) => Some(*lock),
            Backing::Sealed(state) => (state.last == Last::Failed).then_some(Lock::Read),
        }
    }

    fn load(&mut self, root: &File) -> Option<Document> {
        match self {
            Backing::Plain => read_bytes(root, FILE)
                .ok()
                .flatten()
                .and_then(|bytes| Document::parse_text(&bytes)),
            Backing::Locked(_, held) => held.clone(),
            Backing::Sealed(state) => state.load(root),
        }
    }

    fn save(&mut self, root: &File, document: &Document) -> io::Result<()> {
        match self {
            Backing::Plain => write_atomic(root, FILE, document.text().as_bytes()),
            Backing::Locked(..) if document.holds_secret() => Err(io::Error::other(
                "MCP sign-ins are locked: the saved keys could not be read",
            )),
            Backing::Locked(_, held) => {
                *held = Some(document.clone());
                Ok(())
            }
            Backing::Sealed(state) => state.write(root, document),
        }
    }
}

/// The store over one root, read through on every call as Node's is.
pub struct Disk<'a> {
    root: &'a File,
    sign_ins: &'a McpSignIns,
}

impl Disk<'_> {
    fn with<T>(&self, act: impl FnOnce(&mut Backing) -> io::Result<T>) -> io::Result<T> {
        let mut guard = self
            .sign_ins
            .backing
            .lock()
            .map_err(|_| io::Error::other("sign-ins"))?;
        if guard.is_none() {
            let seal = self
                .sign_ins
                .seal
                .lock()
                .map_err(|_| io::Error::other("sign-ins"))?
                .take()
                .unwrap_or(Seal::Plain);
            *guard = Some(Backing::choose(self.root, seal));
        }
        act(guard.as_mut().expect("chosen"))
    }

    fn read(&self) -> io::Result<Document> {
        self.with(|backing| Ok(backing.load(self.root).unwrap_or_default()))
    }

    fn change(&self, edit: impl FnOnce(&mut Document) -> bool) -> io::Result<()> {
        self.with(|backing| {
            let mut document = backing.load(self.root).unwrap_or_default();
            if edit(&mut document) {
                backing.save(self.root, &document)?;
            }
            Ok(())
        })
    }

    pub fn lock(&self) -> io::Result<Option<Lock>> {
        self.with(|backing| Ok(backing.lock()))
    }

    pub fn delete(&self, name: &str) -> io::Result<()> {
        self.change(|document| document.delete(name))
    }
}

impl SignIns for Disk<'_> {
    fn get(&self, name: &str, url: &str) -> io::Result<Option<Record>> {
        Ok(self.read()?.get(name, url).cloned())
    }

    fn put(&self, name: &str, record: &Record) -> io::Result<()> {
        self.change(|document| {
            document.servers.insert(name, record.clone());
            true
        })
    }

    fn spent_refresh(&self, name: &str) -> io::Result<Option<String>> {
        Ok(self.read()?.spent_refresh.get(name).cloned())
    }

    fn spent_at(&self, name: &str) -> io::Result<Option<f64>> {
        Ok(self.read()?.spent_at.get(name).copied())
    }

    fn mark_spent(&self, name: &str, token: &str, at: f64) -> io::Result<()> {
        self.change(|document| {
            document.mark_spent(name, token, at);
            true
        })
    }

    fn clear_spent(&self, name: &str, token: &str) -> io::Result<()> {
        self.change(|document| document.clear_spent(name, token))
    }
}

/// How a token a server refused ended (`tokenRefused`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    Refreshed,
    Ended,
    Again,
    Unknown,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Unsupported {
    GoogleSignIn,
}

/// RFC 8707 audience binding, left out where the authorization server refuses it (Microsoft's identity platform).
fn resource_for(record: &Record) -> Option<String> {
    let microsoft = record
        .issuer
        .as_deref()
        .and_then(|issuer| url::Url::parse(issuer).ok())
        .is_some_and(|issuer| {
            issuer.scheme() == "https"
                && matches!(
                    issuer.host_str(),
                    Some(
                        "login.microsoftonline.com"
                            | "login.microsoftonline.us"
                            | "login.partner.microsoftonline.cn"
                    )
                )
        });
    (!microsoft).then(|| record.url.clone())
}

impl McpSignIns {
    pub fn new(seal: Seal) -> Self {
        McpSignIns {
            seal: Mutex::new(Some(seal)),
            backing: Mutex::new(None),
            refreshing: tokio::sync::Mutex::new(HashMap::new()),
            renewed_after_refusal: Mutex::new(HashMap::new()),
        }
    }

    pub fn disk<'a>(&'a self, root: &'a File) -> Disk<'a> {
        Disk {
            root,
            sign_ins: self,
        }
    }

    pub fn auth_state(
        &self,
        root: &File,
        name: &str,
        url: &str,
    ) -> io::Result<Result<AuthState, Unsupported>> {
        if mcp_oauth::google_service(name, url) {
            return Ok(Err(Unsupported::GoogleSignIn));
        }
        Ok(Ok(mcp_oauth::auth_state(
            self.disk(root).get(name, url)?.as_ref(),
        )))
    }

    pub fn mark_needs_sign_in(
        &self,
        root: &File,
        name: &str,
        url: &str,
    ) -> io::Result<Result<(), Unsupported>> {
        if mcp_oauth::google_service(name, url) {
            return Ok(Err(Unsupported::GoogleSignIn));
        }
        refresh::mark_needs(&self.disk(root), name, url).map(Ok)
    }

    /// `requireSignIn`: never touches a sign-in that landed meanwhile.
    pub fn require_sign_in(
        &self,
        root: &File,
        name: &str,
        url: &str,
    ) -> io::Result<Result<(), Unsupported>> {
        if mcp_oauth::google_service(name, url) {
            return Ok(Err(Unsupported::GoogleSignIn));
        }
        let disk = self.disk(root);
        let current = disk.get(name, url)?;
        if mcp_oauth::auth_state(current.as_ref()) == AuthState::SignedIn
            || current
                .as_ref()
                .is_some_and(|record| record.state == State::NeedsSignIn)
        {
            return Ok(Ok(()));
        }
        let next = match current {
            Some(record) => Record {
                url: url.to_owned(),
                state: State::NeedsSignIn,
                ..record
            },
            None => Record::needs_sign_in(url),
        };
        disk.put(name, &next).map(Ok)
    }

    /// `forget`: never revokes. The Google sign-in is Node's to forget with the last Google service.
    pub fn forget(&self, root: &File, name: &str) -> io::Result<Result<(), Unsupported>> {
        if mcp_oauth::google_name(name) {
            return Ok(Err(Unsupported::GoogleSignIn));
        }
        self.disk(root).delete(name).map(Ok)
    }

    /// `signOut`: gone here first, then the grant is ended at the server. False when the server could not be told.
    pub async fn sign_out(
        &self,
        root: &File,
        name: &str,
        url: &str,
        configured: Option<&ConfiguredClient>,
    ) -> io::Result<Result<bool, Unsupported>> {
        if mcp_oauth::google_service(name, url) {
            return Ok(Err(Unsupported::GoogleSignIn));
        }
        let disk = self.disk(root);
        let record = disk.get(name, url)?;
        disk.delete(name)?;
        let Some(record) = record else {
            return Ok(Ok(true));
        };
        let token = record.tokens.as_ref().map(|tokens| {
            tokens
                .refresh
                .clone()
                .unwrap_or_else(|| tokens.access.clone())
        });
        let (Some(endpoint), Some(token)) = (record.revocation_endpoint.clone(), token) else {
            return Ok(Ok(true));
        };
        let client = match mcp_oauth::record_client(&record, configured) {
            Client::Auth(client) => Some(client),
            Client::Missing => None,
            Client::Unsupported => return Ok(Ok(false)),
        };
        let answer =
            form::post_form(&endpoint, &[("token", token.as_str())], client.as_ref()).await;
        Ok(Ok(match answer {
            Ok(answer) => answer.status < 300 || answer.error() == Some("invalid_token"),
            Err(_) => false,
        }))
    }

    /// `accessToken`: the token for a call, refreshed when it ends within two minutes.
    pub async fn access_token(
        &self,
        root: &File,
        name: &str,
        url: &str,
        configured: Option<&ConfiguredClient>,
    ) -> io::Result<Result<Option<String>, Unsupported>> {
        if mcp_oauth::google_service(name, url) {
            return Ok(Err(Unsupported::GoogleSignIn));
        }
        let Some(record) = self.disk(root).get(name, url)? else {
            return Ok(Ok(None));
        };
        let Some(tokens) = record
            .tokens
            .as_ref()
            .filter(|_| record.state == State::SignedIn)
        else {
            return Ok(Ok(None));
        };
        if tokens
            .expires_at
            .is_none_or(|at| at > now_ms() + REFRESH_MARGIN_MS)
        {
            return Ok(Ok(Some(tokens.access.clone())));
        }
        Ok(Ok(self
            .renew(root, name, &record, false, configured)
            .await?
            .token))
    }

    /// `endsAt`: when this sign-in ends for good, when nothing can refresh it.
    pub fn ends_at(
        &self,
        root: &File,
        name: &str,
        url: &str,
        configured: Option<&ConfiguredClient>,
    ) -> io::Result<Option<f64>> {
        let Some(record) = self.disk(root).get(name, url)? else {
            return Ok(None);
        };
        let Some(at) = record
            .tokens
            .as_ref()
            .filter(|_| record.state == State::SignedIn)
            .and_then(|tokens| tokens.expires_at)
        else {
            return Ok(None);
        };
        let renewable = record
            .tokens
            .as_ref()
            .is_some_and(|tokens| tokens.refresh.is_some())
            && record.token_endpoint.is_some()
            && !matches!(
                mcp_oauth::record_client(&record, configured),
                Client::Missing
            );
        Ok((!renewable).then_some(at))
    }

    /// `tokenRefused`: a server refused this sign-in's token on a real call (HTTP 401).
    pub async fn token_refused(
        &self,
        root: &File,
        name: &str,
        url: &str,
        configured: Option<&ConfiguredClient>,
    ) -> io::Result<Result<Refusal, Unsupported>> {
        if mcp_oauth::google_service(name, url) {
            return Ok(Err(Unsupported::GoogleSignIn));
        }
        let entry = serde_json::to_string(&[name, url]).expect("strings serialize");
        let record = self.disk(root).get(name, url)?;
        let Some(record) =
            record.filter(|record| record.state == State::SignedIn && record.tokens.is_some())
        else {
            let ended = self
                .disk(root)
                .get(name, url)?
                .is_some_and(|record| record.state == State::NeedsSignIn);
            return Ok(Ok(if ended {
                Refusal::Ended
            } else {
                Refusal::Unknown
            }));
        };
        {
            let mut renewed = self
                .renewed_after_refusal
                .lock()
                .map_err(|_| io::Error::other("sign-ins"))?;
            if renewed
                .get(&entry)
                .is_some_and(|at| now_ms() - at < REFUSED_RENEW_MS)
            {
                return Ok(Ok(Refusal::Again));
            }
            renewed.insert(entry, now_ms());
        }
        let outcome = self
            .renew(root, name, &record, true, configured)
            .await?
            .outcome;
        Ok(Ok(match outcome {
            Some(Outcome::Refreshed) => Refusal::Refreshed,
            Some(Outcome::Rejected | Outcome::Expired) => Refusal::Ended,
            _ => Refusal::Unknown,
        }))
    }

    /// One refresh at a time per server: a caller that waited on another's finds the record that refresh left.
    async fn renew(
        &self,
        root: &File,
        name: &str,
        record: &Record,
        forced: bool,
        configured: Option<&ConfiguredClient>,
    ) -> io::Result<Renewed> {
        let gate = self
            .refreshing
            .lock()
            .await
            .entry(name.to_owned())
            .or_default()
            .clone();
        let _turn = gate.lock().await;
        let disk = self.disk(root);
        let current = disk.get(name, &record.url)?;
        if current.as_ref() != Some(record) {
            let token = current
                .filter(|now| now.state == State::SignedIn)
                .and_then(|now| now.tokens)
                .map(|tokens| tokens.access);
            return Ok(Renewed {
                token,
                outcome: None,
            });
        }
        let client = if name == GOOGLE_ACCOUNT_KEY {
            Client::Unsupported
        } else {
            mcp_oauth::record_client(record, configured)
        };
        let resource = resource_for(record);
        refresh::renew(
            &disk,
            name,
            record,
            forced,
            client,
            resource.as_deref(),
            |endpoint, form, client| async move {
                let fields: Vec<(&str, &str)> = form
                    .iter()
                    .map(|(key, value)| (key.as_str(), value.as_str()))
                    .collect();
                form::post_form(&endpoint, &fields, Some(&client)).await
            },
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn root() -> (tempfile::TempDir, File) {
        let dir = tempfile::tempdir().unwrap();
        let file = File::open(dir.path()).unwrap();
        (dir, file)
    }

    fn signed_in(url: &str) -> Record {
        Record {
            state: State::SignedIn,
            tokens: Some(mcp_oauth::Tokens {
                access: "a".into(),
                refresh: Some("r".into()),
                expires_at: None,
                scope: None,
            }),
            ..Record::needs_sign_in(url)
        }
    }

    #[test]
    fn the_plain_file_is_owner_only_and_read_through() {
        let (dir, root) = root();
        let sign_ins = McpSignIns::new(Seal::Plain);
        let disk = sign_ins.disk(&root);
        disk.put("a", &signed_in("https://a.example/mcp")).unwrap();
        let path = dir.path().join(FILE);
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        std::fs::write(
            &path,
            r#"{"servers":{"a":{"url":"https://a.example/mcp","state":"needs-sign-in"}}}"#,
        )
        .unwrap();
        assert_eq!(
            sign_ins
                .auth_state(&root, "a", "https://a.example/mcp")
                .unwrap(),
            Ok(AuthState::NeedsSignIn)
        );
        assert_eq!(
            sign_ins
                .auth_state(&root, "a", "https://other.example/mcp")
                .unwrap(),
            Ok(AuthState::None)
        );
    }

    #[test]
    fn an_unreadable_plain_file_reads_as_empty() {
        let (dir, root) = root();
        std::fs::write(dir.path().join(FILE), "{not json").unwrap();
        let sign_ins = McpSignIns::new(Seal::Plain);
        assert_eq!(
            sign_ins.auth_state(&root, "a", "u").unwrap(),
            Ok(AuthState::None)
        );
    }

    #[test]
    fn a_plain_file_moves_into_the_sealed_one() {
        let (dir, root) = root();
        let sign_ins = McpSignIns::new(Seal::Plain);
        sign_ins
            .disk(&root)
            .put("a", &signed_in("https://a.example/mcp"))
            .unwrap();
        let sealed = McpSignIns::new(Seal::Sealed(zeroize::Zeroizing::new([5u8; 32])));
        assert_eq!(
            sealed
                .auth_state(&root, "a", "https://a.example/mcp")
                .unwrap(),
            Ok(AuthState::SignedIn)
        );
        assert!(!dir.path().join(FILE).exists());
        let path = dir.path().join(SEALED_FILE);
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(!std::fs::read_to_string(&path).unwrap().contains("\"r\""));
    }

    #[test]
    fn a_seal_another_key_wrote_is_set_aside_not_overwritten() {
        let (dir, root) = root();
        McpSignIns::new(Seal::Sealed(zeroize::Zeroizing::new([1u8; 32])))
            .disk(&root)
            .put("a", &signed_in("u"))
            .unwrap();
        let other = McpSignIns::new(Seal::Sealed(zeroize::Zeroizing::new([2u8; 32])));
        assert_eq!(
            other.auth_state(&root, "a", "u").unwrap(),
            Ok(AuthState::None)
        );
        other.disk(&root).put("b", &signed_in("u")).unwrap();
        assert_eq!(copies(&root, ASIDE_PREFIX).len(), 1);
        let first = McpSignIns::new(Seal::Sealed(zeroize::Zeroizing::new([1u8; 32])));
        assert_eq!(
            first.auth_state(&root, "a", "u").unwrap(),
            Ok(AuthState::SignedIn)
        );
        drop(dir);
    }

    #[test]
    fn a_locked_folder_keeps_no_secret() {
        let (_dir, root) = root();
        McpSignIns::new(Seal::Sealed(zeroize::Zeroizing::new([1u8; 32])))
            .disk(&root)
            .put("a", &Record::needs_sign_in("u"))
            .unwrap();
        let locked = McpSignIns::new(Seal::Locked);
        let disk = locked.disk(&root);
        assert_eq!(disk.lock().unwrap(), Some(Lock::Keys));
        assert!(disk.put("a", &signed_in("u")).is_err());
        disk.put("a", &Record::needs_sign_in("u")).unwrap();
    }

    #[tokio::test]
    async fn sign_out_forgets_here_even_with_nothing_to_revoke() {
        let (_dir, root) = root();
        let sign_ins = McpSignIns::new(Seal::Plain);
        sign_ins.disk(&root).put("a", &signed_in("u")).unwrap();
        assert_eq!(
            sign_ins.sign_out(&root, "a", "u", None).await.unwrap(),
            Ok(true)
        );
        assert_eq!(
            sign_ins.auth_state(&root, "a", "u").unwrap(),
            Ok(AuthState::None)
        );
    }

    #[test]
    fn a_google_service_is_not_kept_here() {
        let (_dir, root) = root();
        let sign_ins = McpSignIns::new(Seal::Plain);
        assert_eq!(
            sign_ins
                .auth_state(
                    &root,
                    "google-gmail",
                    "https://gmailmcp.googleapis.com/mcp/v1"
                )
                .unwrap(),
            Err(Unsupported::GoogleSignIn)
        );
    }
}
