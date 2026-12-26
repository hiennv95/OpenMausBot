//! The line a conversation shows once a stretch when its engine is signed out (`limit-notices.ts`,
//! `limit-takeover.ts` `tell`, `quota-switch.ts` `turnFailed`), and the stretch memory in `limit-notices.json`.
use crate::workspace::folder;
use omb_backend::workspace_lease::WorkspaceLease;
use regex::Regex;
use serde_json::{Map, Value};
use std::{io, sync::OnceLock};

const FILE: &str = "limit-notices.json";
const STRETCH_MS: u64 = 30 * 24 * 60 * 60_000;
const REPEAT_MS: u64 = 24 * 60 * 60_000;
const LIMIT: usize = 1024 * 1024;

/// `signedOutStop`: a refusal for want of a sign-in, unless the words say the account is out of credit or at its limit.
pub(super) fn signed_out_stop(stop_reason: Option<&str>, said: &str) -> bool {
    static MONEY: OnceLock<Regex> = OnceLock::new();
    let money = MONEY.get_or_init(|| {
        Regex::new(concat!(
            r"(?i)\bpayment required\b|\binsufficient (?:account )?(?:funds|balance|credits?)\b|\b(?:credit|account) balance is too low\b|\bout of credits?\b|\bno credits? (?:left|remaining)\b|\bused all (?:available |of (?:your|its) )?credits\b",
            r"|\busage limit\b|\breached your (?:specified )?(?:API )?usage limits\b|\bhit your (?:(?:[\w'’-]+) ){0,3}(?:limit|budget)\b|\b(?:weekly|daily|monthly|subscription|usage|session|5-hour) limit reached\b|\bout of (?:usage(?: credits)?|extra usage|credits)\b",
            r"|\b402\b|\bquota\b|\bbilling\b|\bsubscription\b",
        ))
        .expect("signed-out words")
    });
    stop_reason == Some("auth_required") && !money.is_match(said)
}

/// The engine's name as the person knows it: its own display name, else its driver's.
fn engine_name(config: &Value, instance: &str, driver: &str) -> String {
    config["instances"][instance]["displayName"]
        .as_str()
        .filter(|name| !name.is_empty())
        .unwrap_or(driver)
        .to_owned()
}

/// Whether a chosen backup might carry this bot on while `instance` is signed out. None can when each is that same
/// engine, one the saved engines no longer name, or one switched off; anything else might.
fn may_carry_on(bot: &Value, config: &Value, instance: &str) -> bool {
    let recovery = &config["automaticRecovery"];
    let engines = config["instances"]
        .as_object()
        .filter(|all| !all.is_empty());
    bot["fallback"]
        .as_array()
        .into_iter()
        .flatten()
        .chain((recovery["enabled"] == true).then(|| &recovery["backup"]))
        .filter(|backup| !backup.is_null())
        .any(|backup| {
            backup["instanceId"].as_str().is_none_or(|id| {
                id != instance
                    && engines.is_none_or(|all| {
                        all.get(id).is_some_and(|engine| engine["enabled"] != false)
                    })
            })
        })
}

fn instance_of<'a>(bot: &'a Value, config: &'a Value) -> Option<&'a str> {
    bot["modelSelection"]["instanceId"]
        .as_str()
        .or_else(|| config["defaultModelSelection"]["instanceId"].as_str())
}

/// `signedOutNoticeText` for a bot with no backup; the stuck list names every visible bot on the engine.
fn text(engine: &str, stuck: &[&str]) -> String {
    let shown = match stuck {
        [] => String::new(),
        [one] => (*one).to_owned(),
        many if many.len() > 3 => format!("{} and {} more", many[..3].join(", "), many.len() - 3),
        many => format!(
            "{} and {}",
            many[..many.len() - 1].join(", "),
            many[many.len() - 1]
        ),
    };
    let first = format!(
        "{engine} is signed out on this computer. Sign in again in Settings → AI to keep using it."
    );
    if stuck.is_empty() {
        return first;
    }
    let who = if stuck.len() == 1 {
        "it has"
    } else {
        "they have"
    };
    format!("{first} Until then {shown} can't run: {who} no backup.")
}

fn notices(root: &std::fs::File) -> io::Result<Map<String, Value>> {
    let mut told: Map<String, Value> = match folder::read(root, FILE, LIMIT) {
        Ok(bytes) => serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|value| value.as_object().cloned())
            .unwrap_or_default(),
        Err(cause) if cause.kind() == io::ErrorKind::NotFound => Map::new(),
        Err(cause) => return Err(cause),
    };
    told.retain(|_, end| end.as_f64().is_some_and(|end| end.is_finite()));
    Ok(told)
}

