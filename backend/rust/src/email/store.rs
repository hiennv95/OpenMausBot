//! The mailboxes file as pinned Node server/email/store.ts keeps it: `email.json.enc` sealed with AES-256-GCM under
//! SHA-256 of the hex text in `email-key` (a 0600 file beside it), nonce then ciphertext then tag, so either backend opens
//! the other's file.
//!
//! Security invariant: no answer, log or `Debug` output carries a password.
use crate::json_input;
use base64::Engine;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::fmt;

pub const EMAIL_FILE: &str = "email.json.enc";
pub const EMAIL_KEY_FILE: &str = "email-key";
pub const MAX_EMAIL_ACCOUNTS: usize = 10;
pub const READ_ONLY_PROBLEM: &str = "Reading works.";

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Server {
    pub host: String,
    pub port: u16,
    pub secure: bool,
}

#[derive(Clone, PartialEq)]
pub struct Account {
    pub address: String,
    pub username: String,
    pub password: String,
    pub imap: Server,
    pub smtp: Option<Server>,
    pub smtp_username: Option<String>,
    pub smtp_password: Option<String>,
    pub connected_at: f64,
    pub problem: Option<String>,
    pub sending_problem: Option<String>,
    pub smtp_tried: Option<Server>,
}

impl fmt::Debug for Account {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Account")
            .field("address", &self.address)
            .field("username", &self.username)
            .field("imap", &self.imap)
            .field("smtp", &self.smtp)
            .field("smtp_username", &self.smtp_username)
            .field("connected_at", &self.connected_at)
            .field("problem", &self.problem)
            .field("sending_problem", &self.sending_problem)
            .field("smtp_tried", &self.smtp_tried)
            .finish_non_exhaustive()
    }
}

/// `String.prototype.length`, which zod's `min`/`max` count.
pub fn js_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn text_in(value: Option<&Value>, min: usize, max: usize) -> Option<String> {
    let text = value?.as_str()?;
    (min..=max).contains(&js_len(text)).then(|| text.to_owned())
}

fn optional_text(
    map: &Map<String, Value>,
    key: &str,
    min: usize,
    max: usize,
) -> Result<Option<String>, ()> {
    match map.get(key) {
        None => Ok(None),
        some => text_in(some, min, max).map(Some).ok_or(()),
    }
}

/// zod `z.number().int().min(1).max(65_535)`.
pub fn port_of(value: &Value) -> Option<u16> {
    let n = value.as_f64()?;
    (n.fract() == 0.0 && (1.0..=65_535.0).contains(&n)).then_some(n as u16)
}

fn server_of(value: Option<&Value>) -> Option<Server> {
    let map = value?.as_object()?;
    Some(Server {
        host: text_in(map.get("host"), 1, 253)?,
        port: port_of(map.get("port")?)?,
        secure: map.get("secure")?.as_bool()?,
    })
}

fn optional_server(map: &Map<String, Value>, key: &str) -> Result<Option<Server>, ()> {
    match map.get(key) {
        None => Ok(None),
        some => server_of(some).map(Some).ok_or(()),
    }
}

/// `accountSchema.safeParse`: keys it does not name are dropped, as zod's default object does.
fn account_of(value: &Value) -> Option<Account> {
    let map = value.as_object()?;
    Some(Account {
        address: text_in(map.get("address"), 3, 320)?,
        username: text_in(map.get("username"), 1, 320)?,
        password: text_in(map.get("password"), 1, 4_096)?,
        imap: server_of(map.get("imap"))?,
        smtp: optional_server(map, "smtp").ok()?,
        smtp_username: optional_text(map, "smtpUsername", 1, 320).ok()?,
        smtp_password: optional_text(map, "smtpPassword", 1, 4_096).ok()?,
        connected_at: map.get("connectedAt")?.as_f64()?,
        problem: optional_text(map, "problem", 0, 400).ok()?,
        sending_problem: optional_text(map, "sendingProblem", 0, 400).ok()?,
        smtp_tried: optional_server(map, "smtpTried").ok()?,
    })
}

fn without_read_only_problem(mut account: Account) -> Account {
    if account.smtp.is_none()
        && account
            .problem
            .as_deref()
            .is_some_and(|problem| problem.starts_with(READ_ONLY_PROBLEM))
    {
        account.problem = None;
    }
    account
}

/// `parseEmailAccount`: a mailbox from anywhere else (one moved from the person's computer), or none.
pub fn parse_account(value: &Value) -> Option<Account> {
    account_of(value).map(without_read_only_problem)
}

fn server_value(server: &Server) -> Value {
    let mut map = Map::new();
    map.insert("host".into(), server.host.clone().into());
    map.insert("port".into(), server.port.into());
    map.insert("secure".into(), server.secure.into());
    Value::Object(map)
}

