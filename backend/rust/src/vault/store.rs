//! Pinned Node's `VaultStore`: the sealed file's schema, checked as its zod schema checks it, and the edits the Vault
//! and login routes make. Security invariant: a file that exists but cannot be opened is never written over.
use super::forms::secret_forms;
use super::seal;
use super::{
    Bots, LOGIN_FIELD_MAX, LOGIN_HOSTS_MAX, LOGINS_FILE, LOGINS_KEY_FILE, MEMBER_SECRETS_FILE,
    STORED_VAULT_VALUE_MAX_BYTES, Secret, VAULT_SECRET_NAME_MAX, VAULT_VALUE_MAX_BYTES, js_len,
    name_key,
};
use crate::login_site::login_site;
use crate::memory::store::locale_compare;
use serde_json::{Map, Number, Value, json};
use std::fmt;
use std::io;

/// Where the sealed files live. `write` must replace the file atomically with mode 0600.
pub trait VaultFiles {
    /// `None` when the file does not exist.
    fn read(&self, name: &str) -> io::Result<Option<Vec<u8>>>;
    fn exists(&self, name: &str) -> bool;
    fn write(&self, name: &str, bytes: &[u8]) -> io::Result<()>;
}

#[derive(Debug)]
pub enum VaultError {
    /// The named file exists but could not be opened.
    Unreadable(&'static str),
    TooLarge,
    Io(io::Error),
}

impl fmt::Display for VaultError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VaultError::Unreadable(file) => write!(
                f,
                "The saved logins file ({file}) exists but could not be opened, so nothing was written over it. Restore it, or move it aside, then try again."
            ),
            VaultError::TooLarge => write!(
                f,
                "A new Vault secret value can be at most {VAULT_VALUE_MAX_BYTES} bytes."
            ),
            VaultError::Io(_) => f.write_str("The Vault could not be saved."),
        }
    }
}

impl From<io::Error> for VaultError {
    fn from(error: io::Error) -> Self {
        VaultError::Io(error)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Card,
    Settings,
}

impl Source {
    fn parse(value: &Value) -> Option<Self> {
        match value.as_str()? {
            "card" => Some(Source::Card),
            "settings" => Some(Source::Settings),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Source::Card => "card",
            Source::Settings => "settings",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Totp {
    pub secret: Secret,
    pub algorithm: &'static str,
    pub digits: u8,
    pub period: u16,
}

impl Totp {
    fn parse(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        let secret = object.get("secret")?.as_str()?;
        if secret.len() < 16
            || !secret
                .bytes()
                .all(|b| matches!(b, b'A'..=b'Z' | b'2'..=b'7'))
        {
            return None;
        }
        let algorithm = match object.get("algorithm")?.as_str()? {
            "SHA1" => "SHA1",
            "SHA256" => "SHA256",
            "SHA512" => "SHA512",
            _ => return None,
        };
        let digits = integer(object.get("digits")?).filter(|d| (6.0..=8.0).contains(d))?;
        let period = integer(object.get("period")?).filter(|p| (10.0..=300.0).contains(p))?;
        Some(Totp {
            secret: Secret::new(secret),
            algorithm,
            digits: digits as u8,
            period: period as u16,
        })
    }

    fn to_value(&self) -> Value {
        json!({ "secret": self.secret.expose(), "algorithm": self.algorithm, "digits": self.digits, "period": self.period })
    }
}

fn integer(value: &Value) -> Option<f64> {
    value.as_f64().filter(|n| n.fract() == 0.0)
}

#[derive(Clone, Debug)]
pub struct Login {
    pub id: String,
    pub site: String,
    pub hosts: Vec<String>,
    pub exact_host: bool,
    pub username: String,
    pub password: Secret,
    pub totp: Option<Totp>,
    pub source: Source,
    pub bots: Bots,
    pub created_at: Number,
    pub updated_at: Number,
    pub last_used_at: Option<Number>,
}

#[derive(Clone, Debug)]
pub struct StoredSecret {
    pub id: String,
    pub name: String,
    pub value: Secret,
    pub source: Source,
    pub bots: Bots,
    pub ref_only: bool,
    pub created_at: Number,
    pub updated_at: Number,
    pub last_used_at: Option<Number>,
    /// A Team Cloud member's own secret; absent for the team's.
    pub person: Option<String>,
}

/// Who reads the Vault: `person`'s own secrets, and the team's when `team`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reader {
    pub person: Option<String>,
    pub team: bool,
}

pub const TEAM_READER: Reader = Reader {
    person: None,
    team: true,
};

impl StoredSecret {
    /// `secretReadable`: a member's own secret reaches only their own turns and Settings.
    pub fn readable(&self, reader: &Reader) -> bool {
        match &self.person {
            Some(person) => reader.person.as_deref() == Some(person.as_str()),
            None => reader.team,
        }
    }

    /// `summarizeSecret`: never the value or the person.
    pub fn summary(&self) -> Value {
        let mut out = Map::new();
        out.insert("id".into(), self.id.clone().into());
        out.insert("name".into(), self.name.clone().into());
        out.insert("source".into(), self.source.as_str().into());
        out.insert("bots".into(), self.bots.to_value());
        if self.ref_only {
            out.insert("refOnly".into(), true.into());
        }
        out.insert("createdAt".into(), Value::Number(self.created_at.clone()));
        out.insert("updatedAt".into(), Value::Number(self.updated_at.clone()));
        if let Some(at) = &self.last_used_at {
            out.insert("lastUsedAt".into(), Value::Number(at.clone()));
        }
        Value::Object(out)
    }

    fn to_disk(&self, member: bool) -> Value {
        let mut out = Map::new();
        out.insert("id".into(), self.id.clone().into());
        out.insert("name".into(), self.name.clone().into());
        out.insert("value".into(), self.value.expose().into());
        out.insert("source".into(), self.source.as_str().into());
        out.insert("bots".into(), self.bots.to_value());
        if self.ref_only {
            out.insert("refOnly".into(), true.into());
        }
        out.insert("createdAt".into(), Value::Number(self.created_at.clone()));
        out.insert("updatedAt".into(), Value::Number(self.updated_at.clone()));
        if let Some(at) = &self.last_used_at {
            out.insert("lastUsedAt".into(), Value::Number(at.clone()));
        }
        if member && let Some(person) = &self.person {
            out.insert("person".into(), person.clone().into());
        }
        Value::Object(out)
    }
}

impl Login {
    /// `summarizeLogin`: never the password or the 2FA key.
    pub fn summary(&self) -> Value {
        let mut out = Map::new();
        out.insert("id".into(), self.id.clone().into());
        out.insert("site".into(), self.site.clone().into());
        out.insert("hosts".into(), json!(self.hosts));
        out.insert("exactHost".into(), self.exact_host.into());
        out.insert("username".into(), self.username.clone().into());
        out.insert("hasTotp".into(), self.totp.is_some().into());
        out.insert("source".into(), self.source.as_str().into());
        out.insert("bots".into(), self.bots.to_value());
        out.insert("createdAt".into(), Value::Number(self.created_at.clone()));
        if let Some(at) = &self.last_used_at {
            out.insert("lastUsedAt".into(), Value::Number(at.clone()));
        }
        Value::Object(out)
    }

    fn to_disk(&self) -> Value {
        let mut out = Map::new();
        out.insert("id".into(), self.id.clone().into());
        out.insert("host".into(), self.hosts[0].clone().into());
        out.insert("site".into(), self.site.clone().into());
        out.insert("hosts".into(), json!(self.hosts));
        out.insert("exactHost".into(), self.exact_host.into());
        out.insert("username".into(), self.username.clone().into());
        out.insert("password".into(), self.password.expose().into());
        if let Some(totp) = &self.totp {
            out.insert("totp".into(), totp.to_value());
        }
        out.insert("source".into(), self.source.as_str().into());
        out.insert("bots".into(), self.bots.to_value());
        out.insert("createdAt".into(), Value::Number(self.created_at.clone()));
        out.insert("updatedAt".into(), Value::Number(self.updated_at.clone()));
        if let Some(at) = &self.last_used_at {
            out.insert("lastUsedAt".into(), Value::Number(at.clone()));
        }
        Value::Object(out)
    }

    /// `loginMatchesHost`.
    pub fn matches_host(&self, page_host: &str) -> bool {
        let host = crate::login_site::plain_host(page_host);
        self.hosts.contains(&host) || (!self.exact_host && login_site(&host) == self.site)
    }
}

/// `loginPlace`: the site, the sign-in hosts and whether the login is kept to them.
pub fn login_place(
    host: &str,
    sign_in_hosts: &[String],
    exact_host: bool,
) -> (String, Vec<String>, bool) {
    let source: Vec<String> = if sign_in_hosts.is_empty() {
        vec![host.to_owned()]
    } else {
        sign_in_hosts.to_vec()
    };
    let mut hosts: Vec<String> = Vec::new();
    for item in source {
        if !hosts.contains(&item) {
            hosts.push(item);
        }
    }
    hosts.truncate(LOGIN_HOSTS_MAX);
    (login_site(host), hosts, exact_host)
}

fn text<'a>(
    object: &'a Map<String, Value>,
    key: &str,
    min: usize,
    max: Option<usize>,
) -> Option<&'a str> {
    let value = object.get(key)?.as_str()?;
    let len = js_len(value);
    (len >= min && max.is_none_or(|max| len <= max)).then_some(value)
}

/// zod's `.optional()`: absent is fine, `null` is not.
fn optional<'a>(object: &'a Map<String, Value>, key: &str) -> Result<Option<&'a Value>, ()> {
    match object.get(key) {
        None => Ok(None),
        Some(Value::Null) => Err(()),
        Some(value) => Ok(Some(value)),
    }
}