pub(super) fn worked(
    root: &std::fs::File,
    bot: &str,
    instance: &str,
    model: &str,
    signed_in: bool,
    freed: &[(String, String)],
) -> io::Result<()> {
    let mut told = notices(root)?;
    let before = told.len();
    if signed_in {
        let suffix = format!("\0signed-out\0{instance}");
        told.retain(|key, _| !key.ends_with(&suffix));
    }
    for who in [bot, &format!("incident\0{bot}")] {
        told.remove(&format!("{who}\0{instance}"));
        told.remove(&format!("{who}\0{instance}\0{model}"));
        for (provider, name) in freed {
            told.remove(&format!("{who}\0{provider}\0{name}"));
        }
    }
    if told.len() != before {
        folder::write_private_atomic(
            root,
            FILE,
            ".limit-notices-",
            Value::Object(told).to_string().as_bytes(),
        )?;
    }
    Ok(())
}

/// What to tell now, or nothing: the stretch was told already. A bot or engine that a backup might carry on is not told
/// here: moving the conversation to it is not ported.
pub(super) fn signed_out(
    lease: &WorkspaceLease,
    roster: &Value,
    config: &Value,
    (bot_id, instance, driver): (&str, &str, &str),
    now: u64,
) -> io::Result<Option<String>> {
    let bots: Vec<&Value> = roster.as_array().into_iter().flatten().collect();
    let Some(bot) = bots.iter().find(|bot| bot["id"] == bot_id) else {
        return Ok(None);
    };
    let on_engine: Vec<&&Value> = bots
        .iter()
        .filter(|one| one["hidden"] != true && instance_of(one, config) == Some(instance))
        .collect();
    if may_carry_on(bot, config, instance)
        || on_engine
            .iter()
            .any(|one| may_carry_on(one, config, instance))
    {
        return Ok(None);
    }
    let root = lease.open_root()?;
    let mut told = notices(&root)?;
    let live = |told: &Map<String, Value>| -> Map<String, Value> {
        told.iter()
            .filter(|(_, end)| end.as_f64().is_some_and(|end| end > now as f64))
            .map(|(key, end)| (key.clone(), end.clone()))
            .collect()
    };
    let stretch = format!("{bot_id}\u{0}signed-out\u{0}{instance}");
    let every = format!("every-bot\u{0}signed-out\u{0}{instance}");
    let known = told
        .get(&stretch)
        .and_then(Value::as_f64)
        .filter(|end| *end > now as f64);
    told = live(&told);
    let until = now + STRETCH_MS;
    told.insert(
        stretch,
        Value::from(known.map_or(until, |known| known.max(until as f64) as u64)),
    );
    let due = told
        .get(&every)
        .and_then(Value::as_f64)
        .is_none_or(|next| next <= now as f64 || next - now as f64 > REPEAT_MS as f64);
    if due {
        told = live(&told);
        told.insert(every, Value::from(now + REPEAT_MS));
    }
    folder::write_private_atomic(
        &root,
        FILE,
        ".limit-notices-",
        Value::Object(told).to_string().as_bytes(),
    )?;
    if known.is_some() && !due {
        return Ok(None);
    }
    let names: Vec<&str> = on_engine
        .iter()
        .filter_map(|one| one["name"].as_str())
        .collect();
    Ok(Some(text(&engine_name(config, instance, driver), &names)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sign_out_is_not_an_out_of_credit_account() {
        assert!(signed_out_stop(
            Some("auth_required"),
            "Codex isn't signed in on this computer."
        ));
        assert!(!signed_out_stop(
            Some("auth_required"),
            "You have used all of your credits"
        ));
        assert!(!signed_out_stop(
            Some("auth_required"),
            "402 Payment Required"
        ));
        assert!(!signed_out_stop(Some("error"), "not signed in"));
    }

    #[test]
    fn a_backup_that_cannot_take_over_leaves_the_bot_waiting() {
        let config = serde_json::json!({"instances": {
            "codex": {}, "claude": {}, "off": {"enabled": false},
        }});
        let bot = |backup: &str| serde_json::json!({"fallback": [{"instanceId": backup}]});
        for none in ["codex", "off", "removed"] {
            assert!(!may_carry_on(&bot(none), &config, "codex"), "{none}");
        }
        assert!(may_carry_on(&bot("claude"), &config, "codex"));
        assert!(may_carry_on(&bot("removed"), &Value::Null, "codex"));
        assert!(!may_carry_on(&Value::Null, &config, "codex"));
    }

    #[test]
    fn the_notice_lists_who_cannot_run() {
        assert_eq!(
            text("Codex", &["a"]),
            "Codex is signed out on this computer. Sign in again in Settings → AI to keep using it. Until then a can't run: it has no backup."
        );
        assert!(text("Codex", &["a", "b", "c"]).contains("a, b and c can't run: they have"));
        assert!(text("Codex", &["a", "b", "c", "d", "e"]).contains("a, b, c and 2 more"));
    }
}
