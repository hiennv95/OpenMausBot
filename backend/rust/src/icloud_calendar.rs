//! The person's iCloud Calendar sign-in as pinned Node keeps it (server/icloud-calendar/store.ts): an Apple ID and an
//! app-specific password in `icloud-calendar.json.enc`, sealed with AES-256-GCM under SHA-256 of the hex key text in
//! `icloud-calendar-key` (server/browser-sites.ts encryptBrowserState: 12-byte nonce, ciphertext, 16-byte tag).
//! Security: the password never leaves this module except to the caller that sends it to iCloud; no `Debug` prints it.
use crate::js_data::trim;
use crate::workspace_backup::gcm::{Gcm, TAG_BYTES};
use regex::Regex;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::sync::LazyLock;
use zeroize::Zeroizing;

pub mod caldav;

pub const ACCOUNT_FILE: &str = "icloud-calendar.json.enc";
pub const KEY_FILE: &str = "icloud-calendar-key";
const NONCE_BYTES: usize = 12;

pub const CONNECT_INPUT_REFUSAL: &str = "An Apple ID and an app-specific password are needed.";
pub const APPLE_ID_REFUSAL: &str =
    "Enter your Apple ID: the email address or phone number you sign in to iCloud with.";
pub const PASSWORD_REFUSAL: &str = "Enter an app-specific password for this Apple ID.";

pub struct Account {
    pub apple_id: String,
    pub password: Zeroizing<String>,
    pub connected_at: f64,
    pub problem: Option<String>,
}