fn number(object: &Map<String, Value>, key: &str) -> Option<Number> {
    match object.get(key)? {
        Value::Number(n) => Some(n.clone()),
        _ => None,
    }
}

fn optional_number(object: &Map<String, Value>, key: &str) -> Result<Option<Number>, ()> {
    match optional(object, key)? {
        None => Ok(None),
        Some(Value::Number(n)) => Ok(Some(n.clone())),
        Some(_) => Err(()),
    }
}

fn parse_login(value: &Value) -> Option<Login> {
    let object = value.as_object()?;
    let id = text(object, "id", 1, None)?;
    let host = text(object, "host", 1, None)?;
    let site = match optional(object, "site").ok()? {
        None => None,
        Some(_) => Some(text(object, "site", 1, None)?.to_owned()),
    };
    let hosts = match optional(object, "hosts").ok()? {
        None => None,
        Some(value) => {
            let items = value.as_array()?;
            if items.is_empty() || items.len() > LOGIN_HOSTS_MAX {
                return None;
            }
            Some(
                items
                    .iter()
                    .map(|item| item.as_str().filter(|h| !h.is_empty()).map(str::to_owned))
                    .collect::<Option<Vec<_>>>()?,
            )
        }
    };
    let exact_host = match optional(object, "exactHost").ok()? {
        None => None,
        Some(value) => Some(value.as_bool()?),
    };
    let username = text(object, "username", 0, Some(LOGIN_FIELD_MAX))?;
    let password = text(object, "password", 1, Some(LOGIN_FIELD_MAX))?;
    let totp = match optional(object, "totp").ok()? {
        None => None,
        Some(value) => Some(Totp::parse(value)?),
    };
    Some(Login {
        id: id.to_owned(),
        site: site.unwrap_or_else(|| login_site(host)),
        hosts: hosts.unwrap_or_else(|| vec![host.to_owned()]),
        exact_host: exact_host.unwrap_or(false),
        username: username.to_owned(),
        password: Secret::new(password),
        totp,
        source: Source::parse(object.get("source")?)?,
        bots: Bots::from_value(object.get("bots")?)?,
        created_at: number(object, "createdAt")?,
        updated_at: number(object, "updatedAt")?,
        last_used_at: optional_number(object, "lastUsedAt").ok()?,
    })
}

