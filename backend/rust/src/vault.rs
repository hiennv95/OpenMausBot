//! The Vault: saved logins and saved secrets, sealed in `logins.json.enc` under the key in `logins-key`, in the format
//! pinned Node (v0.1.213) reads and writes, so either backend opens the other's file.
pub mod forms;
pub mod seal;
pub mod secret_vault;
pub mod store;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use std::fmt;
use std::sync::LazyLock;

pub const LOGINS_FILE: &str = "logins.json.enc";
pub const LOGINS_KEY_FILE: &str = "logins-key";
pub const MEMBER_SECRETS_FILE: &str = "member-secrets.json.enc";
pub const LOGIN_FIELD_MAX: usize = 512;
pub const LOGIN_HOSTS_MAX: usize = 20;
pub const VAULT_SECRET_NAME_MAX: usize = 80;
pub const SECRET_VALUE_MAX_BYTES: usize = 4_096;
pub const STORED_VAULT_VALUE_MAX_BYTES: usize = 65_536;
/// Pinned Node writes data format 2, so a new value may be as large as a stored one.
pub const VAULT_VALUE_MAX_BYTES: usize = STORED_VAULT_VALUE_MAX_BYTES;
pub const VAULT_VALUE_BODY_MAX_BYTES: usize = VAULT_VALUE_MAX_BYTES * 6 + 16_384;
pub const HELD_SECRET_MASK: &str = "••••••";

/// A saved value. Security invariant: `Debug` never shows it, so no log line or error built from a record carries it.
#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(HELD_SECRET_MASK)
    }
}

/// Who may use a login or secret: every bot, or the bots named.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Bots {
    All,
    Some(Vec<String>),
}

impl Bots {
    /// `loginUsableBy`: every bot asked for must be named.
    pub fn usable_by(&self, bots: &[&str]) -> bool {
        match self {
            Bots::All => true,
            Bots::Some(ids) => bots.iter().all(|bot| ids.iter().any(|id| id == bot)),
        }
    }

    /// `visibleTo`: no viewer sees every value; a room or member layer follows its base bot.
    pub fn visible_to(&self, viewer: Option<&str>) -> bool {
        viewer.is_none_or(|bot| self.usable_by(&[base_bot_id(bot)]))
    }

    pub fn to_value(&self) -> Value {
        match self {
            Bots::All => Value::String("all".into()),
            Bots::Some(ids) => Value::Array(ids.iter().cloned().map(Value::String).collect()),
        }
    }

    pub fn from_value(value: &Value) -> Option<Self> {
        match value {
            Value::String(text) if text == "all" => Some(Bots::All),
            Value::Array(items) => items
                .iter()
                .map(|item| item.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
                .map(Bots::Some),
            _ => None,
        }
    }

    /// `sameBots`.
    pub fn same(&self, other: &Bots) -> bool {
        match (self, other) {
            (Bots::All, Bots::All) => true,
            (Bots::Some(a), Bots::Some(b)) => {
                a.len() == b.len() && a.iter().all(|id| b.contains(id))
            }
            _ => false,
        }
    }
}

impl Serialize for Bots {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_value().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Bots {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        Bots::from_value(&value)
            .ok_or_else(|| D::Error::custom("bots must be \"all\" or a list of ids"))
    }
}

/// `baseBotId`: a room or member memory layer belongs to its base bot.
pub fn base_bot_id(id: &str) -> &str {
    static LAYER: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^([\w-]+?)--(?:room|member)-[\w-]+$").expect("pattern")
    });
    LAYER
        .captures(id)
        .and_then(|found| found.get(1))
        .map_or(id, |found| found.as_str())
}

/// `String.prototype.length`.
pub fn js_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `vaultNameKey`: "Stripe secret key" and "stripe-secret-key" are one name.
pub fn name_key(name: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    static OTHER: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"[^\p{L}\p{N}]+").expect("pattern"));
    let folded: String = name.nfkc().collect::<String>().to_lowercase();
    OTHER.replace_all(&folded, " ").trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_debug_is_masked() {
        let secret = Secret::new("fake-token-1234567890");
        assert_eq!(format!("{secret:?}"), HELD_SECRET_MASK);
        assert!(!format!("{:?}", Some(secret)).contains("fake-token"));
    }

    #[test]
    fn bots_round_trip_and_usable() {
        let all: Bots = serde_json::from_str("\"all\"").unwrap();
        assert_eq!(all, Bots::All);
        let some: Bots = serde_json::from_str("[\"a\",\"b\"]").unwrap();
        assert!(some.usable_by(&["a"]));
        assert!(some.usable_by(&["a", "b"]));
        assert!(!some.usable_by(&["a", "c"]));
        assert!(serde_json::from_str::<Bots>("\"some\"").is_err());
        assert_eq!(serde_json::to_string(&some).unwrap(), "[\"a\",\"b\"]");
        assert!(some.visible_to(Some("a--room-x")));
        assert!(!some.visible_to(Some("c")));
        assert!(some.visible_to(None));
    }

    #[test]
    fn name_keys_fold() {
        assert_eq!(name_key("Stripe secret key"), name_key("stripe-secret-key"));
        assert_eq!(name_key("  ＡＰＩ__Key! "), "api key");
    }

    #[test]
    fn layers_follow_their_base_bot() {
        assert_eq!(base_bot_id("sales--room-abc"), "sales");
        assert_eq!(base_bot_id("sales--member-p_1"), "sales");
        assert_eq!(base_bot_id("sales"), "sales");
    }
}
