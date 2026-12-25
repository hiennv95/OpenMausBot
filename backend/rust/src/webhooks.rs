//! Webhooks as pinned Node's `WebhookManager` keeps them in `webhooks.json`: made, changed, given a new secret, deleted,
//! and the checks a delivery passes before it would start a run. This backend starts no run, so a delivery that clears
//! every check is refused as not supported.

pub mod js_json;
pub mod prompt;
pub mod seal;
pub mod validate;

use crate::routines::object::{JsObject, truthy};
use crate::routines::schedule::Refused;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

pub const WEBHOOKS_FILE: &str = "webhooks.json";
pub const EVENTS_FILE: &str = "webhooks-events.json";
pub const KEY_FILE: &str = "webhook-key";
pub const MAX_BODY_BYTES: usize = 256 * 1024;
const MAX_DELIVERIES: usize = 2_000;
const RESTORE_WINDOW_MS: f64 = 7.0 * 24.0 * 60.0 * 60_000.0;
const MAX_DELETED: usize = 50;
const MAX_ATTEMPTS: usize = 2_000;
const MAX_EVENT_CHARS: usize = 48_000;
const RATE_WINDOW_MS: f64 = 60_000.0;
const RATE_LIMIT: usize = 10;
const UNAUTHORIZED_REASON: &str = "Invalid webhook URL or secret";
const UNAUTHORIZED_BURST_MS: f64 = 15.0 * 60_000.0;
const POST_UNSUPPORTED: &str = "a delivery that posts to chat, which this backend does not do";
const DEFAULT_MAX_PENDING_RUNS: f64 = 10.0;

fn fail(status: u16, message: &str) -> Refused {
    Refused::Status(status, message.to_owned())
}

fn number(value: f64) -> Value {
    crate::routines::js_json_number(value)
}