fn parse_secret(value: &Value, member: bool) -> Option<StoredSecret> {
    let object = value.as_object()?;
    let stored = object.get("value")?.as_str()?;
    if stored.is_empty() || stored.len() > STORED_VAULT_VALUE_MAX_BYTES {
        return None;
    }
    let ref_only = match optional(object, "refOnly").ok()? {
        None => false,
        Some(Value::Bool(true)) => true,
        Some(_) => return None,
    };
    let person = if member {
        let person = object.get("person")?.as_str()?;
        let shaped = person.len() == 24
            && person.starts_with("p_")
            && person[2..]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if !shaped {
            return None;
        }
        Some(person.to_owned())
    } else {
        None
    };
    Some(StoredSecret {
        id: text(object, "id", 1, None)?.to_owned(),
        name: text(object, "name", 1, Some(VAULT_SECRET_NAME_MAX))?.to_owned(),
        value: Secret::new(stored),
        source: Source::parse(object.get("source")?)?,
        bots: Bots::from_value(object.get("bots")?)?,
        ref_only,
        created_at: number(object, "createdAt")?,
        updated_at: number(object, "updatedAt")?,
        last_used_at: optional_number(object, "lastUsedAt").ok()?,
        person,
    })
}

fn object_with(value: &Value, strings: &[&str], numbers: &[&str]) -> bool {
    value.as_object().is_some_and(|object| {
        strings.iter().all(|key| {
            object
                .get(*key)
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
        }) && numbers
            .iter()
            .all(|key| object.get(*key).is_some_and(Value::is_number))
    })
}

fn record_of(value: &Value, each: impl Fn(&Value) -> bool) -> bool {
    value
        .as_object()
        .is_some_and(|object| object.values().all(each))
}

/// Sections only Node's other features change; Rust keeps them whole, checked as Node's schema checks them.
const KEPT: [&str; 7] = [
    "onePassword",
    "bitwarden",
    "bitwardenSecrets",
    "onePasswordGrants",
    "onePasswordItemGrants",
    "mcpKeys",
    "github",
];

fn kept_valid(key: &str, value: &Value) -> bool {
    match key {
        "onePassword" => object_with(value, &["token"], &["connectedAt"]),
        "bitwarden" => object_with(
            value,
            &["serverUrl", "clientId", "clientSecret", "password"],
            &["connectedAt"],
        ),
        "bitwardenSecrets" => object_with(value, &["serverUrl", "accessToken"], &["connectedAt"]),
        "onePasswordGrants" | "onePasswordItemGrants" => {
            record_of(value, |bots| Bots::from_value(bots).is_some())
        }
        "mcpKeys" => record_of(value, |ids| {
            ids.as_array().is_some_and(|ids| {
                ids.iter()
                    .all(|id| id.as_str().is_some_and(|id| !id.is_empty()))
            })
        }),
        "github" => record_of(value, |saved| {
            object_with(saved, &["token"], &["savedAt"])
                && saved.get("login").is_some_and(Value::is_string)
        }),
        _ => false,
    }
}

#[derive(Clone, Debug, Default)]
struct Data {
    logins: Vec<Login>,
    /// `None` when the file has no `secrets` array, as Node keeps it.
    secrets: Option<Vec<StoredSecret>>,
    kept: Map<String, Value>,
}

fn version_one(object: &Map<String, Value>) -> bool {
    object.get("version").and_then(Value::as_f64) == Some(1.0)
}

fn parse_file(text: &str) -> Option<Data> {
    let value: Value = serde_json::from_str(text).ok()?;
    let object = value.as_object()?;
    if !version_one(object) {
        return None;
    }
    let logins = object
        .get("logins")?
        .as_array()?
        .iter()
        .map(parse_login)
        .collect::<Option<Vec<_>>>()?;
    let secrets = match optional(object, "secrets").ok()? {
        None => None,
        Some(value) => Some(
            value
                .as_array()?
                .iter()
                .map(|secret| parse_secret(secret, false))
                .collect::<Option<Vec<_>>>()?,
        ),
    };
    let mut kept = Map::new();
    for key in KEPT {
        if let Some(value) = optional(object, key).ok()? {
            if !kept_valid(key, value) {
                return None;
            }
            kept.insert(key.to_owned(), value.clone());
        }
    }
    Some(Data {
        logins,
        secrets,
        kept,
    })
}

fn parse_members(text: &str) -> Option<Vec<StoredSecret>> {
    let value: Value = serde_json::from_str(text).ok()?;
    let object = value.as_object()?;
    if !version_one(object) {
        return None;
    }
    object
        .get("secrets")?
        .as_array()?
        .iter()
        .map(|secret| parse_secret(secret, true))
        .collect()
}

/// A new login from Settings or a card.
#[derive(Clone, Debug)]
pub struct NewLogin {
    pub site: String,
    pub hosts: Vec<String>,
    pub exact_host: bool,
    pub username: String,
    pub password: Secret,
    pub totp: Option<Totp>,
    pub source: Source,
    pub bots: Bots,
}

#[derive(Clone, Debug, Default)]
pub struct LoginPatch {
    pub site: Option<String>,
    pub username: Option<String>,
    pub password: Option<Secret>,
    /// `Some(None)` removes the 2FA key.
    pub totp: Option<Option<Totp>>,
    pub bots: Option<Bots>,
    pub exact_host: Option<bool>,
}

