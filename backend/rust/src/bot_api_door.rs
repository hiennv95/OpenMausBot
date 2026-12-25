//! What pinned Node's Bot API door (`server/bot-api-host.ts`, `server/bot-api.ts`) decides before it would start a bot's
//! turn: the path, the key, the minute's rate, the call's body and the attempt rows it leaves. This backend starts no
//! turn, so a call that clears every check is refused by the caller as not supported.

use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;

pub const RATE_LIMIT: usize = 10;
const RATE_WINDOW_MS: f64 = 60_000.0;
pub const MAX_PENDING: usize = 50;
pub const MAX_MESSAGE_CHARS: usize = 20_000;
pub const IMAGE_LIMIT: usize = 5 * 1024 * 1024;
const MAX_WAIT_SECONDS: f64 = 300.0;
pub const MAX_ATTEMPTS: usize = 200;
pub const REFUSED_BURST_MS: f64 = 15.0 * 60_000.0;
pub const BAD_JSON: &str = "The body isn't valid JSON";
pub const NOT_JSON: &str = "Send JSON: Content-Type: application/json";
pub const TOO_LARGE: &str = "Webhook body is too large";
pub const OFF: &str = "The Bot API is off for this bot";
pub const NO_LONGER_OWNER: &str = "This thread was opened with a key that acted as the bot's owner, and the key no longer does. Start a new thread.";

/// The largest body the door reads: a base64 image of the limit, and 128 KiB for the rest.
pub const BODY_LIMIT: usize = IMAGE_LIMIT.div_ceil(3) * 4 + 128 * 1024;
const BASE64_UNITS: usize = IMAGE_LIMIT.div_ceil(3) * 4;

fn word_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'-'
}

/// `^[\w-]{1,128}$`.
pub fn is_id(text: &str) -> bool {
    (1..=128).contains(&text.len()) && text.bytes().all(word_char)
}

/// The bot in `/hooks/api/bots/<id>/messages`.
pub fn bot_of_path(path: &str) -> Option<&str> {
    let id = path
        .strip_prefix("/hooks/api/bots/")?
        .strip_suffix("/messages")?;
    is_id(id).then_some(id)
}

/// The bot in `/hooks/platform/v1/<id>/...`, which `platform/host.ts` answers.
pub fn platform_bot_of_path(path: &str) -> Option<&str> {
    let rest = path.strip_prefix("/hooks/platform/v1/")?;
    let (id, _) = rest.split_once('/')?;
    is_id(id).then_some(id)
}

