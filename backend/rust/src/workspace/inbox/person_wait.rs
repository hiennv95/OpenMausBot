use super::js::{number, string, trim, truthy, utf16_lowercase, whitespace};
use regex::Regex;
use serde_json::Value;
use std::collections::HashSet;
use std::sync::LazyLock;

const FIRST_HOUR_OFFER_KEY: &str = "first-hour-";
const REVIEW_CARDS: [&str; 9] = [
    "skillRequest",
    "skillBatch",
    "routineRequest",
    "profileRequest",
    "modelRequest",
    "teamSetupRequest",
    "mcpRequest",
    "quotaSwitch",
    "lendingLift",
];
const OPENING_MENTION_BOUNDARY: &str =
    "(*_~[{<'\"\u{2018}\u{201c}\u{3008}\u{300a}\u{300c}\u{300e}\u{3010}\u{ff08}";

static NAME_CONTINUES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[\p{L}\p{N}\p{M}_]").expect("mention name pattern"));
static PARAGRAPH_BREAK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\n[\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}]*\n")
        .expect("paragraph pattern")
});

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WaitKind {
    Approval,
    Question,
    Review,
    Password,
    SignIn,
    Connect,
}

#[derive(Clone, Debug)]
pub(super) struct Wait {
    pub(super) kind: WaitKind,
    pub(super) message_id: String,
    pub(super) at: Option<Value>,
    pub(super) label: String,
    pub(super) bot: Option<String>,
}

impl Wait {
    pub(super) fn at(&self) -> f64 {
        number(self.at.as_ref())
    }
}

fn field<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.get(key)
}

fn flag(value: &Value, key: &str) -> bool {
    truthy(field(value, key))
}

pub(super) fn card_kind(card: &Value) -> WaitKind {
    if REVIEW_CARDS.iter().any(|key| flag(card, key)) {
        WaitKind::Review
    } else if flag(card, "tool") {
        WaitKind::Approval
    } else {
        WaitKind::Question
    }
}

fn live_card_kind(card: Option<&Value>) -> Option<WaitKind> {
    let card = card?;
    (flag(card, "requestId")
        && !flag(card, "answered")
        && !flag(card, "dismissed")
        && !flag(card, "expired"))
    .then(|| card_kind(card))
}

fn first_text<'a>(values: impl IntoIterator<Item = Option<&'a Value>>) -> String {
    values
        .into_iter()
        .find(|value| truthy(*value))
        .and_then(|value| value?.as_str())
        .unwrap_or_default()
        .to_owned()
}

fn sign_in_waits(card: &Value) -> bool {
    [
        "done",
        "cancelled",
        "expired",
        "superseded",
        "answeredInChat",
    ]
    .iter()
    .all(|key| card.get(*key) != Some(&Value::Bool(true)))
}

pub(super) fn person_wait(row: &Value) -> Option<Wait> {
    let wait = |kind, label| Wait {
        kind,
        message_id: string(row.get("id")),
        at: row.get("at").cloned(),
        label,
        bot: row
            .get("from")
            .and_then(|from| from.get("botId"))
            .filter(|bot| truthy(Some(bot)))
            .map(|bot| string(Some(bot))),
    };
    let settled = |card: &Value, keys: &[&str]| keys.iter().any(|key| flag(card, key));
    match row.get("kind").and_then(Value::as_str) {
        Some("secret") => {
            let secret = row.get("secret").filter(|secret| truthy(Some(secret)))?;
            if settled(
                secret,
                &["provided", "dismissed", "superseded", "resumed", "stopped"],
            ) {
                return None;
            }
            Some(wait(WaitKind::Password, first_text([secret.get("label")])))
        }
        Some("signin") => {
            let sign_in = row.get("signIn").filter(|card| truthy(Some(card)))?;
            if !sign_in_waits(sign_in) || settled(sign_in, &["resumed", "stopped"]) {
                return None;
            }
            Some(wait(
                WaitKind::SignIn,
                first_text([sign_in.get("instruction"), sign_in.get("site")]),
            ))
        }
        Some("connector") => {
            let connector = row.get("connector").filter(|card| truthy(Some(card)))?;
            if connector.get("status").and_then(Value::as_str) == Some("connected")
                || settled(
                    connector,
                    &["dismissed", "superseded", "resumed", "stopped"],
                )
                || connector
                    .get("resumeKey")
                    .and_then(Value::as_str)
                    .is_some_and(|key| key.starts_with(FIRST_HOUR_OFFER_KEY))
            {
                return None;
            }
            Some(wait(
                WaitKind::Connect,
                first_text([connector.get("label")]),
            ))
        }
        Some("options") => {
            let card = row.get("card");
            if flag(row, "inbox")
                || card.is_some_and(|card| {
                    settled(card, &["quotaSwitch", "teamMemoryRequest", "autoApplied"])
                })
            {
                return None;
            }
            let kind = live_card_kind(card)?;
            let card = card?;
            Some(wait(
                kind,
                first_text([card.get("subtitle"), card.get("title")]),
            ))
        }
        _ => None,
    }
}