#[derive(Clone, Debug)]
pub struct NewSecret {
    pub name: String,
    pub value: Secret,
    pub source: Source,
    pub bots: Bots,
    pub ref_only: bool,
    pub person: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct SecretPatch {
    pub name: Option<String>,
    pub value: Option<Secret>,
    pub bots: Option<Bots>,
}

pub enum Updated<T> {
    Done(T),
    Missing,
    /// The login would move onto a site where the same account is already saved.
    Taken,
}

/// The Vault as one request sees it: read whole, changed, then written whole.
pub struct Vault {
    data: Data,
    unreadable: Option<&'static str>,
}

fn check_new_value(value: &Secret) -> Result<(), VaultError> {
    if value.expose().len() > VAULT_VALUE_MAX_BYTES {
        Err(VaultError::TooLarge)
    } else {
        Ok(())
    }
}

/// The same account: one username on one site, unless either is kept to hosts the other does not share.
fn same_account(login: &Login, site: &str, hosts: &[String], exact: bool, username: &str) -> bool {
    if login.username.to_lowercase() != username.to_lowercase() || login.site != site {
        return false;
    }
    (!login.exact_host && !exact) || login.hosts.iter().any(|host| hosts.contains(host))
}

fn uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn read_key(files: &dyn VaultFiles) -> Option<String> {
    files
        .read(LOGINS_KEY_FILE)
        .ok()
        .flatten()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .and_then(|text| seal::key_of(&text).map(str::to_owned))
}

fn read_sealed(files: &dyn VaultFiles, name: &str) -> Option<String> {
    let bytes = files.read(name).ok().flatten()?;
    seal::open(&bytes, &read_key(files)?)
}

impl Vault {
    pub fn open(files: &dyn VaultFiles) -> Self {
        let mut unreadable = None;
        let mut data = Data::default();
        if files.exists(LOGINS_FILE) {
            match read_sealed(files, LOGINS_FILE).and_then(|text| parse_file(&text)) {
                Some(read) => data = read,
                None => unreadable = Some(LOGINS_FILE),
            }
        }
        if files.exists(MEMBER_SECRETS_FILE) {
            match read_sealed(files, MEMBER_SECRETS_FILE).and_then(|text| parse_members(&text)) {
                Some(members) if !members.is_empty() => {
                    data.secrets.get_or_insert_with(Vec::new).extend(members);
                }
                Some(_) => {}
                None => {
                    unreadable.get_or_insert(MEMBER_SECRETS_FILE);
                }
            }
        }
        Self { data, unreadable }
    }

    /// The file that exists but could not be opened, if any.
    pub fn unreadable(&self) -> Option<&'static str> {
        self.unreadable
    }

    fn key(files: &dyn VaultFiles) -> io::Result<String> {
        if let Some(key) = read_key(files) {
            return Ok(key);
        }
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(io::Error::other)?;
        let key: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        files.write(LOGINS_KEY_FILE, format!("{key}\n").as_bytes())?;
        Ok(key)
    }

    fn file_json(&self) -> String {
        let mut out = Map::new();
        out.insert("version".into(), 1.into());
        out.insert(
            "logins".into(),
            Value::Array(self.data.logins.iter().map(Login::to_disk).collect()),
        );
        if let Some(secrets) = &self.data.secrets {
            out.insert(
                "secrets".into(),
                Value::Array(
                    secrets
                        .iter()
                        .filter(|secret| secret.person.is_none())
                        .map(|secret| secret.to_disk(false))
                        .collect(),
                ),
            );
        }
        for key in KEPT {
            if let Some(value) = self.data.kept.get(key) {
                out.insert(key.to_owned(), value.clone());
            }
        }
        Value::Object(out).to_string()
    }

    fn members_json(&self) -> (usize, String) {
        let members: Vec<Value> = self
            .data
            .secrets
            .iter()
            .flatten()
            .filter(|secret| secret.person.is_some())
            .map(|secret| secret.to_disk(true))
            .collect();
        (
            members.len(),
            json!({ "version": 1, "secrets": members }).to_string(),
        )
    }

    pub fn save(&self, files: &dyn VaultFiles) -> Result<(), VaultError> {
        self.writable()?;
        let key = Self::key(files)?;
        files.write(LOGINS_FILE, &seal::seal(&self.file_json(), &key)?)?;
        let (count, members) = self.members_json();
        if count > 0 || files.exists(MEMBER_SECRETS_FILE) {
            files.write(MEMBER_SECRETS_FILE, &seal::seal(&members, &key)?)?;
        }
        Ok(())
    }

    fn writable(&self) -> Result<(), VaultError> {
        self.unreadable
            .map_or(Ok(()), |file| Err(VaultError::Unreadable(file)))
    }

    pub fn logins(&self) -> &[Login] {
        &self.data.logins
    }

    /// `list`: by site, then username.
    pub fn list(&self) -> Vec<Value> {
        let mut logins: Vec<&Login> = self.data.logins.iter().collect();
        logins.sort_by(|a, b| {
            locale_compare(&a.site, &b.site).then_with(|| locale_compare(&a.username, &b.username))
        });
        logins.into_iter().map(Login::summary).collect()
    }

    pub fn has_one_password(&self) -> bool {
        self.data.kept.contains_key("onePassword")
    }

    pub fn has_bitwarden(&self) -> bool {
        self.data.kept.contains_key("bitwarden")
    }

    pub fn has_bitwarden_secrets(&self) -> bool {
        self.data.kept.contains_key("bitwardenSecrets")
    }

    pub fn clear_one_password(&mut self) -> Result<(), VaultError> {
        self.writable()?;
        self.data.kept.remove("onePassword");
        Ok(())
    }

    fn grants_len(&self, key: &str) -> usize {
        self.data
            .kept
            .get(key)
            .and_then(Value::as_object)
            .map_or(0, Map::len)
    }

    fn set_item_grants(&mut self, grants: Map<String, Value>) {
        if grants.is_empty() {
            self.data.kept.remove("onePasswordItemGrants");
        } else {
            self.data
                .kept
                .insert("onePasswordItemGrants".into(), Value::Object(grants));
        }
    }