pub fn hash_key(key: &str) -> String {
    Sha256::digest(key.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Constant time: a wrong key costs the hash and one comparison of equal length, whatever it shares with the right one.
pub fn key_matches(stored_hash: &str, key: &str) -> bool {
    use subtle::ConstantTimeEq;
    !key.is_empty()
        && stored_hash.len() == 64
        && bool::from(hash_key(key).as_bytes().ct_eq(stored_hash.as_bytes()))
}

/// A minute's calls per bot, as `BotApiManager.admit` counts them.
#[derive(Default)]
pub struct Rate(HashMap<String, Vec<f64>>);

impl Rate {
    pub fn admit(&mut self, bot: &str, now: f64) -> bool {
        let recent = self.0.entry(bot.to_owned()).or_default();
        recent.retain(|at| now - *at < RATE_WINDOW_MS);
        if recent.len() >= RATE_LIMIT {
            return false;
        }
        recent.push(now);
        true
    }

    pub fn clear(&mut self, bot: &str) {
        self.0.remove(bot);
    }
}

#[derive(Debug, PartialEq)]
pub struct Image {
    pub mime: String,
    pub base64: String,
}

#[derive(Debug, PartialEq)]
pub struct Call {
    pub message: String,
    pub image: Option<Image>,
    pub thread: Option<String>,
    pub wait: Option<f64>,
}

fn received(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn expected(kind: &str, value: Option<&Value>) -> String {
    format!(
        "Invalid input: expected {kind}, received {}",
        value.map_or("undefined", received)
    )
}

/// zod counts a string's length in code points.
fn length(text: &str) -> usize {
    text.chars().count()
}

fn base64_shape(text: &str) -> bool {
    let body = text.trim_end_matches('=');
    text.len() - body.len() <= 2
        && !body.is_empty()
        && body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
}

fn image_of(value: Option<&Value>) -> Result<Option<Image>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    let Some(object) = value.as_object() else {
        return Err(format!("image {}", expected("object", Some(value))));
    };
    let mime = match object.get("mime") {
        Some(Value::String(mime)) if matches!(mime.as_str(), "image/jpeg" | "image/png") => {
            mime.clone()
        }
        _ => {
            return Err(
                "image.mime Invalid option: expected one of \"image/jpeg\"|\"image/png\""
                    .to_owned(),
            );
        }
    };
    let base64 = match object.get("base64") {
        Some(Value::String(text)) => {
            if length(text) > BASE64_UNITS {
                return Err(format!(
                    "image.base64 Too big: expected string to have <={BASE64_UNITS} characters"
                ));
            }
            if !base64_shape(text) {
                return Err(
                    "image.base64 Invalid string: must match pattern /^[A-Za-z0-9+/]+={0,2}$/"
                        .to_owned(),
                );
            }
            text.clone()
        }
        other => return Err(format!("image.base64 {}", expected("string", other))),
    };
    let stray: Vec<String> = object
        .keys()
        .filter(|key| !matches!(key.as_str(), "mime" | "base64"))
        .map(|key| Value::String(key.clone()).to_string())
        .collect();
    if !stray.is_empty() {
        return Err(format!(
            "image Unrecognized key{}: {}",
            if stray.len() == 1 { "" } else { "s" },
            stray.join(", ")
        ));
    }
    Ok(Some(Image { mime, base64 }))
}

/// `callSchema.safeParse`: the first issue, worded as `schemaIssue` words it.
pub fn parse_call(body: &Value) -> Result<Call, String> {
    let Some(object) = body.as_object() else {
        return Err(expected("object", Some(body)));
    };
    let message = match object.get("message") {
        Some(Value::String(text)) => {
            let size = length(text);
            if size < 1 {
                return Err("message Too small: expected string to have >=1 characters".to_owned());
            }
            if size > MAX_MESSAGE_CHARS {
                return Err(format!(
                    "message Too big: expected string to have <={MAX_MESSAGE_CHARS} characters"
                ));
            }
            text.clone()
        }
        other => return Err(format!("message {}", expected("string", other))),
    };
    let image = image_of(object.get("image"))?;
    let thread = match object.get("thread") {
        None => None,
        Some(Value::String(text)) if is_id(text) => Some(text.clone()),
        Some(Value::String(_)) => {
            return Err("thread Invalid string: must match pattern /^[\\w-]{1,128}$/".to_owned());
        }
        other => return Err(format!("thread {}", expected("string", other))),
    };
    let wait = match object.get("wait") {
        None => None,
        Some(Value::Number(number)) => {
            let seconds = number.as_f64().unwrap_or(f64::NAN);
            if seconds < 0.0 {
                return Err("wait Too small: expected number to be >=0".to_owned());
            }
            if seconds > MAX_WAIT_SECONDS {
                return Err(format!(
                    "wait Too big: expected number to be <={MAX_WAIT_SECONDS}"
                ));
            }
            Some(seconds)
        }
        other => return Err(format!("wait {}", expected("number", other))),
    };
    Ok(Call {
        message,
        image,
        thread,
        wait,
    })
}

fn sextet(c: u8) -> Option<u32> {
    match c {
        b'A'..=b'Z' => Some(u32::from(c - b'A')),
        b'a'..=b'z' => Some(u32::from(c - b'a') + 26),
        b'0'..=b'9' => Some(u32::from(c - b'0') + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// What `Buffer.from(text, "base64")` would hold, as far as the door needs it: the byte count, and the first twelve bytes.
pub fn base64_head(text: &str) -> (usize, Vec<u8>) {
    let body = text.trim_end_matches('=').as_bytes();
    let count = body.len() * 6 / 8;
    let mut head = Vec::new();
    for quad in body.chunks(4).take(4) {
        let mut bits = 0u32;
        for c in quad {
            bits = (bits << 6) | sextet(*c).unwrap_or(0);
        }
        bits <<= 6 * (4 - quad.len() as u32);
        head.extend_from_slice(&bits.to_be_bytes()[1..]);
    }
    head.truncate(count.min(12));
    (count, head)
}

/// `sniffRaster` as the door uses it: the image's real type, when it is a JPEG or a PNG.
pub fn sniff(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]) {
        Some("image/png")
    } else if head.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else {
        None
    }
}

/// `sniffRaster` also knows GIF and WebP; the door's schema never admits those mimes, so they never match.
pub fn image_valid(image: &Image) -> bool {
    let (count, head) = base64_head(&image.base64);
    count > 0 && count <= IMAGE_LIMIT && sniff(&head) == Some(image.mime.as_str())
}

/// The preview a row keeps: redacted, `\s+` folded to one space, trimmed, 200 units. `None` where the cut falls inside a
/// surrogate pair, which a Rust string cannot hold.
pub fn preview(text: &str) -> Option<String> {
    let redacted = crate::template_privacy::redact_credentials(text, &[]);
    let mut folded = String::new();
    let mut gap = false;
    for c in redacted.chars() {
        if crate::js_data::is_whitespace(c) {
            gap = true;
        } else {
            if gap {
                folded.push(' ');
            }
            gap = false;
            folded.push(c);
        }
    }
    cut(crate::js_data::trim(&folded), 200)
}

pub fn reason(text: &str) -> Option<String> {
    cut(&crate::template_privacy::redact_credentials(text, &[]), 500)
}

/// `String.prototype.slice(0, limit)`, by UTF-16 units.
fn cut(text: &str, limit: usize) -> Option<String> {
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        if used + c.len_utf16() > limit {
            return (used == limit).then_some(out);
        }
        used += c.len_utf16();
        out.push(c);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn units(text: &str) -> usize {
        text.chars().map(char::len_utf16).sum()
    }

    #[test]
    fn path_takes_only_the_messages_endpoint() {
        assert_eq!(bot_of_path("/hooks/api/bots/a_b-1/messages"), Some("a_b-1"));
        for path in [
            "/hooks/api/bots//messages",
            "/hooks/api/bots/a/b/messages",
            "/hooks/api/bots/a%20b/messages",
            "/hooks/api/bots/a/messages/",
            "/hooks/api/bots/é/messages",
        ] {
            assert_eq!(bot_of_path(path), None, "{path}");
        }
        assert_eq!(
            bot_of_path(&format!("/hooks/api/bots/{}/messages", "a".repeat(129))),
            None
        );
    }

    #[test]
    fn rate_counts_a_minute_and_clears_with_the_key() {
        let mut rate = Rate::default();
        for at in 0..10 {
            assert!(rate.admit("b", f64::from(at)));
        }
        assert!(!rate.admit("b", 59_999.0));
        assert!(rate.admit("other", 59_999.0));
        assert!(rate.admit("b", 60_000.0));
        rate.clear("b");
        for _ in 0..10 {
            assert!(rate.admit("b", 60_001.0));
        }
    }

    #[test]
    fn a_key_matches_only_its_own_hash() {
        let hash = hash_key("bak_x");
        assert!(key_matches(&hash, "bak_x"));
        assert!(!key_matches(&hash, "bak_y"));
        assert!(!key_matches(&hash, ""));
        assert!(!key_matches("short", "bak_x"));
    }

    #[test]
    fn call_issues_read_as_schema_issue_reads_them() {
        let issue = |body: Value| parse_call(&body).unwrap_err();
        assert_eq!(
            issue(json!(3)),
            "Invalid input: expected object, received number"
        );
        assert_eq!(
            issue(json!({})),
            "message Invalid input: expected string, received undefined"
        );
        assert_eq!(
            issue(json!({"message": ""})),
            "message Too small: expected string to have >=1 characters"
        );
        assert_eq!(
            issue(json!({"message": "a", "wait": 301})),
            "wait Too big: expected number to be <=300"
        );
        assert_eq!(
            issue(json!({"message": "a", "thread": "a b"})),
            "thread Invalid string: must match pattern /^[\\w-]{1,128}$/"
        );
        assert!(parse_call(&json!({"message": "a", "wait": 0, "extra": 1})).is_ok());
    }

    #[test]
    fn an_image_is_what_its_first_bytes_say() {
        let png = "iVBORw0KGgoAAAANSUhEUg==";
        assert!(image_valid(&Image {
            mime: "image/png".into(),
            base64: png.into()
        }));
        assert!(!image_valid(&Image {
            mime: "image/jpeg".into(),
            base64: png.into()
        }));
        assert!(!image_valid(&Image {
            mime: "image/png".into(),
            base64: "AAAA".into()
        }));
    }

    #[test]
    fn preview_folds_whitespace_and_cuts_by_units() {
        assert_eq!(preview("  a \n\t b  ").as_deref(), Some("a b"));
        assert_eq!(units(&preview(&"😀".repeat(150)).unwrap()), 200);
        assert_eq!(preview(&format!("a{}", "😀".repeat(150))), None);
    }
}
