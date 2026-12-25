use omb_backend::js_data;
use serde_json::{Map, Value};

pub(super) const MAX_GRANTS: usize = 64;

fn object<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a Map<String, Value>> {
    let map = value.as_object()?;
    map.keys()
        .all(|key| keys.contains(&key.as_str()))
        .then_some(map)
}

fn utf16(text: &str) -> usize {
    text.encode_utf16().count()
}

fn text<'a>(map: &'a Map<String, Value>, key: &str, min: usize, max: usize) -> Option<&'a str> {
    let text = map.get(key)?.as_str()?;
    (min..=max).contains(&utf16(text)).then_some(text)
}

fn url_safe(text: &str, min: usize, max: usize, extra: &str) -> bool {
    (min..=max).contains(&text.len())
        && text.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || byte == b'_'
                || byte == b'-'
                || extra.as_bytes().contains(&byte)
        })
}

fn challenge(map: &Map<String, Value>, key: &str) -> Option<String> {
    let value = map.get(key)?.as_str()?;
    (value.len() == 43 && url_safe(value, 43, 43, "")).then(|| value.to_owned())
}

fn installation(map: &Map<String, Value>) -> Option<String> {
    let value = map.get("installation")?.as_str()?;
    let rest = value.strip_prefix("mbx_")?;
    (rest.len() == 22 && url_safe(rest, 22, 22, "")).then(|| value.to_owned())
}

fn place_key(value: &Value) -> Option<&str> {
    let key = value.as_str()?;
    let (left, right) = key.split_once(':')?;
    let word = |part: &str, extra: &str| {
        !part.is_empty()
            && part.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || byte == b'_' || extra.as_bytes().contains(&byte)
            })
    };
    ((3..=200).contains(&key.len()) && word(left, ".@-") && word(right, "-")).then_some(key)
}

fn place_key_of<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    place_key(map.get(key)?)
}

pub(super) struct Start {
    pub(super) challenge: String,
    pub(super) grant_challenge: String,
    pub(super) installation: String,
    pub(super) device_name: String,
    pub(super) extension_version: String,
}

pub(super) fn start(body: &Value) -> Option<Start> {
    let map = object(
        body,
        &[
            "pkceChallenge",
            "pkceMethod",
            "grantChallenge",
            "installation",
            "deviceName",
            "extensionVersion",
        ],
    )?;
    if map.get("pkceMethod")?.as_str()? != "S256" {
        return None;
    }
    let version = text(map, "extensionVersion", 1, usize::MAX)?;
    let parts: Vec<&str> = version.split('.').collect();
    if parts.len() != 3
        || !parts.iter().all(|part| {
            (1..=9).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_digit())
        })
    {
        return None;
    }
    Some(Start {
        challenge: challenge(map, "pkceChallenge")?,
        grant_challenge: challenge(map, "grantChallenge")?,
        installation: installation(map)?,
        device_name: text(map, "deviceName", 1, 200)?.to_owned(),
        extension_version: version.to_owned(),
    })
}

pub(super) fn collect(body: &Value) -> Option<String> {
    let map = object(body, &["verifier"])?;
    let verifier = map.get("verifier")?.as_str()?;
    url_safe(verifier, 43, 128, ".~").then(|| verifier.to_owned())
}

pub(super) fn confirm(body: &Value) -> Option<String> {
    let map = object(body, &["code"])?;
    text(map, "code", 1, 32).map(str::to_owned)
}

pub(super) fn remove(body: &Value) -> Option<String> {
    installation(object(body, &["installation"])?)
}

pub(super) struct Renew {
    pub(super) installation: String,
    pub(super) places: Vec<String>,
    pub(super) challenge: String,
    pub(super) grant_challenge: String,
}

pub(super) fn renew(body: &Value) -> Option<Renew> {
    let map = object(
        body,
        &[
            "installation",
            "places",
            "pkceChallenge",
            "pkceMethod",
            "grantChallenge",
        ],
    )?;
    if map.get("pkceMethod")?.as_str()? != "S256" {
        return None;
    }
    let places = map.get("places")?.as_array()?;
    if !(1..=32).contains(&places.len()) {
        return None;
    }
    Some(Renew {
        installation: installation(map)?,
        places: places
            .iter()
            .map(|place| place_key(place).map(str::to_owned))
            .collect::<Option<_>>()?,
        challenge: challenge(map, "pkceChallenge")?,
        grant_challenge: challenge(map, "grantChallenge")?,
    })
}

pub(super) struct Allow {
    pub(super) grants: Vec<Value>,
    pub(super) failed: Vec<Value>,
    pub(super) computer_id: Value,
}

pub(super) fn allow(body: &Value) -> Option<Allow> {
    let map = object(body, &["grants", "failed", "computerId"])?;
    let grants = map.get("grants")?.as_array()?;
    let failed = map.get("failed")?.as_array()?;
    if grants.len() > MAX_GRANTS || failed.len() > MAX_GRANTS {
        return None;
    }
    let computer_id = match map.get("computerId") {
        None | Some(Value::Null) => Value::Null,
        Some(Value::String(id)) if (1..=128).contains(&utf16(id)) => Value::String(id.clone()),
        Some(_) => return None,
    };
    Some(Allow {
        grants: grants.iter().map(grant).collect::<Option<_>>()?,
        failed: failed
            .iter()
            .map(|entry| failure(entry).then(|| entry.clone()))
            .collect::<Option<_>>()?,
        computer_id,
    })
}

fn one_of(map: &Map<String, Value>, key: &str, words: &[&str]) -> bool {
    map.get(key)
        .and_then(Value::as_str)
        .is_some_and(|word| words.contains(&word))
}