    /// `setItemGrants`: every 1Password item's own bots at once, or only those named when `keep`. Returns how many
    /// vault and item choices were held before.
    pub fn set_one_password_item_grants(
        &mut self,
        grants: Vec<(String, Bots)>,
        keep: bool,
    ) -> Result<usize, VaultError> {
        self.writable()?;
        let had = self.grants_len("onePasswordItemGrants") + self.grants_len("onePasswordGrants");
        let mut next = if keep {
            self.data
                .kept
                .get("onePasswordItemGrants")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default()
        } else {
            Map::new()
        };
        for (key, bots) in grants {
            next.insert(key, bots.to_value());
        }
        self.set_item_grants(next);
        Ok(had)
    }

    /// `setOnePasswordItemGrant(key, null)`: the item goes back to its vault's choice.
    pub fn clear_one_password_item_grant(&mut self, key: &str) -> Result<(), VaultError> {
        self.writable()?;
        let mut next = self
            .data
            .kept
            .get("onePasswordItemGrants")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        next.remove(key);
        self.set_item_grants(next);
        Ok(())
    }

    /// The same account saved again replaces its password, adds its sign-in hosts and widens who may use it.
    pub fn create_login(&mut self, input: NewLogin, now_ms: u64) -> Result<Value, VaultError> {
        self.writable()?;
        let at = Number::from(now_ms);
        let found = self.data.logins.iter_mut().find(|login| {
            same_account(
                login,
                &input.site,
                &input.hosts,
                input.exact_host,
                &input.username,
            )
        });
        if let Some(same) = found {
            same.bots = match (&same.bots, &input.bots) {
                (Bots::All, _) | (_, Bots::All) => Bots::All,
                (Bots::Some(a), Bots::Some(b)) => {
                    let mut ids = a.clone();
                    for id in b {
                        if !ids.contains(id) {
                            ids.push(id.clone());
                        }
                    }
                    Bots::Some(ids)
                }
            };
            same.username = input.username;
            same.password = input.password;
            same.updated_at = at;
            for host in input.hosts {
                if !same.hosts.contains(&host) {
                    same.hosts.push(host);
                }
            }
            same.hosts.truncate(LOGIN_HOSTS_MAX);
            same.exact_host = same.exact_host || input.exact_host;
            if input.totp.is_some() {
                same.totp = input.totp;
            }
            return Ok(same.summary());
        }
        let mut hosts = input.hosts;
        hosts.truncate(LOGIN_HOSTS_MAX);
        let login = Login {
            id: uuid(),
            site: input.site,
            hosts,
            exact_host: input.exact_host,
            username: input.username,
            password: input.password,
            totp: input.totp,
            source: input.source,
            bots: input.bots,
            created_at: at.clone(),
            updated_at: at,
            last_used_at: None,
        };
        let summary = login.summary();
        self.data.logins.push(login);
        Ok(summary)
    }

    pub fn update_login(
        &mut self,
        id: &str,
        patch: LoginPatch,
        now_ms: u64,
    ) -> Result<Updated<Value>, VaultError> {
        let Some(index) = self.data.logins.iter().position(|login| login.id == id) else {
            return Ok(Updated::Missing);
        };
        self.writable()?;
        let mut next = self.data.logins[index].clone();
        let moved = patch
            .site
            .as_ref()
            .is_some_and(|site| !next.hosts.contains(site));
        if moved {
            let (site, hosts, exact) = login_place(
                patch.site.as_deref().unwrap_or_default(),
                &[],
                next.exact_host,
            );
            next.site = site;
            next.hosts = hosts;
            next.exact_host = exact;
        }
        if let Some(username) = patch.username {
            next.username = username;
        }
        if let Some(password) = patch.password {
            next.password = password;
        }
        if let Some(bots) = patch.bots {
            next.bots = bots;
        }
        if let Some(exact) = patch.exact_host {
            next.exact_host = exact;
        }
        next.updated_at = Number::from(now_ms);
        match patch.totp {
            Some(None) => next.totp = None,
            Some(Some(totp)) => next.totp = Some(totp),
            None => {}
        }
        let taken = moved
            && self.data.logins.iter().any(|login| {
                login.id != id
                    && same_account(
                        login,
                        &next.site,
                        &next.hosts,
                        next.exact_host,
                        &next.username,
                    )
            });
        if taken {
            return Ok(Updated::Taken);
        }
        let summary = next.summary();
        self.data.logins[index] = next;
        Ok(Updated::Done(summary))
    }

    pub fn remove_login(&mut self, id: &str) -> Result<bool, VaultError> {
        if !self.data.logins.iter().any(|login| login.id == id) {
            return Ok(false);
        }
        self.writable()?;
        self.data.logins.retain(|login| login.id != id);
        Ok(true)
    }

    pub fn secret(&self, id: &str) -> Option<&StoredSecret> {
        self.data
            .secrets
            .iter()
            .flatten()
            .find(|secret| secret.id == id)
    }

    /// `listSecrets`: by name, never a value.
    pub fn list_secrets(&self, reader: &Reader) -> Vec<Value> {
        let mut secrets: Vec<&StoredSecret> = self
            .data
            .secrets
            .iter()
            .flatten()
            .filter(|secret| secret.readable(reader))
            .collect();
        secrets.sort_by(|a, b| locale_compare(&a.name, &b.name));
        secrets.into_iter().map(StoredSecret::summary).collect()
    }

    /// `usableSecret`: the person's own before the team's, then one kept to some bots, then the newest.
    pub fn usable_secret(
        &self,
        name: &str,
        bot: &str,
        file: bool,
        reader: &Reader,
    ) -> Option<&StoredSecret> {
        let key = name_key(name);
        let mut matches: Vec<&StoredSecret> = self
            .data
            .secrets
            .iter()
            .flatten()
            .filter(|secret| {
                name_key(&secret.name) == key
                    && secret.bots.usable_by(&[bot])
                    && secret.readable(reader)
                    && (!file || !secret.ref_only)
            })
            .collect();
        matches.sort_by(|a, b| {
            b.person
                .is_some()
                .cmp(&a.person.is_some())
                .then_with(|| (b.bots != Bots::All).cmp(&(a.bots != Bots::All)))
                .then_with(|| {
                    let newer = b.updated_at.as_f64().unwrap_or(0.0);
                    let older = a.updated_at.as_f64().unwrap_or(0.0);
                    newer.total_cmp(&older)
                })
        });
        matches.into_iter().next()
    }