pub(super) fn person_wrote(row: &Value) -> bool {
    row.get("role").and_then(Value::as_str) == Some("user")
        && !flag(row, "peerAsk")
        && !flag(row, "relayed")
        && row.get("via").and_then(Value::as_str) != Some("api")
        && !flag(row, "automated")
}

fn is_mention_boundary(before: Option<u16>) -> bool {
    let Some(unit) = before else {
        return true;
    };
    char::from_u32(unit.into())
        .is_some_and(|before| whitespace(before) || OPENING_MENTION_BOUNDARY.contains(before))
}

pub(super) fn mentions_bot(text: &str, bot_name: &str) -> bool {
    let name: Vec<u16> = trim(bot_name).encode_utf16().collect();
    if text.is_empty() || name.is_empty() {
        return false;
    }
    let text: Vec<u16> = text.encode_utf16().collect();
    let lowered_name = utf16_lowercase(&name);
    (0..text.len())
        .filter(|&at| text[at] == u16::from(b'@'))
        .any(|at| {
            if !is_mention_boundary(at.checked_sub(1).map(|before| text[before])) {
                return false;
            }
            let after = &text[at + 1..];
            let prefix = &after[..name.len().min(after.len())];
            utf16_lowercase(prefix) == lowered_name
                && !NAME_CONTINUES.is_match(&String::from_utf16_lossy(&after[prefix.len()..]))
        })
}

fn bot_of(row: &Value) -> Option<&str> {
    row.get("from")?.get("botId")?.as_str()
}

pub(super) fn overtaken_questions(path: &[&Value], room: bool) -> HashSet<String> {
    let mut passed = HashSet::new();
    let mut replied_to = HashSet::new();
    let mut person_texts: Vec<&str> = Vec::new();
    let mut bots_after_latest: HashSet<&str> = HashSet::new();
    let mut bots_after_person: HashSet<&str> = HashSet::new();
    let mut spoke = false;
    for row in path.iter().rev() {
        if person_wrote(row) {
            spoke = true;
            if let Some(reply) = row.get("replyToId").filter(|id| truthy(Some(id))) {
                replied_to.insert(string(Some(reply)));
            }
            if let Some(text) = row
                .get("text")
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
            {
                person_texts.push(text);
            }
            bots_after_person.extend(bots_after_latest.drain());
            continue;
        }
        let actor = match row.get("kind").and_then(Value::as_str) {
            Some("digest") if row.get("turnSucceeded") == Some(&Value::Bool(true)) => row
                .get("digest")
                .and_then(|digest| digest.get("botId"))
                .filter(|bot| !bot.is_null())
                .map_or_else(|| bot_of(row), Value::as_str),
            Some("text") if row.get("role").and_then(Value::as_str) == Some("bot") => bot_of(row),
            _ => None,
        };
        if let Some(actor) = actor {
            bots_after_latest.insert(actor);
        }
        let question = person_wait(row).is_some_and(|wait| wait.kind == WaitKind::Question);
        let overtaken = if room {
            let id = string(row.get("id"));
            replied_to.contains(&id)
                || bot_of(row).is_some_and(|bot| bots_after_person.contains(bot))
                || row
                    .get("from")
                    .and_then(|from| from.get("name"))
                    .and_then(Value::as_str)
                    .is_some_and(|name| person_texts.iter().any(|text| mentions_bot(text, name)))
        } else {
            spoke
        };
        if question && overtaken {
            passed.insert(string(row.get("id")));
        }
    }
    passed
}