/// The account in `accountSchema`'s key order, as zod's parse writes it.
fn account_value(account: &Account) -> Value {
    let mut map = Map::new();
    map.insert("address".into(), account.address.clone().into());
    map.insert("username".into(), account.username.clone().into());
    map.insert("password".into(), account.password.clone().into());
    map.insert("imap".into(), server_value(&account.imap));
    if let Some(smtp) = &account.smtp {
        map.insert("smtp".into(), server_value(smtp));
    }
    if let Some(name) = &account.smtp_username {
        map.insert("smtpUsername".into(), name.clone().into());
    }
    if let Some(password) = &account.smtp_password {
        map.insert("smtpPassword".into(), password.clone().into());
    }
    map.insert(
        "connectedAt".into(),
        crate::routines::js_json_number(account.connected_at),
    );
    if let Some(problem) = &account.problem {
        map.insert("problem".into(), problem.clone().into());
    }
    if let Some(problem) = &account.sending_problem {
        map.insert("sendingProblem".into(), problem.clone().into());
    }
    if let Some(tried) = &account.smtp_tried {
        map.insert("smtpTried".into(), server_value(tried));
    }
    Value::Object(map)
}

/// The key file's text when it holds a key: 64 lowercase hex digits, surrounding whitespace allowed.
pub fn key_from_file(text: &str) -> Option<String> {
    let key = crate::js_data::trim(text);
    (key.len() == 64 && key.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .then(|| key.to_owned())
}

/// What `randomBytes(32).toString("hex")` writes, with Node's trailing newline.
pub fn key_file_text(random: &[u8; 32]) -> String {
    let mut text: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    text.push('\n');
    text
}

fn cipher_key(key: &str) -> [u8; 32] {
    Sha256::digest(key.as_bytes()).into()
}

fn seal(text: &str, key: &str, nonce: &[u8; 12]) -> Vec<u8> {
    let sealed = crate::webhooks::seal::seal(&cipher_key(key), nonce, text);
    base64::engine::general_purpose::STANDARD
        .decode(sealed)
        .expect("our own base64")
}

fn open(data: &[u8], key: &str) -> Option<String> {
    if data.len() < 29 {
        return None;
    }
    let text = base64::engine::general_purpose::STANDARD.encode(data);
    crate::webhooks::seal::unseal(&cipher_key(key), &text)
}

/// The mailboxes, as the store file holds them.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Accounts(pub Vec<Account>);

/// Whether a file was there and could not be opened; Node then warns once and starts empty.
#[derive(Debug, PartialEq, Eq)]
pub enum Opened {
    Empty,
    Read,
    Unreadable,
}

fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

impl Accounts {
    /// `EmailStore.read`: a file that is missing its key, does not open, or does not match the schema is no mailboxes.
    pub fn open(sealed: Option<&[u8]>, key_text: Option<&str>) -> (Self, Opened) {
        let Some(sealed) = sealed else {
            return (Self::default(), Opened::Empty);
        };
        let parsed = key_text
            .and_then(key_from_file)
            .and_then(|key| open(sealed, &key))
            .and_then(|text| json_input::from_str::<Value>(&text).ok())
            .and_then(|file| {
                let map = file.as_object()?;
                if map.get("version")?.as_f64()? != 1.0 {
                    return None;
                }
                let list = map.get("accounts")?.as_array()?;
                if list.len() > MAX_EMAIL_ACCOUNTS {
                    return None;
                }
                list.iter().map(account_of).collect::<Option<Vec<_>>>()
            });
        match parsed {
            Some(list) => (
                Self(list.into_iter().map(without_read_only_problem).collect()),
                Opened::Read,
            ),
            None => (Self::default(), Opened::Unreadable),
        }
    }

    /// `JSON.stringify(fileSchema.parse(...))`.
    pub fn file_text(&self) -> String {
        let accounts: Vec<Value> = self.0.iter().map(account_value).collect();
        let mut map = Map::new();
        map.insert("version".into(), 1.into());
        map.insert("accounts".into(), Value::Array(accounts));
        Value::Object(map).to_string()
    }

    pub fn sealed(&self, key: &str, nonce: &[u8; 12]) -> Vec<u8> {
        seal(&self.file_text(), key, nonce)
    }

    pub fn get(&self, address: &str) -> Option<&Account> {
        self.0
            .iter()
            .find(|account| same(&account.address, address))
    }

    /// Adds a mailbox, or replaces the one at that address, which goes to the end as Node's filter-then-append does.
    pub fn put(&mut self, account: Account) {
        self.0
            .retain(|other| !same(&other.address, &account.address));
        self.0.push(account);
    }

    pub fn remove(&mut self, address: &str) -> bool {
        let before = self.0.len();
        self.0.retain(|account| !same(&account.address, address));
        self.0.len() != before
    }

    /// `markProblem`: only while the password that failed is still the saved one. True when it changed anything.
    pub fn mark_problem(&mut self, address: &str, password: &str, problem: Option<&str>) -> bool {
        let Some(current) = self.get(address) else {
            return false;
        };
        if current.password != password || current.problem.as_deref() == problem {
            return false;
        }
        let mut next = current.clone();
        next.problem = problem.map(str::to_owned);
        self.put(next);
        true
    }

    /// `markSendingProblem`: only while the outgoing server and its password are still the ones that failed.
    pub fn mark_sending_problem(&mut self, failed: &Account, problem: &str) -> bool {
        let Some(current) = self.get(&failed.address) else {
            return false;
        };
        let place = |server: &Option<Server>| server.as_ref().map(|s| (s.host.clone(), s.port));
        if current.password != failed.password
            || current.smtp_password != failed.smtp_password
            || place(&current.smtp) != place(&failed.smtp)
            || current.sending_problem.as_deref() == Some(problem)
        {
            return false;
        }
        let mut next = current.clone();
        next.sending_problem = Some(problem.to_owned());
        self.put(next);
        true
    }

    /// The passwords, for secret redaction.
    pub fn secret_values(&self) -> Vec<String> {
        self.0
            .iter()
            .flat_map(|account| {
                std::iter::once(account.password.clone()).chain(account.smtp_password.clone())
            })
            .collect()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    pub(crate) fn account(address: &str) -> Account {
        Account {
            address: address.into(),
            username: address.into(),
            password: "fake-pass-1".into(),
            imap: Server {
                host: "imap.shop.example".into(),
                port: 993,
                secure: true,
            },
            smtp: Some(Server {
                host: "smtp.shop.example".into(),
                port: 587,
                secure: false,
            }),
            smtp_username: None,
            smtp_password: None,
            connected_at: 1_700_000_000_000.0,
            problem: None,
            sending_problem: None,
            smtp_tried: None,
        }
    }

    const KEY: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

    #[test]
    fn a_sealed_file_opens_with_its_key_and_keeps_the_schema_order() {
        let mut accounts = Accounts::default();
        accounts.put(account("ann@shop.example"));
        let sealed = accounts.sealed(KEY, &[3; 12]);
        let (opened, how) = Accounts::open(Some(&sealed), Some(&format!("{KEY}\n")));
        assert_eq!(how, Opened::Read);
        assert_eq!(opened, accounts);
        assert!(accounts.file_text().starts_with(
            r#"{"version":1,"accounts":[{"address":"ann@shop.example","username":"ann@shop.example","password":"fake-pass-1","imap":{"host":"imap.shop.example","port":993,"secure":true},"smtp":"#
        ));
        let (other, how) = Accounts::open(Some(&sealed), Some(&"1".repeat(64)));
        assert_eq!((other, how), (Accounts::default(), Opened::Unreadable));
        assert_eq!(Accounts::open(Some(&sealed), None).1, Opened::Unreadable);
        assert_eq!(Accounts::open(None, Some(KEY)).1, Opened::Empty);
    }

    #[test]
    fn a_debug_print_never_shows_a_password() {
        let mut one = account("ann@shop.example");
        one.smtp_password = Some("fake-smtp-pass".into());
        let shown = format!("{one:?}");
        assert!(!shown.contains("fake-pass-1") && !shown.contains("fake-smtp-pass"));
    }

    #[test]
    fn parsing_drops_unknown_keys_refuses_wrong_types_and_drops_a_read_only_problem() {
        let value = json!({
            "address": "ann@shop.example", "username": "ann", "password": "p", "extra": 1,
            "imap": { "host": "imap.shop.example", "port": 993.0, "secure": true },
            "connectedAt": 5, "problem": "Reading works. Sending does not."
        });
        let parsed = parse_account(&value).expect("parses");
        assert_eq!(parsed.problem, None);
        assert_eq!(parsed.imap.port, 993);
        assert!(parse_account(&json!({ "address": "ann@shop.example" })).is_none());
        let mut bad = value.clone();
        bad["smtp"] = Value::Null;
        assert!(parse_account(&bad).is_none());
        bad["smtp"] = json!({ "host": "h", "port": 70000, "secure": true });
        assert!(parse_account(&bad).is_none());
    }

    #[test]
    fn put_replaces_by_address_ignoring_case_and_marks_follow_the_failed_password_only() {
        let mut accounts = Accounts::default();
        accounts.put(account("ann@shop.example"));
        accounts.put(account("bob@shop.example"));
        accounts.put(account("ANN@shop.example"));
        let order: Vec<_> = accounts.0.iter().map(|a| a.address.as_str()).collect();
        assert_eq!(order, ["bob@shop.example", "ANN@shop.example"]);
        assert!(!accounts.mark_problem("ann@shop.example", "other", Some("x")));
        assert!(accounts.mark_problem("ann@shop.example", "fake-pass-1", Some("x")));
        assert!(!accounts.mark_problem("ann@shop.example", "fake-pass-1", Some("x")));
        let failed = account("bob@shop.example");
        assert!(accounts.mark_sending_problem(&failed, "no"));
        assert!(!accounts.mark_sending_problem(&failed, "no"));
        assert!(accounts.remove("BOB@SHOP.EXAMPLE"));
        assert!(!accounts.remove("bob@shop.example"));
    }

    #[test]
    fn the_key_file_is_sixty_four_hex_digits() {
        assert_eq!(key_file_text(&[0xab; 32]), format!("{}\n", "ab".repeat(32)));
        assert!(key_from_file(" ab").is_none());
        assert!(key_from_file(&"AB".repeat(32)).is_none());
    }
}
