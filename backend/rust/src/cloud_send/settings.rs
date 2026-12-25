//! `POST /api/cloud-send/chats/settings` and `/chats/owner`: their bodies, and whether a request changes anything.

use super::audience;
use super::bodies::VERIFY_IDS;
use super::chats::{Owner, Roster, array};
use crate::engine::provider_fleet::ProviderFleet;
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
    pub model: Option<Value>,
    pub approval: Option<String>,
    pub snoozed: Option<Value>,
    pub project: Option<String>,
    pub turn_timeout: Option<u64>,
    pub audience_floor: Option<Value>,
}

fn settings_of(value: &Value) -> Option<Setting> {
    let entry = value.as_object()?;
    let kept = entry.get("settings")?.as_object()?;
    let model = match kept.get("modelSelection") {
        None => None,
        Some(Value::Object(model)) => (model
            .get("instanceId")?
            .as_str()
            .is_some_and(|id| length(id) <= 128)
            && model
                .get("model")?
                .as_str()
                .is_some_and(|name| length(name) <= 500))
        .then(|| Value::Object(model.clone()))
        .map(Some)?,
        Some(_) => return None,
    };
    let approval = match kept.get("approvalMode") {
        None => None,
        Some(Value::String(mode)) if matches!(mode.as_str(), "ask" | "edits" | "auto" | "full") => {
            Some(mode.clone())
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
        None => None,
        Some(number) => number
            .as_f64()
            .filter(|at| at.is_finite() && *at >= 0.0)
            .map(|at| {
                if at == 0.0 {
                    Value::from(0)
                } else {
                    number.clone()
                }
            }),
    };
    if kept.contains_key("snoozedUntil") && snoozed.is_none() {
        return None;
    }
    let project = match kept.get("projectId") {
        None => None,
        Some(Value::String(id)) if length(id) <= 128 => Some(id.clone()),
        Some(_) => return None,
    };
    let turn_timeout = match kept.get("turnTimeoutMinutes") {
        None => None,
        Some(number) => Some(
            number
                .as_f64()
                .filter(|minutes| minutes.fract() == 0.0 && (1.0..=1440.0).contains(minutes))
                .map(|minutes| minutes as u64)?,
        ),
    };
    Some(Setting {
        thread: thread_id(entry.get("threadId")?)?,
        model,
        approval,
        snoozed,
        project,
        turn_timeout,
        audience_floor: kept.get("audienceFloor").cloned(),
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

/// What a setting a conversation lacks takes from this computer's, for one bot conversation.
pub struct Adoption {
    /// The bot, or when `room` the room, that has the conversation.
    pub bot: String,
    pub room: bool,
    pub turn_timeout: Option<u64>,
    /// A room's floor after the sender's narrows it, when that differs from the room's.
    pub audience_floor: Option<Value>,
    pub thread: String,
    pub project: Option<String>,
    pub model: Option<Value>,
    pub approval: Option<String>,
    pub snooze: Option<Value>,
}

const MODEL: &str = "This server cannot tell whether the model instance a conversation names started: it is sure of that only for a Claude or Codex engine with no settings of its own.";
const FLEET: &str = "This server cannot read its configured model instances.";
const EDITS: [&str; 6] = [
    "claudeAgent",
    "grokAgent",
    "antigravityAgent",
    "qwenAgent",
    "geminiAgent",
    "hermesAgent",
];

/// An engine Node cannot have failed to create: its driver is given no settings it could refuse.
fn surely_runs(config: &Value, id: &str, driver: &str) -> bool {
    let own = &config["instances"][id]["config"];
    matches!(driver, "claudeAgent" | "codex")
        && (own.is_null() || own.as_object().is_some_and(serde_json::Map::is_empty))
}

/// Node's `adoptConversationSettings` for bot conversations: a setting a conversation lacks takes the sender's. Refused in words
/// when a model could be set that this server may or may not run; `fleet` is the model instances its configuration `config`
/// names, as Node's registry has them, and none when they cannot be read.
pub fn adoptions(
    roster: &Roster,
    asked: &[Setting],
    fleet: Option<&ProviderFleet>,
    config: &Value,
) -> Result<Vec<Adoption>, &'static str> {
    let driver = |id: &str| -> Option<&str> {
        fleet?
            .instances
            .iter()
            .find(|entry| entry.id == id)
            .map(|entry| entry.driver.as_str())
    };
    let mut out = Vec::new();
    for one in asked {
        match roster.owner(&one.thread) {
            Some(Owner::Bot(bot)) => {
                let Some(task) = array(bot, "tasks")
                    .iter()
                    .find(|task| task["threadId"] == one.thread.as_str())
                else {
                    continue;
                };
                let mut model = None;
                if let Some(wanted) = one.model.as_ref().filter(|_| lacks(task, "modelSelection")) {
                    let id = wanted["instanceId"].as_str().unwrap_or("");
                    match (fleet, driver(id)) {
                        (None, _) => return Err(FLEET),
                        (Some(_), Some(kind)) if surely_runs(config, id, kind) => {
                            model = Some(wanted.clone());
                        }
                        (Some(_), Some(kind))
                            if crate::engine::provider_fleet::builtin_driver(kind) =>
                        {
                            return Err(MODEL);
                        }
                        _ => {}
                    }
                }
                let selection = model
                    .as_ref()
                    .or_else(|| task.get("modelSelection"))
                    .or_else(|| bot.get("modelSelection"));
                let approval = one.approval.clone().filter(|mode| {
                    lacks(task, "approvalMode")
                        && (mode != "edits"
                            || selection
                                .and_then(|selection| selection["instanceId"].as_str())
                                .and_then(driver)
                                .is_some_and(|kind| EDITS.contains(&kind)))
                });
                let snooze = one.snoozed.clone().filter(|_| lacks(task, "snoozedUntil"));
                let project = one.project.clone().filter(|id| {
                    lacks(task, "projectId")
                        && !id.is_empty()
                        && array(bot, "projects")
                            .iter()
                            .any(|project| project["id"] == id.as_str())
                });
                if model.is_some() || approval.is_some() || snooze.is_some() || project.is_some() {
                    out.push(Adoption {
                        bot: bot["id"].as_str().unwrap_or("").to_owned(),
                        room: false,
                        turn_timeout: None,
                        audience_floor: None,
                        thread: one.thread.clone(),
                        project,
                        model,
                        approval,
                        snooze,
                    });
                }
            }
            Some(Owner::Room(room)) => {
                let floor = one.audience_floor.as_ref().and_then(|said| {
                    let held = room.get("audienceFloor").unwrap_or(&Value::Null);
                    let next = audience::narrowest(&[held, said]).to_value();
                    let held = if held.is_null() {
                        Value::from("everyone")
                    } else {
                        held.clone()
                    };
                    (!audience::same(&next, &held)).then_some(next)
                });
                let minutes = one.turn_timeout.filter(|_| {
                    array(room, "tasks")
                        .iter()
                        .find(|task| task["threadId"] == one.thread.as_str())
                        .is_some_and(|task| lacks(task, "turnTimeoutMinutes"))
                });
                if minutes.is_some() || floor.is_some() {
                    out.push(Adoption {
                        bot: room["id"].as_str().unwrap_or("").to_owned(),
                        room: true,
                        turn_timeout: minutes,
                        audience_floor: floor,
                        thread: one.thread.clone(),
                        project: None,
                        model: None,
                        approval: None,
                        snooze: None,
                    });
                }
            }
            None => {}
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::provider_fleet::provider_fleet;
    use serde_json::json;

    fn asked(settings: Value) -> Vec<Setting> {
        settings_body(json!({"v": 1, "conversations": [{"threadId": "t1", "settings": settings}]}))
            .unwrap()
    }

    fn settings_body(body: Value) -> Option<Vec<Setting>> {
        settings(&body)
    }

    #[test]
    fn a_setting_the_task_lacks_is_adopted_and_one_it_has_is_not() {
        let bots = vec![
            json!({"id": "b1", "threadId": "t1", "modelSelection": {"instanceId": "x", "model": "y"}, "projects": [{"id": "p"}],
            "tasks": [{"threadId": "t1", "approvalMode": "ask"}, {"threadId": "t2"}]}),
        ];
        let rooms = vec![
            json!({"id": "r1", "threadId": "rt", "tasks": [{"threadId": "rt", "turnTimeoutMinutes": 5}]}),
        ];
        let roster = Roster {
            bots: &bots,
            rooms: &rooms,
        };
        let config = json!({"instances": {"claude": {"driver": "claudeAgent", "config": {"cli": "c"}}, "x": {"driver": "codex", "config": {}}, "gone": {"driver": "retired"}}});
        let fleet = provider_fleet(&serde_json::to_vec(&config).unwrap()).unwrap();
        let taken = |settings: Value| adoptions(&roster, &asked(settings), Some(&fleet), &config);
        assert!(taken(json!({"approvalMode": "auto"})).unwrap().is_empty());
        let snoozed = &mut asked(json!({"snoozedUntil": 5}));
        snoozed[0].thread = "t2".into();
        let adopted = adoptions(&roster, snoozed, Some(&fleet), &config).unwrap();
        assert_eq!(adopted[0].snooze, Some(json!(5)));
        assert_eq!(
            taken(json!({"projectId": "p"})).unwrap()[0]
                .project
                .as_deref(),
            Some("p")
        );
        assert!(taken(json!({"projectId": "q"})).unwrap().is_empty());
        assert!(taken(json!({"modelSelection": {"instanceId": "claude", "model": "m"}})).is_err());
        let mut unset = asked(json!({"modelSelection": {"instanceId": "x", "model": "m"}}));
        unset[0].thread = "t2".into();
        let adopted = adoptions(&roster, &unset, Some(&fleet), &config).unwrap();
        assert_eq!(
            adopted[0].model,
            Some(json!({"instanceId": "x", "model": "m"}))
        );
        assert!(
            taken(json!({"modelSelection": {"instanceId": "nobody", "model": "m"}}))
                .unwrap()
                .is_empty()
        );
        assert!(
            taken(json!({"modelSelection": {"instanceId": "gone", "model": "m"}}))
                .unwrap()
                .is_empty()
        );
        assert!(
            adoptions(
                &roster,
                &asked(json!({"modelSelection": {"instanceId": "claude", "model": "m"}})),
                None,
                &Value::Null
            )
            .is_err()
        );
    }

    #[test]
    fn a_room_takes_a_time_limit_it_lacks_and_a_floor_that_narrows_it() {
        let rooms = vec![
            json!({"id": "r1", "threadId": "rt", "audienceFloor": "admins", "tasks": [{"threadId": "rt"}, {"threadId": "rs", "turnTimeoutMinutes": 5}]}),
        ];
        let roster = Roster {
            bots: &[],
            rooms: &rooms,
        };
        let taken = |thread: &str, settings: Value| {
            let mut one = asked(settings);
            one[0].thread = thread.into();
            adoptions(&roster, &one, None, &Value::Null)
        };
        let adopted = taken("rt", json!({"turnTimeoutMinutes": 7})).unwrap();
        assert!(adopted[0].room && adopted[0].turn_timeout == Some(7) && adopted[0].bot == "r1");
        assert!(
            taken("rs", json!({"turnTimeoutMinutes": 7}))
                .unwrap()
                .is_empty()
        );
        for kept in [json!(null), json!("everyone"), json!("admins")] {
            assert!(
                taken("rt", json!({"audienceFloor": kept}))
                    .unwrap()
                    .is_empty()
            );
        }
        let narrowed = taken("rt", json!({"audienceFloor": {"people": ["a@b.co"]}})).unwrap();
        assert!(narrowed.is_empty(), "admins only is already narrower");
        let rooms = vec![json!({"id": "r2", "threadId": "rt", "tasks": [{"threadId": "rt"}]})];
        let roster = Roster {
            bots: &[],
            rooms: &rooms,
        };
        let mut one = asked(json!({"audienceFloor": {"people": ["A@B.co "]}}));
        one[0].thread = "rt".into();
        let adopted = adoptions(&roster, &one, None, &Value::Null).unwrap();
        assert_eq!(
            adopted[0].audience_floor,
            Some(json!({"people": ["a@b.co"]}))
        );
    }

    #[test]
    fn edits_needs_a_driver_that_has_it() {
        let bots = vec![
            json!({"id": "b1", "threadId": "t1", "modelSelection": {"instanceId": "claude", "model": "y"},
            "tasks": [{"threadId": "t1"}, {"threadId": "t2", "modelSelection": {"instanceId": "codex", "model": "m"}}]}),
        ];
        let roster = Roster {
            bots: &bots,
            rooms: &[],
        };
        let config = json!({"instances": {"claude": {"driver": "claudeAgent"}, "codex": {"driver": "codex"}}});
        let fleet = provider_fleet(&serde_json::to_vec(&config).unwrap()).unwrap();
        let mut one = asked(json!({"approvalMode": "edits"}));
        assert_eq!(
            adoptions(&roster, &one, Some(&fleet), &config)
                .unwrap()
                .len(),
            1
        );
        one[0].thread = "t2".into();
        assert!(
            adoptions(&roster, &one, Some(&fleet), &config)
                .unwrap()
                .is_empty()
        );
        assert!(
            adoptions(&roster, &one, None, &Value::Null)
                .unwrap()
                .is_empty()
        );
        one[0].approval = Some("full".into());
        assert_eq!(
            adoptions(&roster, &one, None, &Value::Null).unwrap().len(),
            1
        );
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