pub struct ConnectRequest {
    pub apple_id: String,
    pub password: Zeroizing<String>,
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `/^[0-9a-f]{64}$/u` after `trim()`.
pub fn key_from_file(text: &str) -> Option<String> {
    let key = trim(text);
    (key.len() == 64 && key.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .then(|| key.to_owned())
}

fn state_key(key: &str) -> Zeroizing<[u8; 32]> {
    Zeroizing::new(Sha256::digest(key.as_bytes()).into())
}

/// `decryptBrowserState`: None for anything too short, or whose tag does not match.
pub fn open(sealed: &[u8], key: &str) -> Option<Zeroizing<Vec<u8>>> {
    if sealed.len() < NONCE_BYTES + 1 + TAG_BYTES {
        return None;
    }
    let (nonce, rest) = sealed.split_at(NONCE_BYTES);
    let (body, tag) = rest.split_at(rest.len() - TAG_BYTES);
    let nonce: &[u8; NONCE_BYTES] = nonce.try_into().ok()?;
    let tag: &[u8; TAG_BYTES] = tag.try_into().ok()?;
    let mut check = Gcm::new(&state_key(key), nonce, &[]);
    check.authenticate(body).ok()?;
    if !check.verify(tag) {
        return None;
    }
    let mut plain = Zeroizing::new(body.to_vec());
    let mut gcm = Gcm::new(&state_key(key), nonce, &[]);
    gcm.decrypt(&mut plain).ok()?;
    gcm.verify(tag).then_some(plain)
}

/// `encryptBrowserState`.
pub fn seal(plain: &[u8], key: &str, nonce: [u8; NONCE_BYTES]) -> Vec<u8> {
    let mut out = Vec::with_capacity(NONCE_BYTES + plain.len() + TAG_BYTES);
    out.extend_from_slice(&nonce);
    let mut body = plain.to_vec();
    let mut gcm = Gcm::new(&state_key(key), &nonce, &[]);
    gcm.encrypt(&mut body)
        .expect("an account record is far below the GCM limit");
    out.extend_from_slice(&body);
    out.extend_from_slice(&gcm.seal());
    out
}

/// `fileSchema.parse(JSON.parse(text)).account`: `{ version: 1, account: { appleId, password, connectedAt, problem? } }`,
/// unknown keys ignored as zod's non-strict object does.
pub fn parse_account(plain: &[u8]) -> Option<Account> {
    let text = String::from_utf8_lossy(plain);
    let file: Value = crate::json_input::from_str(&text).ok()?;
    if file.get("version").and_then(Value::as_f64) != Some(1.0) {
        return None;
    }
    let account = file.get("account")?.as_object()?;
    let apple_id = account.get("appleId")?.as_str()?;
    let password = account.get("password")?.as_str()?;
    let connected_at = account.get("connectedAt")?.as_f64()?;
    let problem = match account.get("problem") {
        None => None,
        Some(Value::String(problem)) if units(problem) <= 400 => Some(problem.clone()),
        Some(_) => return None,
    };
    if !(3..=320).contains(&units(apple_id)) || !(1..=256).contains(&units(password)) {
        return None;
    }
    Some(Account {
        apple_id: apple_id.to_owned(),
        password: Zeroizing::new(password.to_owned()),
        connected_at,
        problem,
    })
}

/// The file text `put` writes: `JSON.stringify({ version: 1, account })` with the account's own key order.
pub fn account_text(account: &Account) -> Zeroizing<String> {
    let mut record = Map::new();
    record.insert("appleId".into(), Value::from(account.apple_id.as_str()));
    record.insert("password".into(), Value::from(account.password.as_str()));
    record.insert(
        "connectedAt".into(),
        crate::routines::js_json_number(account.connected_at),
    );
    if let Some(problem) = &account.problem {
        record.insert("problem".into(), Value::from(problem.as_str()));
    }
    let mut file = Map::new();
    file.insert("version".into(), Value::from(1));
    file.insert("account".into(), Value::Object(record));
    Zeroizing::new(Value::Object(file).to_string())
}

/// The route's zod body: `{ appleId: trimmed 3..=320, password: 1..=256 }`, strict. Lengths are UTF-16 units.
pub fn parse_connect_request(body: &Value) -> Option<ConnectRequest> {
    let record = body.as_object()?;
    if record
        .keys()
        .any(|key| key != "appleId" && key != "password")
    {
        return None;
    }
    let apple_id = trim(record.get("appleId")?.as_str()?);
    let password = record.get("password")?.as_str()?;
    if !(3..=320).contains(&units(apple_id)) || !(1..=256).contains(&units(password)) {
        return None;
    }
    Some(ConnectRequest {
        apple_id: apple_id.to_owned(),
        password: Zeroizing::new(password.to_owned()),
    })
}

/// `APPLE_ID` in server/icloud-calendar/service.ts (flags `iu`). JS `\s` also matches U+FEFF, which Rust's does not.
pub fn apple_id_valid(apple_id: &str) -> bool {
    static APPLE_ID: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)^(?:[^\s\x{FEFF}@<>()",;:]{1,200}@[a-z0-9-]+(?:\.[a-z0-9-]+)+|\+?[0-9][0-9 ()-]{5,24})$"#)
            .expect("Apple ID pattern")
    });
    APPLE_ID.is_match(apple_id)
}

/// What `connect` answers before it asks iCloud anything, or None when the sign-in itself is next.
pub fn connect_refusal(request: &ConnectRequest) -> Option<&'static str> {
    if !apple_id_valid(trim(&request.apple_id)) {
        return Some(APPLE_ID_REFUSAL);
    }
    if trim(&request.password).is_empty() {
        return Some(PASSWORD_REFUSAL);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const KEY: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

    #[test]
    fn a_sealed_account_opens_with_its_key_and_not_another() {
        let account = Account {
            apple_id: "person@example.com".into(),
            password: Zeroizing::new("fake-app-pass".into()),
            connected_at: 1_766_000_000_000.0,
            problem: None,
        };
        let sealed = seal(account_text(&account).as_bytes(), KEY, [7; 12]);
        let opened = parse_account(&open(&sealed, KEY).expect("opens")).expect("parses");
        assert_eq!(opened.apple_id, "person@example.com");
        assert!(open(&sealed, &KEY.replace('0', "1")).is_none());
        let mut flipped = sealed.clone();
        flipped[14] ^= 1;
        assert!(open(&flipped, KEY).is_none());
        assert!(open(&sealed[..28], KEY).is_none());
    }

    #[test]
    fn the_connect_body_is_strict_and_counts_utf16_units() {
        assert!(parse_connect_request(&json!({"appleId": " a@b.co ", "password": "x"})).is_some());
        assert!(
            parse_connect_request(&json!({"appleId": "a@b.co", "password": "x", "extra": 1}))
                .is_none()
        );
        assert!(parse_connect_request(&json!({"appleId": "  ab ", "password": "x"})).is_none());
        assert!(parse_connect_request(&json!({"appleId": "a@b.co", "password": ""})).is_none());
        assert!(parse_connect_request(&json!(["a@b.co", "x"])).is_none());
        assert!(
            parse_connect_request(&json!({"appleId": "a@b.co", "password": "😀".repeat(129)}))
                .is_none()
        );
    }

    #[test]
    fn apple_ids_are_emails_or_phone_numbers() {
        for good in [
            "person@icloud.com",
            "P.Erson@Example.CO.uk",
            "+1 (555) 010-0000",
            "5550100000",
        ] {
            assert!(apple_id_valid(good), "{good}");
        }
        for bad in [
            "person",
            "a b@example.com",
            "person@localhost",
            "+12345",
            "x@y.z\u{feff}",
        ] {
            assert!(!apple_id_valid(bad), "{bad}");
        }
    }

    #[test]
    fn key_files_are_64_lowercase_hex_after_trimming() {
        assert_eq!(key_from_file(&format!("{KEY}\n")).as_deref(), Some(KEY));
        assert!(key_from_file(&KEY.to_uppercase()).is_none());
        assert!(key_from_file(&KEY[..63]).is_none());
    }
}