pub(super) fn resting_on_person(path: &[&Value], room: bool) -> Option<Wait> {
    let passed = overtaken_questions(path, room);
    path.iter()
        .rev()
        .filter_map(|row| person_wait(row))
        .find(|wait| wait.kind != WaitKind::Approval && !passed.contains(&wait.message_id))
}

fn routine_report(row: &Value) -> bool {
    row.get("role").and_then(Value::as_str) == Some("bot")
        && row.get("kind").and_then(Value::as_str) == Some("text")
        && row.get("automation").is_some()
        && row
            .get("automation")
            .is_some_and(|line| line.get("copyOf").is_none())
}

fn last_paragraph(text: &str) -> String {
    trim(PARAGRAPH_BREAK.split(trim(text)).last().unwrap_or_default()).to_owned()
}

pub(super) fn resting_routine_ask(path: &[&Value], since: f64) -> Option<Wait> {
    let mut settled = HashSet::new();
    for row in path.iter().rev() {
        if number(row.get("at")) < since || person_wrote(row) {
            return None;
        }
        let Some(line) = row
            .get("automation")
            .filter(|line| truthy(Some(line)) && routine_report(row))
        else {
            continue;
        };
        let routine = string(line.get("routineId"));
        if line.get("needsYou") != Some(&Value::Bool(true)) {
            settled.insert(routine);
        } else if !settled.contains(&routine) {
            let label = match line.get("question").and_then(Value::as_str) {
                Some(question) => question.to_owned(),
                None => last_paragraph(row.get("text").and_then(Value::as_str).unwrap_or_default()),
            };
            return Some(Wait {
                kind: WaitKind::Question,
                message_id: string(row.get("id")),
                at: row.get("at").cloned(),
                label,
                bot: None,
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn question(id: &str, at: u64, from: Value) -> Value {
        json!({ "id": id, "at": at, "role": "bot", "kind": "options", "from": from,
            "card": { "title": "Your bot has a question", "subtitle": "Which?", "options": [], "requestId": format!("r-{id}") } })
    }

    #[test]
    fn waits_follow_each_card_kind_and_its_settlement() {
        let card = question("q", 5, json!({ "botId": "b", "name": "Bea" }));
        let wait = person_wait(&card).unwrap();
        assert_eq!(
            (wait.kind, wait.label.as_str(), wait.bot.as_deref()),
            (WaitKind::Question, "Which?", Some("b"))
        );
        let mut tool = card.clone();
        tool["card"]["tool"] = json!("Bash");
        assert_eq!(person_wait(&tool).unwrap().kind, WaitKind::Approval);
        tool["card"]["mcpRequest"] = json!({});
        assert_eq!(person_wait(&tool).unwrap().kind, WaitKind::Review);
        for (key, value) in [
            ("answered", json!("allow")),
            ("dismissed", json!(true)),
            ("expired", json!(1)),
            ("requestId", json!("")),
        ] {
            let mut settled = card.clone();
            settled["card"][key] = value;
            assert!(person_wait(&settled).is_none(), "{key}");
        }
        let mut inbox = card.clone();
        inbox["inbox"] = json!({ "kind": "message" });
        assert!(person_wait(&inbox).is_none());
        let secret =
            json!({ "id": "s", "at": 1, "kind": "secret", "secret": { "label": "API key" } });
        assert_eq!(person_wait(&secret).unwrap().kind, WaitKind::Password);
        assert!(person_wait(&json!({ "id": "s", "kind": "secret", "secret": { "label": "k", "provided": true } })).is_none());
        let sign_in = json!({ "id": "i", "kind": "signin", "signIn": { "site": "example.com", "instruction": "" } });
        assert_eq!(person_wait(&sign_in).unwrap().label, "example.com");
        assert!(
            person_wait(
                &json!({ "id": "i", "kind": "signin", "signIn": { "site": "x", "done": true } })
            )
            .is_none()
        );
        let offer = json!({ "id": "c", "kind": "connector", "connector": { "label": "Gmail", "resumeKey": "first-hour-1" } });
        assert!(person_wait(&offer).is_none());
        let connect = json!({ "id": "c", "kind": "connector", "connector": { "label": "Gmail", "resumeKey": "k" } });
        assert_eq!(person_wait(&connect).unwrap().kind, WaitKind::Connect);
    }

    #[test]
    fn a_direct_question_is_passed_once_the_person_writes_after_it() {
        let asked = question("q", 1, json!({ "botId": "b" }));
        let api =
            json!({ "id": "u0", "role": "user", "kind": "text", "text": "via api", "via": "api" });
        let wrote = json!({ "id": "u1", "role": "user", "kind": "text", "text": "later" });
        assert!(overtaken_questions(&[&asked, &api], false).is_empty());
        assert_eq!(
            overtaken_questions(&[&asked, &wrote], false),
            HashSet::from(["q".to_owned()])
        );
        assert!(overtaken_questions(&[&wrote, &asked], false).is_empty());
        assert!(resting_on_person(&[&asked, &wrote], false).is_none());
        assert_eq!(
            resting_on_person(&[&wrote, &asked], false)
                .unwrap()
                .message_id,
            "q"
        );
    }

    #[test]
    fn a_room_question_is_passed_only_by_a_reply_a_mention_or_that_bot_speaking_later() {
        let asked = question("q", 1, json!({ "botId": "b", "name": "Bea" }));
        let other = json!({ "id": "u", "role": "user", "kind": "text", "text": "@Beatrice hello" });
        assert!(overtaken_questions(&[&asked, &other], true).is_empty());
        for text in ["hi @bea", "(@BEA) ok", "@Bea"] {
            let tagged = json!({ "id": "u", "role": "user", "kind": "text", "text": text });
            assert_eq!(
                overtaken_questions(&[&asked, &tagged], true).len(),
                1,
                "{text}"
            );
        }
        let url = json!({ "id": "u", "role": "user", "kind": "text", "text": "see /@Bea" });
        assert!(overtaken_questions(&[&asked, &url], true).is_empty());
        let reply =
            json!({ "id": "u", "role": "user", "kind": "text", "text": "x", "replyToId": "q" });
        assert_eq!(overtaken_questions(&[&asked, &reply], true).len(), 1);
        let spoke = json!({ "id": "t", "role": "bot", "kind": "text", "from": { "botId": "b" } });
        assert!(overtaken_questions(&[&asked, &spoke, &other], true).is_empty());
        assert_eq!(
            overtaken_questions(&[&asked, &other, &spoke], true).len(),
            1
        );
        let digest = json!({ "id": "d", "role": "bot", "kind": "digest", "turnSucceeded": true, "digest": { "botId": "b" } });
        assert_eq!(
            overtaken_questions(&[&asked, &other, &digest], true).len(),
            1
        );
    }

    #[test]
    fn a_routine_question_rests_until_a_later_report_or_the_person_settles_it() {
        let ask = json!({ "id": "a", "at": 10, "role": "bot", "kind": "text", "text": "Report\n\n \nShould I continue?",
            "automation": { "routineId": "r", "needsYou": true } });
        let wait = resting_routine_ask(&[&ask], 0.0).unwrap();
        assert_eq!(
            (wait.message_id.as_str(), wait.label.as_str()),
            ("a", "Should I continue?")
        );
        assert!(resting_routine_ask(&[&ask], 11.0).is_none());
        let report = json!({ "id": "b", "at": 12, "role": "bot", "kind": "text", "automation": { "routineId": "r" } });
        assert!(resting_routine_ask(&[&ask, &report], 0.0).is_none());
        let copy = json!({ "id": "c", "at": 12, "role": "bot", "kind": "text", "automation": { "routineId": "r", "copyOf": "a" } });
        assert_eq!(
            resting_routine_ask(&[&ask, &copy], 0.0).unwrap().message_id,
            "a"
        );
        let wrote = json!({ "id": "u", "at": 13, "role": "user", "kind": "text" });
        assert!(resting_routine_ask(&[&ask, &wrote], 0.0).is_none());
    }
}