fn failure(value: &Value) -> bool {
    let Some(map) = object(value, &["placeKey", "name", "reason"]) else {
        return false;
    };
    place_key_of(map, "placeKey").is_some()
        && text(map, "name", 1, 200).is_some()
        && one_of(
            map,
            "reason",
            &[
                "offline",
                "asleep",
                "needs-update",
                "not-allowed",
                "rate-limited",
                "needs-app",
                "error",
            ],
        )
}

fn expiry(map: &Map<String, Value>) -> bool {
    map.get("expiresAt")
        .and_then(Value::as_f64)
        .is_some_and(|at| at > 0.0 && at.fract() == 0.0 && at <= 9_007_199_254_740_991.0)
}

/// zod 4's `.email()` pattern, which `z.string().email().max(254)` applies.
fn email(address: &str) -> bool {
    let Some((local, domain)) = address.rsplit_once('@') else {
        return false;
    };
    let word = |part: &str, extra: &[u8]| {
        part.bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || extra.contains(&byte))
    };
    let parts: Vec<&str> = local.split('.').collect();
    let local_ok = parts
        .iter()
        .all(|part| !part.is_empty() && word(part, b"_'+-"))
        && !local.ends_with('\'');
    let labels: Vec<&str> = domain.split('.').collect();
    let domain_ok = labels.len() >= 2
        && labels[..labels.len() - 1].iter().all(|label| {
            label
                .bytes()
                .next()
                .is_some_and(|byte| byte.is_ascii_alphanumeric())
                && word(label, b"-")
        })
        && labels.last().is_some_and(|tld| {
            tld.len() >= 2 && tld.bytes().all(|byte| byte.is_ascii_alphabetic())
        });
    local_ok && domain_ok
}

/// One grant as zod 4 parses it: strict keys, and the origin trimmed with tabs and line breaks removed.
fn grant(value: &Value) -> Option<Value> {
    let keys = [
        "placeKey",
        "kind",
        "name",
        "color",
        "origin",
        "environmentId",
        "accountId",
        "role",
        "reach",
        "exchange",
    ];
    let map = object(value, &keys)?;
    place_key_of(map, "placeKey")?;
    if !one_of(
        map,
        "kind",
        &["computer", "cloud", "team", "workspace", "server"],
    ) || !one_of(map, "role", &["owner", "admin", "member"])
        || !one_of(map, "reach", &["direct", "desktop"])
    {
        return None;
    }
    text(map, "name", 1, 200)?;
    text(map, "environmentId", 1, 128)?;
    if map.contains_key("color") {
        text(map, "color", 0, 32)?;
    }
    if map.contains_key("accountId") {
        text(map, "accountId", 1, 128)?;
    }
    let origin = map.get("origin")?.as_str()?;
    let cleaned: String = js_data::trim(origin)
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();
    if url::Url::parse(js_data::trim(origin)).is_err() || utf16(&cleaned) > 2048 {
        return None;
    }
    let exchange = map.get("exchange")?;
    let kind = exchange.as_object()?.get("kind")?.as_str()?;
    let valid = match kind {
        "pair" | "workspace" => {
            let inner = object(exchange, &["kind", "code", "expiresAt"])?;
            text(inner, "code", 1, 256).is_some() && expiry(inner)
        }
        "email" => {
            let inner = object(exchange, &["kind", "email"])?;
            text(inner, "email", 1, 254).is_some_and(email)
        }
        "on-open" => object(exchange, &["kind"]).is_some(),
        _ => false,
    };
    if !valid {
        return None;
    }
    let mut kept = map.clone();
    kept.insert("origin".into(), Value::String(cleaned));
    Some(Value::Object(kept))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn grant_with(change: impl FnOnce(&mut Value)) -> Value {
        let mut value = json!({
            "placeKey": "computer:abc", "kind": "computer", "name": "Desk", "origin": "http://127.0.0.1:1",
            "environmentId": "env", "role": "owner", "reach": "direct", "exchange": { "kind": "on-open" },
        });
        change(&mut value);
        value
    }

    #[test]
    fn a_grant_is_strict_and_its_origin_is_cleaned() {
        assert!(grant(&grant_with(|_| {})).is_some());
        assert!(grant(&grant_with(|v| v["extra"] = json!(1))).is_none());
        assert!(grant(&grant_with(|v| v["origin"] = json!("not a url"))).is_none());
        assert!(
            grant(&grant_with(
                |v| v["exchange"] = json!({ "kind": "on-open", "x": 1 })
            ))
            .is_none()
        );
        let cleaned = grant(&grant_with(|v| v["origin"] = json!(" http://a\n.test "))).unwrap();
        assert_eq!(cleaned["origin"], "http://a.test");
    }

    #[test]
    fn emails_follow_the_zod_pattern() {
        for good in ["a@b.co", "a.b@c.d.ef", "o'neil+x@mail.example"] {
            assert!(email(good), "{good}");
        }
        for bad in [
            "a@b",
            "a..b@c.co",
            ".a@b.co",
            "a@-b.co",
            "a@b.c",
            "@b.co",
            "a b@c.co",
        ] {
            assert!(!email(bad), "{bad}");
        }
    }

    #[test]
    fn expiry_wants_a_positive_whole_number() {
        let at = |value: Value| expiry(json!({ "expiresAt": value }).as_object().unwrap());
        assert!(at(json!(5)) && at(json!(5.0)));
        assert!(!at(json!(0)) && !at(json!(-1)) && !at(json!(1.5)) && !at(json!("5")));
    }
}