fn hash_secret(secret: &str) -> String {
    Sha256::digest(secret.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn secret_matches(secret: &str, expected: &str) -> bool {
    use subtle::ConstantTimeEq;
    !secret.is_empty() && bool::from(hash_secret(secret).as_bytes().ct_eq(expected.as_bytes()))
}

/// The randomness and the key file a change may need: the caller reads and writes `webhook-key`.
pub trait Keys {
    fn random(&mut self, bytes: &mut [u8]);
    /// The key file's text, if it is there.
    fn read(&mut self) -> Option<String>;
    fn write(&mut self, text: &str);
}

fn key_of(text: Option<String>) -> Option<[u8; 32]> {
    let text = text?;
    let text = crate::js_data::trim(&text);
    if text.len() != 64
        || !text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    let mut key = [0u8; 32];
    for (at, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[at * 2..at * 2 + 2], 16).ok()?;
    }
    Some(key)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn base64url(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn new_uuid(keys: &mut dyn Keys) -> String {
    let mut bytes = [0u8; 16];
    keys.random(&mut bytes);
    uuid::Builder::from_random_bytes(bytes)
        .into_uuid()
        .to_string()
}

fn sealed(keys: &mut dyn Keys, secret: &str) -> String {
    let key = match key_of(keys.read()) {
        Some(key) => key,
        None => {
            let mut key = [0u8; 32];
            keys.random(&mut key);
            keys.write(&format!("{}\n", hex(&key)));
            key
        }
    };
    let mut nonce = [0u8; 12];
    keys.random(&mut nonce);
    seal::seal(&key, &nonce, secret)
}

/// `String.prototype.slice(0, units)`; a cut inside a surrogate pair cannot be written as Node writes it.
fn cut(text: &str, units: usize) -> Result<String, Refused> {
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        if used + c.len_utf16() > units {
            if used < units {
                return Err(Refused::Unsupported("a text cut inside a character"));
            }
            break;
        }
        used += c.len_utf16();
        out.push(c);
    }
    Ok(out)
}

fn trim(text: &str) -> &str {
    crate::js_data::trim(text)
}

fn is_number(value: Option<&Value>, check: impl Fn(f64) -> bool) -> bool {
    value.and_then(Value::as_f64).is_some_and(check)
}

fn time(value: Option<&Value>) -> bool {
    is_number(value, |n| n.is_finite() && n >= 0.0)
}

fn text_min1(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_str)
        .is_some_and(|text| !text.is_empty())
}

/// `storedWebhookSchema.parse`: the fields in the schema's order, extra fields dropped, a field out of shape making the
/// whole file unreadable unless the schema lets it fall back.
fn stored(value: &Value) -> Option<JsObject> {
    let row = value.as_object()?;
    let mut out = JsObject::default();
    let optional = |key: &str, ok: &dyn Fn(Option<&Value>) -> bool| -> Option<Option<Value>> {
        match row.get(key) {
            None => Some(None),
            Some(found) => ok(Some(found)).then(|| Some(found.clone())),
        }
    };
    let required = |key: &str, ok: &dyn Fn(Option<&Value>) -> bool| {
        ok(row.get(key)).then(|| row.get(key).cloned())
    };
    let string = |value: Option<&Value>| value.is_some_and(Value::is_string);
    let boolean = |value: Option<&Value>| value.is_some_and(Value::is_boolean);
    let fields: Vec<(&str, Option<Option<Value>>)> = vec![
        (
            "automationId",
            optional("automationId", &|v| {
                v.and_then(Value::as_str).is_some_and(|t| t.len() == 36)
            }),
        ),
        ("id", required("id", &text_min1)),
        ("endpointId", required("endpointId", &text_min1)),
        ("name", required("name", &string)),
        ("prompt", required("prompt", &string)),
        ("botId", required("botId", &text_min1)),
        (
            "runOn",
            required("runOn", &|v| v.is_some_and(|v| v == "maus" || v == "cloud")),
        ),
        (
            "delivery",
            optional("delivery", &|v| {
                v.is_some_and(|v| v == "run" || v == "post")
            }),
        ),
        ("groupId", optional("groupId", &text_min1)),
        ("enabled", required("enabled", &boolean)),
        ("createdAt", required("createdAt", &time)),
        ("updatedAt", required("updatedAt", &time)),
        ("lastReceivedAt", optional("lastReceivedAt", &time)),
        ("lastRunId", optional("lastRunId", &string)),
        ("resultsThreadId", optional("resultsThreadId", &text_min1)),
        (
            "preferredThreadId",
            optional("preferredThreadId", &text_min1),
        ),
        (
            "lastReportedThreadId",
            optional("lastReportedThreadId", &text_min1),
        ),
        (
            "deliveryCount",
            required("deliveryCount", &|v| {
                is_number(v, |n| n.fract() == 0.0 && n >= 0.0)
            }),
        ),
        (
            "verificationPending",
            optional("verificationPending", &boolean),
        ),
        ("verifiedAt", optional("verifiedAt", &time)),
    ];
    for (key, value) in fields {
        out.set(key, value?);
        if out.get(key).is_none() {
            out.delete(key);
        }
    }
    match row.get("verificationSample") {
        None => {}
        Some(sample) => {
            let sample = sample.as_object()?;
            let mut kept = Map::new();
            if !time(sample.get("receivedAt")) || !string(sample.get("preview")) {
                return None;
            }
            kept.insert("receivedAt".into(), sample["receivedAt"].clone());
            for key in ["eventName", "contentType"] {
                match sample.get(key) {
                    None => {}
                    Some(Value::String(text)) => {
                        kept.insert(key.into(), text.clone().into());
                    }
                    Some(_) => return None,
                }
            }
            kept.insert("preview".into(), sample["preview"].clone());
            out.set("verificationSample", Some(Value::Object(kept)));
        }
    }
    match row.get("eventTypes") {
        None => {}
        Some(Value::Array(items)) if items.len() <= 20 && items.iter().all(Value::is_string) => {
            out.set("eventTypes", Some(Value::Array(items.clone())));
        }
        Some(_) => return None,
    }
    if let Some(filter) = row
        .get("payloadFilter")
        .filter(|filter| validate_filter(filter))
    {
        out.set("payloadFilter", Some(filter.clone()));
    }
    if let Some(runs) = row.get("maxPendingRuns").filter(|runs| {
        is_number(Some(runs), |n| {
            n.fract() == 0.0 && (1.0..=50.0).contains(&n)
        })
    }) {
        out.set("maxPendingRuns", Some(runs.clone()));
    }
    if let Some(same) = row.get("sameConversation").filter(|same| same.is_boolean()) {
        out.set("sameConversation", Some(same.clone()));
    }
    let hash = row.get("secretHash").and_then(Value::as_str)?;
    if hash.len() != 64
        || !hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    out.set("secretHash", Some(hash.into()));
    match row.get("sealedSecret") {
        None => {}
        Some(found) if text_min1(Some(found)) => out.set("sealedSecret", Some(found.clone())),
        Some(_) => return None,
    }
    Some(out)
}

fn validate_filter(filter: &Value) -> bool {
    filter.as_object().is_some_and(|map| {
        map.len() <= validate::PAYLOAD_FILTER_MAX_FIELDS
            && map.iter().all(|(key, value)| {
                key.encode_utf16().count() <= 200
                    && value
                        .as_str()
                        .is_some_and(|v| v.encode_utf16().count() <= 200)
            })
    })
}

fn delivery_row(value: &Value) -> Option<Value> {
    let row = value.as_object()?;
    if !text_min1(row.get("key")) || !text_min1(row.get("runId")) || !time(row.get("at")) {
        return None;
    }
    let mut out = Map::new();
    out.insert("key".into(), row["key"].clone());
    out.insert("runId".into(), row["runId"].clone());
    match row.get("threadId") {
        None => {}
        Some(thread) if text_min1(Some(thread)) => {
            out.insert("threadId".into(), thread.clone());
        }
        Some(_) => return None,
    }
    out.insert("at".into(), row["at"].clone());
    Some(Value::Object(out))
}

const OUTCOMES: [&str; 5] = ["accepted", "captured", "duplicate", "ignored", "rejected"];

fn attempt_row(value: &Value) -> Option<Value> {
    let row = value.as_object()?;
    if !row.get("id").is_some_and(|id| text_min1(Some(id)))
        || !text_min1(row.get("webhookId"))
        || !time(row.get("receivedAt"))
        || !row
            .get("outcome")
            .and_then(Value::as_str)
            .is_some_and(|o| OUTCOMES.contains(&o))
        || !is_number(row.get("statusCode"), |n| {
            n.fract() == 0.0 && (100.0..=599.0).contains(&n)
        })
    {
        return None;
    }
    let mut out = Map::new();
    for key in ["id", "webhookId", "receivedAt", "outcome", "statusCode"] {
        out.insert(key.into(), row[key].clone());
    }
    for key in [
        "eventName",
        "preview",
        "deliveryId",
        "runId",
        "threadId",
        "reason",
    ] {
        match row.get(key) {
            None => {}
            Some(Value::String(text)) => {
                out.insert(key.into(), text.clone().into());
            }
            Some(_) => return None,
        }
    }
    Some(Value::Object(out))
}

/// What a request to the receiver carried.
#[derive(Default, Clone)]
pub struct Event {
    pub payload: Option<Value>,
    pub content_type: Option<String>,
    pub event_name: Option<String>,
    pub delivery_id: Option<String>,
    pub user_agent: Option<String>,
}

/// What the run book says of a webhook's runs: the run a delivery already went to, and how many have not finished.
pub trait RunBook {
    fn receipt(&self, webhook: &str, delivery: &str) -> Option<String>;
    fn unfinished(&self, webhook: &str) -> usize;
}

/// A delivery that cleared every check and now waits for its run to be queued.
pub struct Pending {
    pub webhook: Value,
    pub delivery_id: String,
    pub event: Event,
    pub by_person: bool,
    pub now: f64,
    pub prompt: String,
    at: usize,
}

pub enum Outcome {
    Done(Receipt),
    Run(Box<Pending>),
}

pub struct Webhooks {
    unreadable: bool,
    hooks: Vec<JsObject>,
    deliveries: Vec<Value>,
    attempts: Vec<Value>,
    deleted: Vec<(f64, JsObject)>,
    rate: HashMap<String, Vec<f64>>,
}

pub struct Created {
    pub webhook: Value,
    pub secret: String,
}

fn public(hook: &JsObject) -> Value {
    let mut shown = hook.clone();
    shown.delete("secretHash");
    shown.delete("sealedSecret");
    shown.to_value()
}

fn text_field(hook: &JsObject, key: &str) -> String {
    hook.get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

/// `serializePayload`.
fn serialize_payload(payload: &Value) -> String {
    let text = match payload {
        Value::String(text) => text.clone(),
        other => js_json::pretty(other),
    };
    if text.encode_utf16().count() <= MAX_EVENT_CHARS {
        return text;
    }
    let kept: String = cut(&text, MAX_EVENT_CHARS)
        .unwrap_or_else(|_| text.chars().take(MAX_EVENT_CHARS / 2).collect());
    format!("{kept}\n\n[Payload truncated by OpenMausBot]")
}

/// `previewPayload`.
fn preview(payload: &Value) -> String {
    let spaced: String = {
        let mut out = String::new();
        let mut gap = false;
        for c in serialize_payload(payload).chars() {
            if crate::js_data::is_whitespace(c) {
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
    };
    cut(&spaced, 2_000).unwrap_or_else(|_| spaced.chars().take(1_000).collect())
}

/// Every value at a dotted path; a list along the way is searched item by item unless the step is its index.
fn values_at<'a>(node: &'a Value, path: &[&str], out: &mut Vec<&'a Value>) {
    let Some((step, rest)) = path.split_first() else {
        match node {
            Value::Array(items) => out.extend(items.iter()),
            other => out.push(other),
        }
        return;
    };
    match node {
        Value::Array(items) => {
            if !step.is_empty() && step.bytes().all(|b| b.is_ascii_digit()) {
                if let Some(item) = step.parse::<usize>().ok().and_then(|at| items.get(at)) {
                    values_at(item, rest, out);
                }
            } else {
                for item in items {
                    values_at(item, path, out);
                }
            }
        }
        Value::Object(map) => {
            if let Some(next) = map.get(*step) {
                values_at(next, rest, out);
            }
        }
        _ => {}
    }
}

fn js_lower(text: &str) -> String {
    text.chars().flat_map(char::to_lowercase).collect()
}

/// `unmatchedPayloadField`.
fn unmatched_field(filter: Option<&Value>, payload: &Value) -> Option<String> {
    for (field, expected) in filter.and_then(Value::as_object).into_iter().flatten() {
        let want = js_lower(trim(expected.as_str().unwrap_or("")));
        let path: Vec<&str> = field.split('.').collect();
        let mut found = Vec::new();
        values_at(payload, &path, &mut found);
        let hit = found.iter().any(|value| {
            let text = match value {
                Value::String(text) => text.clone(),
                Value::Number(n) => n
                    .as_f64()
                    .map_or_else(|| n.to_string(), crate::cloud_send::manifest::js_number),
                Value::Bool(b) => b.to_string(),
                Value::Null => "null".to_owned(),
                _ => return false,
            };
            js_lower(trim(&text)) == want
        });
        if !hit {
            return Some(field.clone());
        }
    }
    None
}

/// `cleanInput` for the settings this backend keeps: a run on this computer or a post to the bot's chat.
fn clean_input(input: &dyn Fn(&str) -> Option<Value>) -> Result<JsObject, Refused> {
    let text = |key: &str| {
        input(key)
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default()
    };
    let name = cut(trim(&text("name")), 80)?;
    let prompt = cut(trim(&text("prompt")), 20_000)?;
    let bot = trim(&text("botId")).to_owned();
    let run_on = input("runOn").unwrap_or_else(|| "maus".into());
    if name.is_empty() {
        return Err(fail(400, "Give the webhook a name"));
    }
    if bot.is_empty() {
        return Err(fail(400, "Choose a MAUS"));
    }
    let mut events: Vec<String> = Vec::new();
    for item in input("eventTypes")
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
    {
        let item = cut(trim(item.as_str().unwrap_or("")), 200)?;
        if !item.is_empty() && !events.contains(&item) {
            events.push(item);
        }
    }
    events.truncate(20);
    let enabled = input("enabled") != Some(Value::Bool(false));
    let mut clean = JsObject::default();
    clean.set("name", Some(name.into()));
    clean.set("prompt", Some(prompt.into()));
    clean.set("botId", Some(bot.into()));
    clean.set("runOn", Some(run_on));
    clean.set("enabled", Some(enabled.into()));
    clean.set(
        "verificationPending",
        Some((!enabled && input("verificationPending") == Some(Value::Bool(true))).into()),
    );
    if !events.is_empty() {
        clean.set("eventTypes", Some(json!(events)));
    }
    if let Some(Value::Object(filter)) = input("payloadFilter") {
        let mut kept = Map::new();
        let mut count = 0;
        for (field, value) in &filter {
            let field = cut(trim(field), 200)?;
            let value = cut(trim(&crate::routines::js_to_string(value)), 200)?;
            if !field.is_empty() && !value.is_empty() {
                count += 1;
                kept.insert(field, value.into());
            }
        }
        if count > validate::PAYLOAD_FILTER_MAX_FIELDS {
            return Err(fail(400, "A payload filter takes at most 10 fields"));
        }
        if !kept.is_empty() {
            clean.set("payloadFilter", Some(Value::Object(kept)));
        }
    }
    if truthy(input("automationId").as_ref()) {
        if input("delivery") == Some("post".into())
            || truthy(input("groupId").as_ref())
            || truthy(input("sameConversation").as_ref())
        {
            return Err(fail(
                400,
                "Code routes cannot post to chat or choose a conversation",
            ));
        }
        return Err(Refused::Unsupported("code routes"));
    }
    if let Some(delivery) = input("delivery").filter(|d| truthy(Some(d))) {
        clean.set("delivery", Some(delivery));
    }
    let group = input("groupId")
        .and_then(|g| g.as_str().map(|g| trim(g).to_owned()))
        .unwrap_or_default();
    if !group.is_empty() && clean.get("delivery") != Some(&"post".into()) {
        return Err(fail(
            400,
            "a webhook room is only for delivery \"post\" webhooks",
        ));
    }
    if !group.is_empty() {
        return Err(Refused::Unsupported("room webhooks"));
    }
    if let Some(runs) = input("maxPendingRuns").filter(Value::is_number) {
        clean.set("maxPendingRuns", Some(runs));
    }
    if truthy(input("sameConversation").as_ref()) {
        clean.set("sameConversation", Some(true.into()));
    }
    Ok(clean)
}

/// The answer to a delivery the receiver accepted, captured, ignored or found a duplicate.
pub type Receipt = Map<String, Value>;

impl Webhooks {
    /// `webhooks.json` as Node reads it at start; an events file means code routes, which this backend does not keep.
    pub fn load(text: Option<&str>, events_file: bool, now: f64) -> Result<Self, Refused> {
        if events_file {
            return Err(Refused::Unsupported("code routes"));
        }
        let mut webhooks = Self {
            unreadable: false,
            hooks: Vec::new(),
            deliveries: Vec::new(),
            attempts: Vec::new(),
            deleted: Vec::new(),
            rate: HashMap::new(),
        };
        let Some(text) = text else {
            return Ok(webhooks);
        };
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let parsed = crate::json_input::from_str::<Value>(text)
            .ok()
            .and_then(|file| {
                let file = file.as_object()?.clone();
                if file.get("version") != Some(&json!(1)) {
                    return None;
                }
                let hooks = file
                    .get("webhooks")?
                    .as_array()?
                    .iter()
                    .map(stored)
                    .collect::<Option<Vec<_>>>()?;
                let deliveries = file
                    .get("deliveries")?
                    .as_array()?
                    .iter()
                    .map(delivery_row)
                    .collect::<Option<Vec<_>>>()?;
                let attempts = match file.get("attempts") {
                    None => Vec::new(),
                    Some(rows) => rows
                        .as_array()?
                        .iter()
                        .map(attempt_row)
                        .collect::<Option<Vec<_>>>()?,
                };
                let deleted = match file.get("deleted") {
                    None => Vec::new(),
                    Some(rows) => rows
                        .as_array()?
                        .iter()
                        .map(|row| {
                            let at = row.get("at").filter(|at| time(Some(at)))?.as_f64()?;
                            Some((at, stored(row.get("webhook")?)?))
                        })
                        .collect::<Option<Vec<_>>>()?,
                };
                Some((hooks, deliveries, attempts, deleted))
            });
        match parsed {
            Some((hooks, deliveries, attempts, deleted)) => {
                if hooks.iter().any(|hook| hook.get("automationId").is_some()) {
                    return Err(Refused::Unsupported("code routes"));
                }
                webhooks.hooks = hooks;
                webhooks.deliveries =
                    deliveries[deliveries.len().saturating_sub(MAX_DELIVERIES)..].to_vec();
                webhooks.attempts =
                    attempts[attempts.len().saturating_sub(MAX_ATTEMPTS)..].to_vec();
                webhooks.deleted = deleted
                    .into_iter()
                    .filter(|(at, _)| *at >= now - RESTORE_WINDOW_MS)
                    .collect();
            }
            None => webhooks.unreadable = true,
        }
        Ok(webhooks)
    }

    pub fn file_text(&self) -> Option<String> {
        if self.unreadable {
            return None;
        }
        let deleted: Vec<Value> = self
            .deleted
            .iter()
            .map(|(at, hook)| json!({ "at": number(*at), "webhook": hook.to_value() }))
            .collect();
        let file = json!({
            "version": 1,
            "webhooks": self.hooks.iter().map(JsObject::to_value).collect::<Vec<_>>(),
            "deliveries": self.deliveries,
            "attempts": self.attempts,
            "deleted": deleted,
        });
        Some(js_json::pretty(&file))
    }

    fn writable(&self) -> Result<(), Refused> {
        if self.unreadable {
            return Err(fail(
                503,
                "Saved webhooks could not be read. Repair webhooks.json before changing them.",
            ));
        }
        Ok(())
    }

    pub fn list(&self) -> Vec<Value> {
        self.hooks.iter().map(public).collect()
    }

    pub fn attempts(&self) -> Vec<Value> {
        self.attempts.clone()
    }

    fn find(&self, id: &str) -> Option<usize> {
        self.hooks
            .iter()
            .position(|hook| hook.get("id") == Some(&Value::from(id)))
    }

    fn by_endpoint(&self, endpoint: &str) -> Option<usize> {
        self.hooks
            .iter()
            .position(|hook| hook.get("endpointId") == Some(&Value::from(endpoint)))
    }

    pub fn exists(&self, id: &str) -> bool {
        self.find(id).is_some()
    }

    pub fn create(
        &mut self,
        body: &Value,
        now: f64,
        present: &dyn Fn(&str) -> bool,
        keys: &mut dyn Keys,
    ) -> Result<Created, Refused> {
        self.writable()?;
        let parsed = validate::parse(body, false).map_err(|message| fail(400, &message))?;
        let clean = clean_input(&|key| parsed.get(key).cloned())?;
        if !present(&text_field(&clean, "botId")) {
            return Err(fail(400, "That MAUS no longer exists"));
        }
        let mut secret = [0u8; 32];
        keys.random(&mut secret);
        let secret = format!("whsec_{}", base64url(&secret));
        let mut endpoint = [0u8; 12];
        let id = new_uuid(keys);
        keys.random(&mut endpoint);
        let mut hook = JsObject::default();
        hook.set("id", Some(id.into()));
        hook.set(
            "endpointId",
            Some(format!("wh_{}", base64url(&endpoint)).into()),
        );
        hook.assign(&clean);
        hook.set("secretHash", Some(hash_secret(&secret).into()));
        hook.set("sealedSecret", Some(sealed(keys, &secret).into()));
        hook.set("createdAt", Some(number(now)));
        hook.set("updatedAt", Some(number(now)));
        hook.set("deliveryCount", Some(json!(0)));
        self.hooks.insert(0, hook.clone());
        Ok(Created {
            webhook: public(&hook),
            secret,
        })
    }

    /// `WebhookManager.adopt`: another server's webhook under its own id. A new one gets an address and secret of its
    /// own here and starts switched off; one already here keeps its address, secret and switch and takes the rest.
    pub fn adopt(
        &mut self,
        record: &Value,
        now: f64,
        present: &dyn Fn(&str) -> bool,
        keys: &mut dyn Keys,
    ) -> Result<Value, Refused> {
        self.writable()?;
        let id = record["id"].as_str().unwrap_or_default();
        let held = self.find(id);
        if held.is_some_and(|at| self.hooks[at].get("automationId") != record.get("automationId")) {
            return Err(fail(409, "Different webhook action"));
        }
        let enabled =
            held.is_some_and(|at| self.hooks[at].get("enabled") == Some(&Value::Bool(true)));
        let clean = clean_input(&|key| match key {
            "enabled" => Some(Value::Bool(enabled)),
            "verificationPending" => None,
            _ => record.get(key).cloned(),
        })?;
        match clean.get("runOn").and_then(Value::as_str) {
            Some("maus") => {}
            Some("cloud") => return Err(Refused::Unsupported("a run on Cloud")),
            _ => return Err(fail(400, "Choose where this webhook runs")),
        }
        if !present(&text_field(&clean, "botId")) {
            return Err(fail(409, "Its bot is not on this server yet"));
        }
        let mut definition = clean;
        if truthy(record.get("resultsThreadId")) {
            definition.set("resultsThreadId", record.get("resultsThreadId").cloned());
        }
        let hook = if let Some(at) = held {
            let mut hook = self.hooks[at].clone();
            let pending = hook.get("verificationPending").cloned();
            for key in [
                "delivery",
                "groupId",
                "eventTypes",
                "payloadFilter",
                "maxPendingRuns",
                "sameConversation",
                "resultsThreadId",
            ] {
                hook.delete(key);
            }
            hook.assign(&definition);
            hook.set("verificationPending", pending);
            hook.set("updatedAt", Some(number(now)));
            self.hooks[at] = hook.clone();
            hook
        } else {
            let mut secret = [0u8; 32];
            keys.random(&mut secret);
            let secret = format!("whsec_{}", base64url(&secret));
            let mut endpoint = [0u8; 12];
            keys.random(&mut endpoint);
            let mut hook = JsObject::default();
            hook.set("id", Some(id.into()));
            hook.set(
                "endpointId",
                Some(format!("wh_{}", base64url(&endpoint)).into()),
            );
            hook.assign(&definition);
            hook.set("secretHash", Some(hash_secret(&secret).into()));
            hook.set("sealedSecret", Some(sealed(keys, &secret).into()));
            hook.set("createdAt", record.get("createdAt").cloned());
            hook.set("updatedAt", Some(number(now)));
            hook.set("deliveryCount", Some(json!(0)));
            self.hooks.insert(0, hook.clone());
            hook
        };
        Ok(public(&hook))
    }

    pub fn update(
        &mut self,
        id: &str,
        body: &Value,
        now: f64,
        present: &dyn Fn(&str) -> bool,
    ) -> Result<Option<Value>, Refused> {
        self.writable()?;
        let Some(at) = self.find(id) else {
            return Ok(None);
        };
        let patch = validate::parse(body, true).map_err(|message| fail(400, &message))?;
        let hook = self.hooks[at].clone();
        if patch
            .get("automationId")
            .is_some_and(|asked| Some(asked) != hook.get("automationId"))
        {
            return Err(fail(409, "Create a new webhook to change its code route"));
        }
        let either = |key: &str| {
            patch
                .get(key)
                .filter(|v| !v.is_null())
                .cloned()
                .or_else(|| hook.get(key).cloned())
        };
        let own = |key: &str| {
            if patch.contains_key(key) {
                patch.get(key).cloned()
            } else {
                hook.get(key).cloned()
            }
        };
        let field = |key: &str| match key {
            "automationId" => hook.get(key).cloned(),
            "groupId" | "payloadFilter" | "maxPendingRuns" => own(key),
            _ => either(key),
        };
        let clean = clean_input(&field)?;
        if !present(&text_field(&clean, "botId")) {
            return Err(fail(400, "That MAUS no longer exists"));
        }
        if patch
            .get("preferredThreadId")
            .is_some_and(|thread| truthy(Some(thread)))
        {
            return Err(Refused::Unsupported("a chosen conversation"));
        }
        let mut changed = hook.clone();
        let moved = clean.get("botId") != hook.get("botId");
        if moved {
            changed.delete("lastReportedThreadId");
            changed.delete("resultsThreadId");
        }
        if patch.get("preferredThreadId").is_some_and(Value::is_null) || moved {
            changed.delete("preferredThreadId");
        }
        changed.assign(&clean);
        changed.set("updatedAt", Some(number(now)));
        if clean
            .get("eventTypes")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty)
        {
            changed.delete("eventTypes");
        }
        for key in ["payloadFilter", "groupId", "maxPendingRuns"] {
            if clean.get(key).is_none() {
                changed.delete(key);
            }
        }
        if !truthy(clean.get("sameConversation")) {
            changed.delete("sameConversation");
        }
        self.hooks[at] = changed.clone();
        Ok(Some(public(&changed)))
    }

    pub fn remove(&mut self, id: &str, now: f64) -> Result<bool, Refused> {
        self.writable()?;
        let Some(at) = self.find(id) else {
            return Ok(false);
        };
        let hook = self.hooks.remove(at);
        let endpoint = text_field(&hook, "endpointId");
        let mut deleted: Vec<(f64, JsObject)> = self
            .deleted
            .drain(..)
            .filter(|(when, gone)| {
                *when >= now - RESTORE_WINDOW_MS && gone.get("id") != hook.get("id")
            })
            .collect();
        deleted.push((now, hook));
        let keep = deleted.len().saturating_sub(MAX_DELETED);
        self.deleted = deleted.split_off(keep);
        let prefix = format!("{endpoint}:");
        self.deliveries
            .retain(|delivery| !delivery["key"].as_str().unwrap_or("").starts_with(&prefix));
        self.attempts.retain(|attempt| attempt["webhookId"] != id);
        self.rate.remove(&endpoint);
        Ok(true)
    }

    pub fn rotate(
        &mut self,
        id: &str,
        now: f64,
        keys: &mut dyn Keys,
    ) -> Result<Option<Created>, Refused> {
        self.writable()?;
        let Some(at) = self.find(id) else {
            return Ok(None);
        };
        let mut secret = [0u8; 32];
        keys.random(&mut secret);
        let secret = format!("whsec_{}", base64url(&secret));
        let seal = sealed(keys, &secret);
        let hook = &mut self.hooks[at];
        hook.set("secretHash", Some(hash_secret(&secret).into()));
        hook.set("sealedSecret", Some(seal.into()));
        hook.set("updatedAt", Some(number(now)));
        Ok(Some(Created {
            webhook: public(hook),
            secret,
        }))
    }

    fn unseal(hook: &JsObject, key: Option<String>) -> Option<String> {
        let sealed = hook.get("sealedSecret").and_then(Value::as_str)?;
        let key = key_of(key)?;
        let secret = seal::unseal(&key, sealed)?;
        secret_matches(&secret, &text_field(hook, "secretHash")).then_some(secret)
    }

    /// `currentSecret(id, false)`: the webhook and the secret its address carries now, None for no such webhook.
    pub fn current(&self, id: &str, key: Option<String>) -> Option<(Value, Option<String>)> {
        let hook = &self.hooks[self.find(id)?];
        Some((public(hook), Self::unseal(hook, key)))
    }

    pub fn endpoint_of(created: &Value) -> String {
        created
            .get("endpointId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    }

    pub fn authorize(&self, endpoint: &str, secret: &str) -> bool {
        self.by_endpoint(endpoint)
            .is_some_and(|at| secret_matches(secret, &text_field(&self.hooks[at], "secretHash")))
    }

    /// `githubSecret`: Ok(secret) when GitHub's signature verifies over the raw bytes; Err(true) when the kept secret is gone.
    pub fn github_secret(
        &self,
        endpoint: &str,
        signature: &str,
        raw: &[u8],
        key: Option<String>,
    ) -> Option<Result<String, ()>> {
        use hmac::{Hmac, Mac};
        let hex_part = signature.strip_prefix("sha256=").filter(|h| {
            h.len() == 64
                && h.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })?;
        let hook = &self.hooks[self.by_endpoint(endpoint)?];
        let Some(secret) = Self::unseal(hook, key) else {
            return Some(Err(()));
        };
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).ok()?;
        mac.update(raw);
        let wanted: Vec<u8> = (0..32)
            .filter_map(|at| u8::from_str_radix(&hex_part[at * 2..at * 2 + 2], 16).ok())
            .collect();
        mac.verify_slice(&wanted).ok().map(|()| Ok(secret))
    }

    fn attempt(
        &self,
        hook: &JsObject,
        event: &Event,
        now: f64,
        keys: &mut dyn Keys,
        (outcome, status): (&str, u16),
        details: &[(&str, Option<String>)],
    ) -> Value {
        let mut attempt = Map::new();
        attempt.insert("id".into(), new_uuid(keys).into());
        attempt.insert(
            "webhookId".into(),
            hook.get("id").cloned().unwrap_or(Value::Null),
        );
        attempt.insert("receivedAt".into(), number(now));
        attempt.insert("outcome".into(), outcome.into());
        attempt.insert("statusCode".into(), status.into());
        if let Some(name) = event.event_name.as_deref().filter(|n| !n.is_empty()) {
            attempt.insert(
                "eventName".into(),
                cut(name, 200).unwrap_or_default().into(),
            );
        }
        if let Some(payload) = &event.payload {
            attempt.insert("preview".into(), preview(payload).into());
        }
        for (key, value) in details {
            if let Some(value) = value.as_deref().filter(|v| !v.is_empty()) {
                let value = if *key == "deliveryId" {
                    cut(value, 200).unwrap_or_default()
                } else {
                    value.to_owned()
                };
                attempt.insert((*key).into(), value.into());
            }
        }
        Value::Object(attempt)
    }

    fn push_attempt(&mut self, attempt: Value) {
        self.attempts.push(attempt);
        let extra = self.attempts.len().saturating_sub(MAX_ATTEMPTS);
        self.attempts.drain(..extra);
    }

    /// `recordUnauthorized`: one rolling record per burst, kept in memory until the next save.
    pub fn record_unauthorized(
        &mut self,
        endpoint: &str,
        event: &Event,
        unavailable: bool,
        now: f64,
        keys: &mut dyn Keys,
    ) {
        let Some(at) = self.by_endpoint(endpoint) else {
            return;
        };
        let hook = self.hooks[at].clone();
        let reason = if unavailable {
            "Replace this automation's address and update GitHub's Secret; the saved secret cannot be recovered."
        } else {
            UNAUTHORIZED_REASON
        };
        let id = hook.get("id").cloned();
        let last = self
            .attempts
            .iter()
            .rposition(|attempt| Some(&attempt["webhookId"]) == id.as_ref());
        let burst = last.map(|at| self.attempts[at].clone()).filter(|burst| {
            burst["outcome"] == "rejected"
                && burst["statusCode"] == 401
                && now - burst["receivedAt"].as_f64().unwrap_or(0.0) <= UNAUTHORIZED_BURST_MS
        });
        let words = |count: usize| {
            if count > 1 {
                format!("{reason} ({count} requests)")
            } else {
                reason.to_owned()
            }
        };
        match (burst, last) {
            (Some(burst), Some(at)) => {
                let before = burst["reason"].as_str().unwrap_or("");
                let count = before
                    .strip_suffix(" requests)")
                    .and_then(|rest| rest.rsplit_once('('))
                    .and_then(|(_, n)| {
                        n.parse::<usize>()
                            .ok()
                            .filter(|_| before.ends_with(" requests)"))
                    })
                    .unwrap_or(1)
                    + 1;
                let mut attempt = self.attempt(
                    &hook,
                    event,
                    now,
                    keys,
                    ("rejected", 401),
                    &[
                        ("reason", Some(words(count))),
                        ("deliveryId", event.delivery_id.clone()),
                    ],
                );
                attempt["id"] = burst["id"].clone();
                self.attempts[at] = attempt;
            }
            _ => {
                let attempt = self.attempt(
                    &hook,
                    event,
                    now,
                    keys,
                    ("rejected", 401),
                    &[
                        ("reason", Some(words(1))),
                        ("deliveryId", event.delivery_id.clone()),
                    ],
                );
                self.push_attempt(attempt);
            }
        }
    }

    /// `recordRejected` after the secret checked out; true when the file is saved.
    pub fn record_rejected(
        &mut self,
        endpoint: &str,
        status: u16,
        reason: &str,
        event: &Event,
        now: f64,
        keys: &mut dyn Keys,
    ) -> bool {
        let Some(at) = self.by_endpoint(endpoint) else {
            return false;
        };
        let hook = self.hooks[at].clone();
        let reason: String = cut(reason, 500).unwrap_or_default();
        let attempt = self.attempt(
            &hook,
            event,
            now,
            keys,
            ("rejected", status),
            &[
                ("reason", Some(reason)),
                ("deliveryId", event.delivery_id.clone()),
            ],
        );
        self.push_attempt(attempt);
        true
    }

    /// `receive` after `authorize`: the receipt, or the refusal the receiver answers (recorded as Node records it).
    pub fn receive(
        &mut self,
        endpoint: &str,
        event: &Event,
        now: f64,
        present: &dyn Fn(&str) -> bool,
        runs: &dyn RunBook,
        keys: &mut dyn Keys,
    ) -> Result<Outcome, Refused> {
        let at = self
            .by_endpoint(endpoint)
            .ok_or_else(|| fail(401, UNAUTHORIZED_REASON))?;
        let hook = self.hooks[at].clone();
        if hook.get("verificationPending") == Some(&Value::Bool(true))
            && hook.get("enabled") != Some(&Value::Bool(true))
        {
            let delivery = self.delivery_id(event, keys);
            let mut sample = Map::new();
            sample.insert("receivedAt".into(), number(now));
            sample.insert(
                "preview".into(),
                preview(event.payload.as_ref().unwrap_or(&Value::Null)).into(),
            );
            if let Some(name) = event.event_name.as_deref().filter(|n| !n.is_empty()) {
                sample.insert("eventName".into(), cut(name, 200)?.into());
            }
            if let Some(kind) = event.content_type.as_deref().filter(|k| !k.is_empty()) {
                sample.insert("contentType".into(), cut(kind, 200)?.into());
            }
            let attempt = self.attempt(
                &hook,
                event,
                now,
                keys,
                ("captured", 202),
                &[
                    ("deliveryId", Some(delivery.clone())),
                    (
                        "reason",
                        Some("Test event captured; enable the webhook to start MAUS tasks".into()),
                    ),
                ],
            );
            let hook = &mut self.hooks[at];
            hook.set("verificationPending", Some(false.into()));
            hook.set("verifiedAt", Some(number(now)));
            hook.set("lastReceivedAt", Some(number(now)));
            hook.set("updatedAt", Some(number(now)));
            hook.set("verificationSample", Some(Value::Object(sample)));
            self.push_attempt(attempt);
            let mut receipt = Map::new();
            receipt.insert("deliveryId".into(), delivery.into());
            receipt.insert("duplicate".into(), false.into());
            receipt.insert("captured".into(), true.into());
            return Ok(Outcome::Done(receipt));
        }
        match self.admit(at, event, false, now, (present, runs), keys) {
            Ok(outcome) => Ok(outcome),
            Err(Refused::Status(status, message)) => {
                let hook = self.hooks[at].clone();
                let attempt = self.attempt(
                    &hook,
                    event,
                    now,
                    keys,
                    ("rejected", status),
                    &[
                        ("reason", Some(cut(&message, 500).unwrap_or_default())),
                        ("deliveryId", event.delivery_id.clone()),
                    ],
                );
                self.push_attempt(attempt);
                Err(Refused::Status(status, message))
            }
            Err(other) => Err(other),
        }
    }

    fn delivery_id(&self, event: &Event, keys: &mut dyn Keys) -> String {
        let asked = cut(trim(event.delivery_id.as_deref().unwrap_or("")), 200).unwrap_or_default();
        if asked.is_empty() {
            new_uuid(keys)
        } else {
            asked
        }
    }

    /// `admit`, then the run or post this backend does not make.
    fn admit(
        &mut self,
        at: usize,
        event: &Event,
        by_person: bool,
        now: f64,
        (present, runs): (&dyn Fn(&str) -> bool, &dyn RunBook),
        keys: &mut dyn Keys,
    ) -> Result<Outcome, Refused> {
        let hook = self.hooks[at].clone();
        if hook.get("enabled") != Some(&Value::Bool(true)) && !by_person {
            return Err(fail(409, "This webhook is paused"));
        }
        if !present(&text_field(&hook, "botId")) {
            return Err(fail(410, "The assigned MAUS no longer exists"));
        }
        let ignore = |this: &mut Self, keys: &mut dyn Keys, reason: String| {
            let delivery = this.delivery_id(event, keys);
            let attempt = this.attempt(
                &hook,
                event,
                now,
                keys,
                ("ignored", 202),
                &[
                    ("deliveryId", Some(delivery.clone())),
                    ("reason", Some(reason)),
                ],
            );
            this.push_attempt(attempt);
            let mut receipt = Map::new();
            receipt.insert("deliveryId".into(), delivery.into());
            receipt.insert("duplicate".into(), false.into());
            receipt.insert("ignored".into(), true.into());
            receipt
        };
        let allowed: Vec<String> = hook
            .get("eventTypes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        let name = event.event_name.clone().filter(|n| !n.is_empty());
        if !allowed.is_empty() && name.as_ref().is_none_or(|name| !allowed.contains(name)) {
            let reason = match &name {
                Some(name) => format!("Event type “{name}” is not enabled"),
                None => "Event type is missing".to_owned(),
            };
            return Ok(Outcome::Done(ignore(self, keys, reason)));
        }
        if !by_person
            && let Some(field) = unmatched_field(
                hook.get("payloadFilter"),
                event.payload.as_ref().unwrap_or(&Value::Null),
            )
        {
            return Ok(Outcome::Done(ignore(
                self,
                keys,
                format!("Field “{field}” does not match the payload filter"),
            )));
        }
        let asked = cut(trim(event.delivery_id.as_deref().unwrap_or("")), 200)?;
        if !asked.is_empty() {
            let key = format!("{}:{asked}", text_field(&hook, "endpointId"));
            let committed = runs.receipt(&text_field(&hook, "id"), &asked);
            let kept = self
                .deliveries
                .iter()
                .find(|delivery| delivery["key"] == key.as_str())
                .cloned();
            if let Some(found) = committed.map(|run| json!({ "runId": run })).or(kept) {
                let destination = match found.get("threadId") {
                    Some(thread) => ("threadId", thread.clone()),
                    None => ("runId", found["runId"].clone()),
                };
                let attempt = self.attempt(
                    &hook,
                    event,
                    now,
                    keys,
                    ("duplicate", 202),
                    &[
                        ("deliveryId", Some(asked.clone())),
                        (destination.0, destination.1.as_str().map(str::to_owned)),
                        ("reason", Some("Duplicate delivery ignored".into())),
                    ],
                );
                self.push_attempt(attempt);
                let mut receipt = Map::new();
                receipt.insert(destination.0.into(), destination.1);
                receipt.insert("deliveryId".into(), asked.into());
                receipt.insert("duplicate".into(), true.into());
                return Ok(Outcome::Done(receipt));
            }
        }
        if hook.get("delivery") == Some(&Value::from("post")) {
            return Err(Refused::Unsupported(POST_UNSUPPORTED));
        }
        let limit = hook
            .get("maxPendingRuns")
            .and_then(Value::as_f64)
            .unwrap_or(DEFAULT_MAX_PENDING_RUNS);
        let unfinished = runs.unfinished(&text_field(&hook, "id"));
        if unfinished as f64 >= limit {
            return Err(fail(
                429,
                &format!(
                    "This webhook already has {unfinished} unfinished {} (its limit is {limit}). Retry after one finishes, or raise \"Unfinished tasks at once\" in the webhook's settings.",
                    if unfinished == 1 { "task" } else { "tasks" }
                ),
            ));
        }
        let endpoint = text_field(&hook, "endpointId");
        let mut recent: Vec<f64> = self
            .rate
            .get(&endpoint)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|at| now - at < RATE_WINDOW_MS)
            .collect();
        if recent.len() >= RATE_LIMIT {
            return Err(fail(429, "Webhook rate limit exceeded"));
        }
        recent.push(now);
        self.rate.insert(endpoint, recent);
        let delivery_id = {
            let asked = cut(trim(event.delivery_id.as_deref().unwrap_or("")), 200)?;
            if asked.is_empty() {
                new_uuid(keys)
            } else {
                asked
            }
        };
        let prompt = prompt::event_prompt(&hook, event, now, &delivery_id)?;
        Ok(Outcome::Run(Box::new(Pending {
            webhook: public(&hook),
            delivery_id,
            event: event.clone(),
            by_person,
            now,
            prompt,
            at,
        })))
    }

    /// `dispatch` after the run was queued: the delivery, the counts and the attempt are written down.
    pub fn accepted(
        &mut self,
        pending: &Pending,
        run: &str,
        now: f64,
        keys: &mut dyn Keys,
    ) -> Receipt {
        let hook = self.hooks[pending.at].clone();
        let endpoint = text_field(&hook, "endpointId");
        self.deliveries.push(json!({
            "key": format!("{endpoint}:{}", pending.delivery_id), "runId": run, "at": number(pending.now),
        }));
        let extra = self.deliveries.len().saturating_sub(MAX_DELIVERIES);
        self.deliveries.drain(..extra);
        let count = hook
            .get("deliveryCount")
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            + 1.0;
        let target = &mut self.hooks[pending.at];
        target.set("lastReceivedAt", Some(number(pending.now)));
        target.set("lastRunId", Some(run.into()));
        target.set("deliveryCount", Some(number(count)));
        target.set("updatedAt", Some(number(pending.now)));
        let attempt = self.attempt(
            &hook,
            &pending.event,
            now,
            keys,
            ("accepted", 202),
            &[
                ("deliveryId", Some(pending.delivery_id.clone())),
                ("runId", Some(run.to_owned())),
            ],
        );
        self.push_attempt(attempt);
        let mut receipt = Map::new();
        receipt.insert("runId".into(), run.into());
        receipt.insert("deliveryId".into(), pending.delivery_id.clone().into());
        receipt.insert("duplicate".into(), false.into());
        receipt
    }

    /// The run could not be queued: a delivery from the endpoint is recorded as rejected, the person's test is not.
    pub fn run_refused(
        &mut self,
        pending: &Pending,
        (status, message): (u16, &str),
        now: f64,
        keys: &mut dyn Keys,
    ) {
        if pending.by_person {
            return;
        }
        let hook = self.hooks[pending.at].clone();
        let attempt = self.attempt(
            &hook,
            &pending.event,
            now,
            keys,
            ("rejected", status),
            &[
                ("reason", Some(cut(message, 500).unwrap_or_default())),
                ("deliveryId", pending.event.delivery_id.clone()),
            ],
        );
        self.push_attempt(attempt);
    }

    /// `rememberReport`: the chat a run reported into is where this webhook's next runs report; true when it changed.
    pub fn remember_report(&mut self, id: &str, bot: &str, thread: &str) -> bool {
        let Some(hook) = self.hooks.iter_mut().find(|hook| {
            hook.get("id") == Some(&Value::from(id)) && hook.get("botId") == Some(&Value::from(bot))
        }) else {
            return false;
        };
        if hook.get("lastReportedThreadId") == Some(&Value::from(thread)) {
            return false;
        }
        hook.set("lastReportedThreadId", Some(thread.into()));
        true
    }

    /// The webhook with this id, as the list shows it.
    pub fn shown(&self, id: &str) -> Option<Value> {
        self.find(id).map(|at| public(&self.hooks[at]))
    }

    /// The test button: Node runs the webhook as its person would; this backend cannot start the run.
    pub fn test(
        &mut self,
        id: &str,
        now: f64,
        present: &dyn Fn(&str) -> bool,
        runs: &dyn RunBook,
        keys: &mut dyn Keys,
    ) -> Result<Option<Outcome>, Refused> {
        let Some(at) = self.find(id) else {
            return Ok(None);
        };
        let hook = self.hooks[at].clone();
        let name = hook
            .get("eventTypes")
            .and_then(Value::as_array)
            .and_then(|events| events.first())
            .and_then(Value::as_str)
            .unwrap_or("openmaus.test");
        let event = Event {
            payload: Some(json!({})),
            content_type: Some("application/json".into()),
            event_name: Some(name.to_owned()),
            delivery_id: Some(format!("test-{}", new_uuid(keys))),
            user_agent: Some("OpenMausBot webhook tester".into()),
        };
        self.admit(at, &event, true, now, (present, runs), keys)
            .map(Some)
    }
}

/// `webhookCredential`.
pub fn credential(base: &str, endpoint: &str, secret: &str) -> Value {
    let endpoint_url = format!(
        "{}/hooks/{endpoint}",
        base.strip_suffix('/').unwrap_or(base)
    );
    json!({ "endpointUrl": endpoint_url, "secret": secret, "url": format!("{endpoint_url}/{}", encode_component(secret)) })
}

/// `encodeURIComponent`: everything but `A-Z a-z 0-9 - _ . ! ~ * ' ( )` is escaped.
fn encode_component(text: &str) -> String {
    let mut out = String::new();
    for byte in text.as_bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(byte) {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests;