    /// `secretNamesFor`.
    pub fn secret_names_for(&self, bot: &str, reader: &Reader) -> Vec<Value> {
        self.data
            .secrets
            .iter()
            .flatten()
            .filter(|secret| secret.bots.usable_by(&[bot]) && secret.readable(reader))
            .map(|secret| {
                if secret.ref_only {
                    json!({ "name": secret.name, "refOnly": true })
                } else {
                    json!({ "name": secret.name })
                }
            })
            .collect()
    }

    /// The same name saved again for the same bots and the same person replaces its value.
    /// Also returns the id of a secret whose value changed.
    pub fn save_secret(
        &mut self,
        input: NewSecret,
        now_ms: u64,
    ) -> Result<(Value, Option<String>), VaultError> {
        check_new_value(&input.value)?;
        self.writable()?;
        let at = Number::from(now_ms);
        let key = name_key(&input.name);
        let secrets = self.data.secrets.get_or_insert_with(Vec::new);
        if let Some(same) = secrets.iter_mut().find(|secret| {
            name_key(&secret.name) == key
                && secret.bots.same(&input.bots)
                && secret.person == input.person
        }) {
            same.value = input.value;
            same.updated_at = at;
            same.ref_only = input.ref_only;
            return Ok((same.summary(), Some(same.id.clone())));
        }
        let secret = StoredSecret {
            id: uuid(),
            name: input.name,
            value: input.value,
            source: input.source,
            bots: input.bots,
            ref_only: input.ref_only,
            created_at: at.clone(),
            updated_at: at,
            last_used_at: None,
            person: input.person,
        };
        let summary = secret.summary();
        secrets.push(secret);
        Ok((summary, None))
    }

    /// A secret arriving from this person's other computer under its id there; never a member's own.
    pub fn receive_secret(
        &mut self,
        id: &str,
        input: NewSecret,
        now_ms: u64,
    ) -> Result<Option<Value>, VaultError> {
        let current = self.secret(id).cloned();
        if current
            .as_ref()
            .is_some_and(|secret| secret.person.is_some())
        {
            return Ok(None);
        }
        check_new_value(&input.value)?;
        self.writable()?;
        let at = Number::from(now_ms);
        let received = StoredSecret {
            id: id.to_owned(),
            name: input.name,
            value: input.value,
            source: input.source,
            bots: input.bots,
            ref_only: input.ref_only,
            created_at: current
                .as_ref()
                .map_or_else(|| at.clone(), |c| c.created_at.clone()),
            updated_at: at,
            last_used_at: current.as_ref().and_then(|c| c.last_used_at.clone()),
            person: None,
        };
        let summary = received.summary();
        let secrets = self.data.secrets.get_or_insert_with(Vec::new);
        match secrets.iter_mut().find(|secret| secret.id == id) {
            Some(slot) => *slot = received,
            None => secrets.push(received),
        }
        Ok(Some(summary))
    }

    pub fn update_secret(
        &mut self,
        id: &str,
        patch: SecretPatch,
        now_ms: u64,
    ) -> Result<Option<Value>, VaultError> {
        if self.secret(id).is_none() {
            return Ok(None);
        }
        if let Some(value) = &patch.value {
            check_new_value(value)?;
        }
        self.writable()?;
        let Some(secret) = self
            .data
            .secrets
            .iter_mut()
            .flatten()
            .find(|secret| secret.id == id)
        else {
            return Ok(None);
        };
        if let Some(name) = patch.name {
            secret.name = name;
        }
        if let Some(value) = patch.value {
            secret.value = value;
        }
        if let Some(bots) = patch.bots {
            secret.bots = bots;
        }
        secret.updated_at = Number::from(now_ms);
        Ok(Some(secret.summary()))
    }

    pub fn remove_secret(&mut self, id: &str) -> Result<bool, VaultError> {
        if self.secret(id).is_none() {
            return Ok(false);
        }
        self.writable()?;
        if let Some(secrets) = &mut self.data.secrets {
            secrets.retain(|secret| secret.id != id);
        }
        Ok(true)
    }

