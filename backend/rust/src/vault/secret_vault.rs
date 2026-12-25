//! Pinned Node's `SecretVault`: how a bot is handed a secret from a card or the Vault without seeing it.
//! Security: a `ref` value stays in this process's memory behind a one-use reference bound to the asking bot and
//! conversation. A `file` value goes to an owner-only file in a private folder of that bot's own workspace. Neither
//! value is ever logged, and while either lives it is masked in that bot's text.
use super::forms::{mask, secret_forms};
use super::{Bots, Secret, base_bot_id};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::LazyLock;

pub const SECRET_FOLDER: &str = ".openmausbot-secrets";
pub const SECRET_REF_TTL_MS: u64 = 60 * 60 * 1000;
pub const SECRET_FILE_TTL_MS: u64 = 24 * 60 * 60 * 1000;
const HELD_LIMIT: usize = 200;

pub const NOT_A_REF_TEXT: &str = "That is a secret file for your own commands, not a secretRef: it is deleted after 24 hours, and OpenMausBot's tools take only a secretRef. Ask again with request_credential and delivery ref.";

static REF: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"secret-ref:[0-9a-f]{32}").expect("pattern"));
static WHOLE_REF: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^secret-ref:[0-9a-f]{32}$").expect("pattern"));

fn id_shaped(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// `inSecretFolder`.
pub fn in_secret_folder(path: &str) -> bool {
    path.split(['/', '\\']).any(|part| part == SECRET_FOLDER)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Owner {
    pub bot: String,
    pub thread: String,
}

/// The folder that holds `SECRET_FOLDER`: its path here, and the path the bot's commands use for it.
#[derive(Clone, Debug)]
pub struct FileHome {
    pub host: std::path::PathBuf,
    pub shown: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Saved {
    Ref(String),
    File(String),
}

struct RefEntry {
    owner: Owner,
    value: Secret,
    expires_at: u64,
    pointer: Option<(String, String)>,
}

enum ByCard {
    Ref(String),
    File { file: String, until: u64 },
}

struct Held {
    forms: Vec<String>,
    until: u64,
    bots: Bots,
}

pub struct Redeemed {
    pub value: Value,
    /// The Vault items the redeemed text now points at instead of holding their values.
    pub pointers: Vec<String>,
    refs: Vec<String>,
}

fn ref_text(reference: &str, reason: &str) -> String {
    match reason {
        "used" => format!(
            "{reference} was already used: each secretRef works once. Ask again with request_credential."
        ),
        "expired" => format!(
            "{reference} expired: a secretRef lasts an hour after the person saves it. Ask again with request_credential."
        ),
        "owner" => format!(
            "{reference} was given to another bot or conversation. Ask the person here with request_credential."
        ),
        _ => format!(
            "{reference} is not a secretRef OpenMausBot holds: it is mistyped, or OpenMausBot restarted before it was used. Ask again with request_credential."
        ),
    }
}

/// Security: the bot can write in its own folder, so a link planted here could send the value wherever it points.
fn private_folder(path: &Path, all: bool) -> io::Result<()> {
    let made = if all {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
    } else {
        fs::DirBuilder::new().mode(0o700).create(path)
    };
    if let Err(error) = made
        && error.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(error);
    }
    let info = fs::symlink_metadata(path)?;
    if info.file_type().is_symlink() || !info.is_dir() {
        return Err(io::Error::other(
            "the private secrets folder is not a plain folder",
        ));
    }
    if info.uid() != rustix::process::getuid().as_raw() {
        return Err(io::Error::other(
            "the private secrets folder belongs to someone else",
        ));
    }
    if info.mode() & 0o077 != 0 {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn ref_object(object: &Map<String, Value>) -> Option<String> {
    if object.len() != 1 {
        return None;
    }
    let reference = object.get("secretRef")?;
    Some(
        reference
            .as_str()
            .map(|text| crate::js_data::trim(text).to_owned())
            .unwrap_or_default(),
    )
}

fn random_hex() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

#[derive(Default)]
pub struct SecretVault {
    refs: HashMap<String, RefEntry>,
    used: HashMap<String, u64>,
    by_card: HashMap<String, ByCard>,
    minted: HashMap<String, u64>,
    held: Vec<Held>,
}

impl fmt::Debug for SecretVault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretVault")
            .field("refs", &self.refs.len())
            .field("held", &self.held.len())
            .finish()
    }
}

impl SecretVault {
    /// The card's value behind a new one-use ref; the same card saved again keeps its first ref.
    pub fn save_ref(
        &mut self,
        owner: &Owner,
        message: &str,
        value: &Secret,
        item: Option<&str>,
        now: u64,
    ) -> io::Result<String> {
        if let Some(Saved::Ref(existing)) = self.saved_for(message, now) {
            return Ok(existing);
        }
        let reference = self.mint_ref(owner, value, item, now)?;
        self.by_card
            .insert(message.to_owned(), ByCard::Ref(reference.clone()));
        Ok(reference)
    }

    /// A new one-use ref with no card behind it; `item`: its id in the Vault.
    pub fn mint_ref(
        &mut self,
        owner: &Owner,
        value: &Secret,
        item: Option<&str>,
        now: u64,
    ) -> io::Result<String> {
        let reference = format!("secret-ref:{}", random_hex()?);
        self.refs.insert(
            reference.clone(),
            RefEntry {
                owner: owner.clone(),
                value: value.clone(),
                expires_at: now + SECRET_REF_TTL_MS,
                pointer: item.map(|item| (item.to_owned(), format!("vault:{item}"))),
            },
        );
        self.hold(
            value,
            now + SECRET_FILE_TTL_MS,
            Bots::Some(vec![owner.bot.clone()]),
            now,
        );
        Ok(reference)
    }

    /// Writes the card's value to `<home>/.openmausbot-secrets/<thread>/<card>` (0600, in 0700 folders).
    pub fn save_file(
        &mut self,
        owner: &Owner,
        message: &str,
        value: &Secret,
        home: &FileHome,
        now: u64,
    ) -> io::Result<String> {
        let (file, until) = self.write_file(owner, message, value, home, now)?;
        self.by_card.insert(
            message.to_owned(),
            ByCard::File {
                file: file.clone(),
                until,
            },
        );
        Ok(file)
    }

    /// Writes a Vault item's value to `vault-<item>`, replacing that conversation's earlier copy.
    pub fn mint_file(
        &mut self,
        owner: &Owner,
        item: &str,
        value: &Secret,
        home: &FileHome,
        now: u64,
    ) -> io::Result<String> {
        let name = format!("vault-{item}");
        let (file, until) = self.write_file(owner, &name, value, home, now)?;
        self.minted
            .insert(format!("{}/{name}", owner.thread), until);
        Ok(file)
    }

    fn write_file(
        &mut self,
        owner: &Owner,
        name: &str,
        value: &Secret,
        home: &FileHome,
        now: u64,
    ) -> io::Result<(String, u64)> {
        if !id_shaped(&owner.thread) || !id_shaped(name) {
            return Err(io::Error::other("invalid conversation or file name"));
        }
        private_folder(&home.host, true)?;
        let folder = home.host.join(SECRET_FOLDER);
        private_folder(&folder, false)?;
        let thread_folder = folder.join(&owner.thread);
        private_folder(&thread_folder, false)?;
        let file = thread_folder.join(name);
        match fs::remove_file(&file) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let mut handle = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(&file)?;
        let written = handle
            .write_all(value.expose().as_bytes())
            .and_then(|()| handle.sync_all());
        drop(handle);
        if let Err(error) = written {
            let _ = fs::remove_file(&file);
            return Err(error);
        }
        let shown = if home.shown == home.host.to_string_lossy() {
            file.to_string_lossy().into_owned()
        } else {
            [home.shown.as_str(), SECRET_FOLDER, &owner.thread, name].join("/")
        };
        let until = now + SECRET_FILE_TTL_MS;
        self.hold(value, until, Bots::Some(vec![owner.bot.clone()]), now);
        Ok((shown, until))
    }

    /// What this card's save gave the bot, while it still works.
    pub fn saved_for(&self, message: &str, now: u64) -> Option<Saved> {
        match self.by_card.get(message)? {
            ByCard::Ref(reference) => self
                .refs
                .get(reference)
                .filter(|entry| entry.expires_at > now)
                .map(|_| Saved::Ref(reference.clone())),
            ByCard::File { file, until } => (*until > now).then(|| Saved::File(file.clone())),
        }
    }

    /// Swaps every secretRef in `input` for its value, or for a `vault:<id>` pointer when the Vault keeps it, only
    /// where `allowed(path)` says. Nothing is spent until `commit`, so a refused save can be retried.
    pub fn redeem(
        &mut self,
        input: &Value,
        owner: &Owner,
        allowed: &dyn Fn(&[String]) -> bool,
        place: &str,
        now: u64,
    ) -> Result<Redeemed, String> {
        let mut wanted: Vec<String> = Vec::new();
        visit(input, &mut Vec::new(), allowed, place, &mut wanted)?;
        let mut values: HashMap<String, String> = HashMap::new();
        let mut pointers: Vec<String> = Vec::new();
        for reference in &wanted {
            let Some(entry) = self.refs.get(reference) else {
                let reason = if self.used.contains_key(reference) {
                    "used"
                } else {
                    "unknown"
                };
                return Err(ref_text(reference, reason));
            };
            if entry.expires_at <= now {
                self.refs.remove(reference);
                return Err(ref_text(reference, "expired"));
            }
            if entry.owner != *owner {
                return Err(ref_text(reference, "owner"));
            }
            match &entry.pointer {
                Some((item, text)) => {
                    values.insert(reference.clone(), text.clone());
                    if !pointers.contains(item) {
                        pointers.push(item.clone());
                    }
                }
                None => {
                    values.insert(reference.clone(), entry.value.expose().to_owned());
                }
            }
        }
        let value = if values.is_empty() {
            input.clone()
        } else {
            swap(input, &values)
        };
        Ok(Redeemed {
            value,
            pointers,
            refs: values.into_keys().collect(),
        })
    }

    pub fn commit(&mut self, redeemed: &Redeemed, now: u64) {
        for reference in &redeemed.refs {
            self.refs.remove(reference);
            self.used.insert(reference.clone(), now);
        }
    }

    /// Removes every value whose time is up or whose conversation is gone, and their files.
    pub fn sweep(
        &mut self,
        bases: &[&Path],
        saved_at: &dyn Fn(&str, &str) -> Option<u64>,
        thread_exists: &dyn Fn(&str) -> bool,
        now: u64,
    ) {
        for base in bases {
            let folder = base.join(SECRET_FOLDER);
            let Ok(info) = fs::symlink_metadata(&folder) else {
                continue;
            };
            if info.file_type().is_symlink() || !info.is_dir() {
                let _ = fs::remove_file(&folder);
                continue;
            }
            let Ok(threads) = fs::read_dir(&folder) else {
                continue;
            };
            for thread in threads.flatten() {
                let name = thread.file_name().to_string_lossy().into_owned();
                let thread_folder = thread.path();
                let Ok(info) = fs::symlink_metadata(&thread_folder) else {
                    continue;
                };
                if info.file_type().is_symlink()
                    || !info.is_dir()
                    || !id_shaped(&name)
                    || !thread_exists(&name)
                {
                    let _ = if info.is_dir() && !info.file_type().is_symlink() {
                        fs::remove_dir_all(&thread_folder)
                    } else {
                        fs::remove_file(&thread_folder)
                    };
                    continue;
                }
                let Ok(cards) = fs::read_dir(&thread_folder) else {
                    continue;
                };
                for card in cards.flatten() {
                    let card_name = card.file_name().to_string_lossy().into_owned();
                    let file = card.path();
                    let at = if id_shaped(&card_name) {
                        saved_at(&name, &card_name)
                    } else {
                        None
                    };
                    let live = match at {
                        None => self
                            .minted
                            .get(&format!("{name}/{card_name}"))
                            .is_some_and(|until| *until > now),
                        Some(at) => now.saturating_sub(at) < SECRET_FILE_TTL_MS,
                    };
                    let plain = fs::symlink_metadata(&file).is_ok_and(|info| info.is_file());
                    if !live || !plain {
                        let _ = if fs::symlink_metadata(&file)
                            .is_ok_and(|info| info.is_dir() && !info.file_type().is_symlink())
                        {
                            fs::remove_dir_all(&file)
                        } else {
                            fs::remove_file(&file)
                        };
                    }
                }
                if fs::read_dir(&thread_folder).is_ok_and(|mut left| left.next().is_none()) {
                    let _ = fs::remove_dir_all(&thread_folder);
                }
            }
        }
        self.refs
            .retain(|_, entry| entry.expires_at > now && thread_exists(&entry.owner.thread));
        self.used
            .retain(|_, at| now.saturating_sub(*at) < SECRET_FILE_TTL_MS);
        self.minted.retain(|_, until| *until > now);
        let refs = &self.refs;
        self.by_card.retain(|_, saved| match saved {
            ByCard::File { until, .. } => *until > now,
            ByCard::Ref(reference) => refs.contains_key(reference),
        });
        self.held.retain(|entry| entry.until > now);
    }

    /// Held values in `text`. With a bot id, only values that bot may use; without one, every held value.
    pub fn scrub(&self, text: &str, bot: Option<&str>, now: u64) -> String {
        if text.is_empty() || self.held.is_empty() {
            return text.to_owned();
        }
        let viewer = bot.map(base_bot_id);
        let forms: Vec<String> = self
            .held
            .iter()
            .filter(|entry| {
                entry.until > now && viewer.is_none_or(|bot| entry.bots.usable_by(&[bot]))
            })
            .flat_map(|entry| entry.forms.iter().cloned())
            .collect();
        mask(text, &forms)
    }

    fn hold(&mut self, value: &Secret, until: u64, bots: Bots, now: u64) {
        let forms = secret_forms(value.expose());
        if forms.is_empty() {
            return;
        }
        self.held.push(Held { forms, until, bots });
        // A secret that has not expired must stay masked: evicting a live one would show it.
        if self.held.len() > HELD_LIMIT {
            self.held.retain(|entry| entry.until > now);
        }
    }
}

fn visit(
    value: &Value,
    path: &mut Vec<String>,
    allowed: &dyn Fn(&[String]) -> bool,
    place: &str,
    wanted: &mut Vec<String>,
) -> Result<(), String> {
    match value {
        Value::String(text) => {
            if in_secret_folder(text) {
                return Err(NOT_A_REF_TEXT.to_owned());
            }
            let found: Vec<&str> = REF.find_iter(text).map(|m| m.as_str()).collect();
            if !found.is_empty() && !allowed(path) {
                return Err(format!("A secretRef works only in {place}."));
            }
            for reference in found {
                if !wanted.iter().any(|w| w == reference) {
                    wanted.push(reference.to_owned());
                }
            }
            Ok(())
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                path.push(index.to_string());
                let result = visit(item, path, allowed, place, wanted);
                path.pop();
                result?;
            }
            Ok(())
        }
        Value::Object(object) => {
            if let Some(reference) = ref_object(object) {
                if !allowed(path) {
                    return Err(format!("A secretRef works only in {place}."));
                }
                if !WHOLE_REF.is_match(&reference) {
                    let units: Vec<u16> = reference.encode_utf16().take(80).collect();
                    let shown = String::from_utf16_lossy(&units);
                    let shown = if shown.is_empty() {
                        "That secretRef".to_owned()
                    } else {
                        shown
                    };
                    return Err(ref_text(&shown, "unknown"));
                }
                if !wanted.contains(&reference) {
                    wanted.push(reference);
                }
                return Ok(());
            }
            for (key, child) in object {
                path.push(key.clone());
                let result = visit(child, path, allowed, place, wanted);
                path.pop();
                result?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn swap(value: &Value, values: &HashMap<String, String>) -> Value {
    match value {
        Value::String(text) => Value::String(
            REF.replace_all(text, |found: &regex::Captures<'_>| {
                values
                    .get(&found[0])
                    .cloned()
                    .unwrap_or_else(|| found[0].to_owned())
            })
            .into_owned(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(|item| swap(item, values)).collect()),
        Value::Object(object) => {
            if let Some(reference) = ref_object(object) {
                return values
                    .get(&reference)
                    .cloned()
                    .map_or(Value::Null, Value::String);
            }
            Value::Object(
                object
                    .iter()
                    .map(|(key, child)| (key.clone(), swap(child, values)))
                    .collect(),
            )
        }
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn owner(bot: &str, thread: &str) -> Owner {
        Owner {
            bot: bot.into(),
            thread: thread.into(),
        }
    }

    const VALUE: &str = "fake-crm-token-abcdef";

    #[test]
    fn a_ref_works_once_for_its_own_bot_and_conversation() {
        let mut vault = SecretVault::default();
        let me = owner("sales", "t1");
        let reference = vault
            .save_ref(&me, "card1", &Secret::new(VALUE), None, 0)
            .unwrap();
        assert_eq!(
            vault
                .save_ref(&me, "card1", &Secret::new("other"), None, 1)
                .unwrap(),
            reference
        );
        let input = json!({ "headers": { "Authorization": format!("Bearer {reference}") } });
        let anywhere = |_: &[String]| true;
        let other = vault
            .redeem(&input, &owner("support", "t1"), &anywhere, "x", 2)
            .err()
            .unwrap();
        assert!(other.contains("another bot"));
        assert!(!other.contains(VALUE));
        let redeemed = vault.redeem(&input, &me, &anywhere, "x", 2).unwrap();
        assert_eq!(
            redeemed.value["headers"]["Authorization"],
            format!("Bearer {VALUE}")
        );
        vault.commit(&redeemed, 3);
        let again = vault.redeem(&input, &me, &anywhere, "x", 4).err().unwrap();
        assert!(again.contains("already used"));
    }

    #[test]
    fn a_ref_expires_and_is_refused_outside_its_place() {
        let mut vault = SecretVault::default();
        let me = owner("sales", "t1");
        let reference = vault
            .mint_ref(&me, &Secret::new(VALUE), Some("item1"), 0)
            .unwrap();
        let input = json!({ "env": { "TOKEN": { "secretRef": reference } }, "args": [reference] });
        let only_env = |path: &[String]| path.first().is_some_and(|p| p == "env");
        assert_eq!(
            vault
                .redeem(&input, &me, &only_env, "env", 1)
                .err()
                .unwrap(),
            "A secretRef works only in env."
        );
        let env = json!({ "env": { "TOKEN": { "secretRef": reference } } });
        let redeemed = vault.redeem(&env, &me, &only_env, "env", 1).unwrap();
        assert_eq!(redeemed.value["env"]["TOKEN"], "vault:item1");
        assert_eq!(redeemed.pointers, vec!["item1".to_owned()]);
        let late = vault
            .redeem(&env, &me, &only_env, "env", SECRET_REF_TTL_MS)
            .err()
            .unwrap();
        assert!(late.contains("expired"));
    }

    #[test]
    fn a_secret_file_path_is_not_a_ref() {
        let mut vault = SecretVault::default();
        let input = json!({ "token": "/w/.openmausbot-secrets/t1/card" });
        let refused = vault
            .redeem(&input, &owner("a", "t1"), &|_: &[String]| true, "x", 0)
            .err()
            .unwrap();
        assert_eq!(refused, NOT_A_REF_TEXT);
    }

    #[test]
    fn a_file_is_owner_only_in_private_folders_and_swept() {
        let dir = tempfile::tempdir().unwrap();
        let home = FileHome {
            host: dir.path().join("bot"),
            shown: dir.path().join("bot").to_string_lossy().into_owned(),
        };
        let mut vault = SecretVault::default();
        let me = owner("sales", "t1");
        let shown = vault
            .save_file(&me, "card1", &Secret::new(VALUE), &home, 0)
            .unwrap();
        let path = Path::new(&shown);
        assert_eq!(fs::read_to_string(path).unwrap(), VALUE);
        assert_eq!(fs::metadata(path).unwrap().mode() & 0o777, 0o600);
        for folder in [
            home.host.clone(),
            home.host.join(SECRET_FOLDER),
            home.host.join(SECRET_FOLDER).join("t1"),
        ] {
            assert_eq!(fs::metadata(&folder).unwrap().mode() & 0o777, 0o700);
        }
        assert_eq!(
            vault.saved_for("card1", 1),
            Some(Saved::File(shown.clone()))
        );
        vault.sweep(
            &[&home.host],
            &|_, _| Some(0),
            &|_| true,
            SECRET_FILE_TTL_MS,
        );
        assert!(!path.exists());
        assert_eq!(vault.saved_for("card1", SECRET_FILE_TTL_MS), None);
    }

    #[test]
    fn a_planted_link_is_never_followed() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("bot");
        fs::create_dir_all(&home).unwrap();
        let outside = dir.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, home.join(SECRET_FOLDER)).unwrap();
        let mut vault = SecretVault::default();
        let refused = vault.save_file(
            &owner("sales", "t1"),
            "card1",
            &Secret::new(VALUE),
            &FileHome {
                host: home.clone(),
                shown: home.to_string_lossy().into_owned(),
            },
            0,
        );
        assert!(refused.is_err());
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    }

    #[test]
    fn scrub_masks_a_held_value_only_for_its_bot() {
        let mut vault = SecretVault::default();
        vault
            .mint_ref(&owner("sales", "t1"), &Secret::new(VALUE), None, 0)
            .unwrap();
        let text = format!("got {VALUE}");
        assert!(!vault.scrub(&text, Some("sales"), 1).contains(VALUE));
        assert!(
            !vault
                .scrub(&text, Some("sales--room-r1"), 1)
                .contains(VALUE)
        );
        assert!(!vault.scrub(&text, None, 1).contains(VALUE));
        assert_eq!(vault.scrub(&text, Some("support"), 1), text);
        assert!(!format!("{vault:?}").contains(VALUE));
    }
}
