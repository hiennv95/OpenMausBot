//! `POST /api/cloud-send/chats/settings` and `/chats/owner`: their bodies, and whether a request changes anything.

use super::bodies::VERIFY_IDS;
use super::chats::{Owner, Roster, array};
use serde_json::Value;

pub const SETTINGS_BODY_MAX: usize = 1024 * 1024;
pub const OWNER_BODY_MAX: usize = 2 * 1024 * 1024;

fn length(text: &str) -> usize {
    text.chars().count()
}

fn thread_id(value: &Value) -> Option<String> {
    let text = value.as_str()?;
    ((1..=200).contains(&text.len())
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')))
    .then(|| text.to_owned())
}

/// `{ v: 1, conversations: [{ threadId, ids }] }`, at most 5000 ids of each and 10000 in all.
pub fn owner_ids(body: &Value) -> Option<Vec<(String, Vec<String>)>> {
    let object = body.as_object()?;
    (object.get("v")?.as_f64() == Some(1.0)).then_some(())?;
    let list = object
        .get("conversations")?
        .as_array()
        .filter(|list| list.len() <= 200)?;
    let mut total = 0;
    let mut out = Vec::new();
    for entry in list {
        let entry = entry.as_object()?;
        let ids = entry
            .get("ids")?
            .as_array()
            .filter(|ids| ids.len() <= VERIFY_IDS)?
            .iter()
            .map(|id| {
                id.as_str()
                    .filter(|id| length(id) <= 200)
                    .map(str::to_owned)
            })
            .collect::<Option<Vec<_>>>()?;
        total += ids.len();
        out.push((thread_id(entry.get("threadId")?)?, ids));
    }
    (total <= 2 * VERIFY_IDS).then_some(out)
}

/// What a conversation's settings carry, as far as Node's schema keeps it.
pub struct Setting {
    pub thread: String,
    pub model: bool,
    pub approval: bool,
    pub snoozed: bool,
    pub project: Option<String>,
    pub turn_timeout: bool,
    pub audience_floor: bool,
}

fn settings_of(value: &Value) -> Option<Setting> {
    let entry = value.as_object()?;
    let kept = entry.get("settings")?.as_object()?;
    let model = match kept.get("modelSelection") {
        None => false,
        Some(Value::Object(model)) => (model
            .get("instanceId")?
            .as_str()
            .is_some_and(|id| length(id) <= 128)
            && model
                .get("model")?
                .as_str()
                .is_some_and(|name| length(name) <= 500))
        .then_some(true)?,
        Some(_) => return None,
    };
    let approval = match kept.get("approvalMode") {
        None => false,
        Some(Value::String(mode)) if matches!(mode.as_str(), "ask" | "edits" | "auto" | "full") => {
            true
        }
        Some(_) => return None,
    };
    if kept
        .get("autoApprove")
        .is_some_and(|flag| !flag.is_boolean())
    {
        return None;
    }
    let snoozed = match kept.get("snoozedUntil") {
        None => false,
        Some(number) => number
            .as_f64()
            .filter(|at| at.is_finite() && *at >= 0.0)
            .map(|_| true)?,
    };
    let project = match kept.get("projectId") {
        None => None,
        Some(Value::String(id)) if length(id) <= 128 => Some(id.clone()),
        Some(_) => return None,
    };
    let turn_timeout = match kept.get("turnTimeoutMinutes") {
        None => false,
        Some(number) => number
            .as_f64()
            .filter(|minutes| minutes.fract() == 0.0 && (1.0..=1440.0).contains(minutes))
            .map(|_| true)?,
    };
    Some(Setting {
        thread: thread_id(entry.get("threadId")?)?,
        model,
        approval,
        snoozed,
        project,
        turn_timeout,
        audience_floor: kept.contains_key("audienceFloor"),
    })
}

/// `{ v: 1, conversations: [{ threadId, settings }] }`, at most 500; None when Node's schema refuses it.
pub fn settings(body: &Value) -> Option<Vec<Setting>> {
    let object = body.as_object()?;
    (object.get("v")?.as_f64() == Some(1.0)).then_some(())?;
    object
        .get("conversations")?
        .as_array()
        .filter(|list| list.len() <= 500)?
        .iter()
        .map(settings_of)
        .collect()
}

fn lacks(task: &Value, key: &str) -> bool {
    task.get(key).is_none()
}

/// True when Node could change a conversation for any of these: a setting its task lacks, taking every model and approval
/// level this server could have. When false, Node answers `changed: 0` and writes nothing.
pub fn could_change(roster: &Roster, asked: &[Setting]) -> bool {
    asked.iter().any(|one| match roster.owner(&one.thread) {
        Some(Owner::Bot(bot)) => array(bot, "tasks")
            .iter()
            .find(|task| task["threadId"] == one.thread.as_str())
            .is_some_and(|task| {
                (lacks(task, "modelSelection") && one.model)
                    || (lacks(task, "approvalMode") && one.approval)
                    || (lacks(task, "snoozedUntil") && one.snoozed)
                    || (lacks(task, "projectId")
                        && one.project.as_deref().is_some_and(|id| {
                            !id.is_empty()
                                && array(bot, "projects")
                                    .iter()
                                    .any(|project| project["id"] == id)
                        }))
            }),
        Some(Owner::Room(room)) => {
            one.audience_floor
                || (one.turn_timeout
                    && array(room, "tasks")
                        .iter()
                        .find(|task| task["threadId"] == one.thread.as_str())
                        .is_some_and(|task| lacks(task, "turnTimeoutMinutes")))
        }
        None => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn asked(settings: Value) -> Vec<Setting> {
        settings_body(json!({"v": 1, "conversations": [{"threadId": "t1", "settings": settings}]}))
            .unwrap()
    }

    fn settings_body(body: Value) -> Option<Vec<Setting>> {
        settings(&body)
    }

    #[test]
    fn a_setting_the_task_lacks_could_change_it_and_one_it_has_could_not() {
        let bots = vec![
            json!({"id": "b1", "threadId": "t1", "projects": [{"id": "p"}],
            "tasks": [{"threadId": "t1", "modelSelection": {"instanceId": "x", "model": "y"}, "approvalMode": "ask"}]}),
        ];
        let rooms = vec![
            json!({"id": "r1", "threadId": "rt", "tasks": [{"threadId": "rt", "turnTimeoutMinutes": 5}]}),
        ];
        let roster = Roster {
            bots: &bots,
            rooms: &rooms,
        };
        assert!(!could_change(
            &roster,
            &asked(
                json!({"modelSelection": {"instanceId": "x", "model": "y"}, "approvalMode": "auto", "autoApprove": true})
            )
        ));
        assert!(could_change(&roster, &asked(json!({"snoozedUntil": 5}))));
        assert!(could_change(&roster, &asked(json!({"projectId": "p"}))));
        assert!(!could_change(&roster, &asked(json!({"projectId": "q"}))));
        assert!(!could_change(&roster, &asked(json!({"projectId": ""}))));
    }

    #[test]
    fn the_schema_takes_what_node_takes() {
        let bad = |settings: Value| {
            settings_body(
                json!({"v": 1, "conversations": [{"threadId": "t1", "settings": settings}]}),
            )
            .is_none()
        };
        assert!(bad(json!({"approvalMode": "other"})));
        assert!(bad(json!({"snoozedUntil": -1})));
        assert!(bad(json!({"turnTimeoutMinutes": 0})));
        assert!(bad(json!({"turnTimeoutMinutes": 1.5})));
        assert!(bad(json!({"modelSelection": {"instanceId": "x"}})));
        assert!(!bad(json!({"audienceFloor": null, "extra": 1})));
        assert!(
            owner_ids(&json!({"v": 1, "conversations": [{"threadId": "t", "ids": ["a"]}]}))
                .is_some()
        );
        assert!(owner_ids(&json!({"v": 1, "conversations": [{"threadId": "t"}]})).is_none());
    }
}