    /// `serversUsingKey`: the MCP servers given this item's `vault:<id>`.
    pub fn servers_using_key(&self, id: &str) -> Vec<String> {
        self.data
            .kept
            .get("mcpKeys")
            .and_then(Value::as_object)
            .map(|keys| {
                keys.iter()
                    .filter(|(_, ids)| {
                        ids.as_array()
                            .is_some_and(|ids| ids.iter().any(|item| item == id))
                    })
                    .map(|(server, _)| server.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// `secretValuesFor`: the values that may appear in `bot`'s text; without a bot, every saved value.
    pub fn secret_values_for(&self, bot: Option<&str>) -> Vec<Secret> {
        let kept = &self.data.kept;
        let field = |section: &str, key: &str| {
            kept.get(section)
                .and_then(|value| value.get(key))
                .and_then(Value::as_str)
                .map(Secret::new)
        };
        let mut values: Vec<Secret> = kept
            .get("github")
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(|saved| saved.values())
            .filter_map(|saved| saved.get("token").and_then(Value::as_str).map(Secret::new))
            .collect();
        for login in self
            .data
            .logins
            .iter()
            .filter(|login| login.bots.visible_to(bot))
        {
            values.push(login.password.clone());
            if let Some(totp) = &login.totp {
                values.push(totp.secret.clone());
            }
        }
        values.extend(field("onePassword", "token"));
        values.extend(field("bitwarden", "clientSecret"));
        values.extend(field("bitwarden", "password"));
        values.extend(field("bitwardenSecrets", "accessToken"));
        values.extend(
            self.data
                .secrets
                .iter()
                .flatten()
                .filter(|secret| secret.bots.visible_to(bot))
                .map(|secret| secret.value.clone()),
        );
        values
    }

    /// Masks every saved value `bot` may see in `text` (every value without a bot).
    pub fn scrub(&self, text: &str, bot: Option<&str>) -> String {
        let forms: Vec<String> = self
            .secret_values_for(bot)
            .iter()
            .flat_map(|value| secret_forms(value.expose()))
            .collect();
        super::forms::mask(text, &forms)
    }
}

impl fmt::Debug for Vault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Vault")
            .field("logins", &self.data.logins.len())
            .field("secrets", &self.data.secrets.as_ref().map_or(0, Vec::len))
            .field("unreadable", &self.unreadable)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::path::PathBuf;

    struct Dir(PathBuf);

    impl VaultFiles for Dir {
        fn read(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
            match std::fs::read(self.0.join(name)) {
                Ok(bytes) => Ok(Some(bytes)),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(error),
            }
        }
        fn exists(&self, name: &str) -> bool {
            self.0.join(name).exists()
        }
        fn write(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
            use std::io::Write;
            let temp = self.0.join(format!(".{name}.tmp"));
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temp)?;
            file.write_all(bytes)?;
            std::fs::rename(temp, self.0.join(name))
        }
    }

    #[derive(Default)]
    struct Memory(RefCell<BTreeMap<String, Vec<u8>>>);

    impl VaultFiles for Memory {
        fn read(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
            Ok(self.0.borrow().get(name).cloned())
        }
        fn exists(&self, name: &str) -> bool {
            self.0.borrow().contains_key(name)
        }
        fn write(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
            self.0.borrow_mut().insert(name.to_owned(), bytes.to_vec());
            Ok(())
        }
    }

    const FAKE: &str = "fake-stripe-key-0123456789";

    fn new_secret(name: &str, value: &str, bots: Bots) -> NewSecret {
        NewSecret {
            name: name.into(),
            value: Secret::new(value),
            source: Source::Settings,
            bots,
            ref_only: false,
            person: None,
        }
    }

    #[test]
    fn saves_sealed_and_reads_back_with_owner_only_files() {
        let dir = tempfile::tempdir().unwrap();
        let files = Dir(dir.path().to_path_buf());
        let mut vault = Vault::open(&files);
        let (summary, replaced) = vault
            .save_secret(new_secret("Stripe key", FAKE, Bots::All), 1_000)
            .unwrap();
        assert!(replaced.is_none());
        assert!(!summary.to_string().contains(FAKE));
        vault.save(&files).unwrap();
        for name in [LOGINS_FILE, LOGINS_KEY_FILE] {
            let mode = std::fs::metadata(dir.path().join(name))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "{name}");
        }
        let sealed = std::fs::read(dir.path().join(LOGINS_FILE)).unwrap();
        assert!(!String::from_utf8_lossy(&sealed).contains(FAKE));
        let again = Vault::open(&files);
        assert_eq!(again.list_secrets(&TEAM_READER).len(), 1);
        let id = summary["id"].as_str().unwrap();
        assert_eq!(again.secret(id).unwrap().value.expose(), FAKE);
        assert!(!dir.path().join(MEMBER_SECRETS_FILE).exists());
    }

    #[test]
    fn reads_a_file_in_nodes_shape_and_keeps_its_other_sections() {
        let files = Memory::default();
        let key = "ab".repeat(32);
        files
            .write(LOGINS_KEY_FILE, format!("{key}\n").as_bytes())
            .unwrap();
        let node = json!({
            "version": 1,
            "logins": [{ "id": "l1", "host": "accounts.example.com", "username": "u", "password": "fake-pw-1",
                "source": "settings", "bots": "all", "createdAt": 1, "updatedAt": 2 }],
            "secrets": [{ "id": "s1", "name": "CRM token", "value": "fake-crm-1234", "source": "card",
                "bots": ["sales"], "refOnly": true, "createdAt": 1, "updatedAt": 2 }],
            "mcpKeys": { "crm": ["s1"] },
            "onePassword": { "token": "ops_fake", "connectedAt": 3 }
        });
        files
            .write(LOGINS_FILE, &seal::seal(&node.to_string(), &key).unwrap())
            .unwrap();
        let vault = Vault::open(&files);
        assert_eq!(vault.unreadable(), None);
        let login = &vault.logins()[0];
        assert_eq!(login.hosts, vec!["accounts.example.com".to_owned()]);
        assert_eq!(login.site, "example.com");
        assert!(!login.exact_host);
        assert_eq!(vault.servers_using_key("s1"), vec!["crm".to_owned()]);
        assert!(vault.has_one_password());
        assert!(
            vault
                .usable_secret("crm-token", "sales", false, &TEAM_READER)
                .is_some()
        );
        assert!(
            vault
                .usable_secret("crm token", "sales", true, &TEAM_READER)
                .is_none()
        );
        assert!(
            vault
                .usable_secret("crm token", "support", false, &TEAM_READER)
                .is_none()
        );
        vault.save(&files).unwrap();
        let text = seal::open(&files.read(LOGINS_FILE).unwrap().unwrap(), &key).unwrap();
        let written: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(written["mcpKeys"], json!({ "crm": ["s1"] }));
        assert_eq!(written["onePassword"]["token"], "ops_fake");
        assert_eq!(written["logins"][0]["host"], "accounts.example.com");
        assert_eq!(written["logins"][0]["site"], "example.com");
        assert_eq!(written["secrets"][0]["refOnly"], true);
    }

    #[test]
    fn never_writes_over_an_unreadable_file() {
        let files = Memory::default();
        let original = b"not sealed at all, but longer than 29 bytes".to_vec();
        files
            .write(LOGINS_KEY_FILE, "cd".repeat(32).as_bytes())
            .unwrap();
        files.write(LOGINS_FILE, &original).unwrap();
        let mut vault = Vault::open(&files);
        assert_eq!(vault.unreadable(), Some(LOGINS_FILE));
        assert!(vault.list_secrets(&TEAM_READER).is_empty());
        let refused = vault
            .save_secret(new_secret("x", FAKE, Bots::All), 1)
            .unwrap_err();
        assert!(matches!(refused, VaultError::Unreadable(LOGINS_FILE)));
        assert!(!refused.to_string().contains(FAKE));
        assert!(vault.save(&files).is_err());
        assert_eq!(files.read(LOGINS_FILE).unwrap().unwrap(), original);
    }

    #[test]
    fn a_missing_key_or_a_bad_schema_is_unreadable() {
        let files = Memory::default();
        let key = "ef".repeat(32);
        files
            .write(
                LOGINS_FILE,
                &seal::seal("{\"version\":1,\"logins\":[]}", &key).unwrap(),
            )
            .unwrap();
        assert_eq!(Vault::open(&files).unreadable(), Some(LOGINS_FILE));
        files.write(LOGINS_KEY_FILE, key.as_bytes()).unwrap();
        assert_eq!(Vault::open(&files).unreadable(), None);
        for bad in [
            json!({ "version": 2, "logins": [] }),
            json!({ "version": 1, "logins": [], "secrets": null }),
            json!({ "version": 1, "logins": [], "onePassword": { "token": "", "connectedAt": 1 } }),
            json!({ "version": 1, "logins": [{ "id": "l", "host": "h", "username": "u", "password": "",
                "source": "settings", "bots": "all", "createdAt": 1, "updatedAt": 1 }] }),
        ] {
            files
                .write(LOGINS_FILE, &seal::seal(&bad.to_string(), &key).unwrap())
                .unwrap();
            assert_eq!(Vault::open(&files).unreadable(), Some(LOGINS_FILE), "{bad}");
        }
    }

    #[test]
    fn the_same_name_for_the_same_bots_replaces() {
        let files = Memory::default();
        let mut vault = Vault::open(&files);
        let (first, _) = vault
            .save_secret(new_secret("API key", "fake-one-1", Bots::All), 1)
            .unwrap();
        let (second, replaced) = vault
            .save_secret(new_secret("api-key", "fake-two-2", Bots::All), 2)
            .unwrap();
        assert_eq!(first["id"], second["id"]);
        assert_eq!(replaced.as_deref(), first["id"].as_str());
        let (third, _) = vault
            .save_secret(
                new_secret("api key", "fake-three", Bots::Some(vec!["b".into()])),
                3,
            )
            .unwrap();
        assert_ne!(third["id"], first["id"]);
        assert_eq!(vault.list_secrets(&TEAM_READER).len(), 2);
    }

    #[test]
    fn a_members_secret_stays_theirs() {
        let files = Memory::default();
        let mut vault = Vault::open(&files);
        let person = "p_aaaaaaaaaaaaaaaaaaaaaa".to_owned();
        let mut own = new_secret("Mine", "fake-member-1", Bots::All);
        own.person = Some(person.clone());
        vault.save_secret(own, 1).unwrap();
        vault.save(&files).unwrap();
        assert!(files.exists(MEMBER_SECRETS_FILE));
        let vault = Vault::open(&files);
        assert!(vault.list_secrets(&TEAM_READER).is_empty());
        let member = Reader {
            person: Some(person),
            team: false,
        };
        assert_eq!(vault.list_secrets(&member).len(), 1);
    }

    #[test]
    fn scrub_masks_only_what_a_bot_may_see() {
        let files = Memory::default();
        let mut vault = Vault::open(&files);
        vault
            .save_secret(
                new_secret(
                    "Sales",
                    "fake-sales-token",
                    Bots::Some(vec!["sales".into()]),
                ),
                1,
            )
            .unwrap();
        let text = "token fake-sales-token here";
        assert!(
            !vault
                .scrub(text, Some("sales"))
                .contains("fake-sales-token")
        );
        assert!(
            !vault
                .scrub(text, Some("sales--room-x"))
                .contains("fake-sales-token")
        );
        assert!(!vault.scrub(text, None).contains("fake-sales-token"));
        assert_eq!(vault.scrub(text, Some("support")), text);
        assert!(!format!("{vault:?}").contains("fake-sales-token"));
    }

    #[test]
    fn logins_merge_the_same_account_and_refuse_a_taken_move() {
        let files = Memory::default();
        let mut vault = Vault::open(&files);
        let login = |host: &str, user: &str, bots: Bots| NewLogin {
            site: host.into(),
            hosts: vec![host.into()],
            exact_host: false,
            username: user.into(),
            password: Secret::new("fake-pass"),
            totp: None,
            source: Source::Settings,
            bots,
        };
        let a = vault
            .create_login(login("example.com", "Me", Bots::Some(vec!["a".into()])), 1)
            .unwrap();
        let b = vault
            .create_login(login("example.com", "me", Bots::Some(vec!["b".into()])), 2)
            .unwrap();
        assert_eq!(a["id"], b["id"]);
        assert_eq!(b["bots"], json!(["a", "b"]));
        assert!(!b.to_string().contains("fake-pass"));
        vault
            .create_login(login("example.org", "me", Bots::All), 3)
            .unwrap();
        let id = a["id"].as_str().unwrap();
        let moved = vault
            .update_login(
                id,
                LoginPatch {
                    site: Some("example.org".into()),
                    ..Default::default()
                },
                4,
            )
            .unwrap();
        assert!(matches!(moved, Updated::Taken));
        assert!(vault.remove_login(id).unwrap());
        assert!(!vault.remove_login(id).unwrap());
    }

    #[test]
    fn a_value_too_large_is_refused() {
        let files = Memory::default();
        let mut vault = Vault::open(&files);
        let big = "x".repeat(VAULT_VALUE_MAX_BYTES + 1);
        assert!(matches!(
            vault.save_secret(new_secret("big", &big, Bots::All), 1),
            Err(VaultError::TooLarge)
        ));
    }
}
