//! A moved bot's own fields (`PUT /api/cloud-send/kind`, key `bot:`): pinned Node's `botFieldsSchema` and the part of
//! `applyBotFields` (server/cloud-send-kinds.ts) that sets them. What it leaves to the MausBot and Chief handover is refused.

use super::audience::js_trim;
use serde_json::{Map, Value, json};
use std::collections::HashSet;

const EFFORTS: [&str; 8] = [
    "none",
    "low",
    "medium",
    "high",
    "xhigh",
    "max",
    "ultra",
    "persistent",
];

/// Names a plain JavaScript object answers for whether or not it holds them, which Node's library lookup reads as held.
const OBJECT_NAMES: [&str; 12] = [
    "constructor",
    "__proto__",
    "hasOwnProperty",
    "isPrototypeOf",
    "propertyIsEnumerable",
    "toLocaleString",
    "toString",
    "valueOf",
    "__defineGetter__",
    "__defineSetter__",
    "__lookupGetter__",
    "__lookupSetter__",
];

pub enum Plan {
    /// Node answers 400: the record is not what the schema takes.
    Invalid,
    /// Node would act, and this server cannot as Node does: a MausBot or Chief arriving takes the place of this computer's own,
    /// an engine this server cannot tell it runs, projects that are not a list.
    Refused,
    /// Each field in the order Node sets it; `None` takes the field away.
    Set(Vec<(&'static str, Option<Value>)>),
}

pub struct Source {
    pub copy: bool,
    pub first: bool,
}

/// What the place this lands on holds: the library skills by name, and whether an engine is configured here.
pub struct Place<'a> {
    pub library: &'a Map<String, Value>,
    /// `Some(true)` when the engine is configured, `Some(false)` when it is not, `None` when that cannot be told.
    pub engine: &'a dyn Fn(&str) -> Option<bool>,
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

fn short(value: &Value, most: usize) -> Option<&str> {
    value.as_str().filter(|text| text.chars().count() <= most)
}

fn word(text: &str, dots: bool) -> bool {
    (1..=128).contains(&text.len())
        && text.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-' || (dots && byte == b'.')
        })
}

fn list(value: &Value, most: usize) -> Option<&Vec<Value>> {
    value.as_array().filter(|items| items.len() <= most)
}

fn variant(text: &str) -> bool {
    (1..=256).contains(&units(text))
        && js_trim(text) == text
        && !text.chars().any(|one| one.is_control())
}

fn fallback_entry(entry: &Value) -> Option<Value> {
    let entry = entry.as_object()?;
    let instance = entry
        .get("instanceId")?
        .as_str()
        .filter(|id| word(id, true))?;
    let model = entry
        .get("model")?
        .as_str()
        .filter(|model| (1..=500).contains(&model.chars().count()))?;
    let effort = match entry.get("effort") {
        None => None,
        Some(value) => Some(value.as_str().filter(|one| EFFORTS.contains(one))?),
    };
    let variant = match entry.get("variant") {
        None => None,
        Some(value) => Some(value.as_str().filter(|one| variant(one))?),
    };
    if effort.is_some() && variant.is_some() {
        return None;
    }
    let mut kept = Map::new();
    kept.insert("instanceId".into(), json!(instance));
    kept.insert("model".into(), json!(model));
    if let Some(effort) = effort {
        kept.insert("effort".into(), json!(effort));
    }
    if let Some(variant) = variant {
        kept.insert("variant".into(), json!(variant));
    }
    Some(Value::Object(kept))
}

fn project(entry: &Value) -> Option<Map<String, Value>> {
    let entry = entry.as_object()?;
    entry.get("id")?.as_str().filter(|id| word(id, false))?;
    entry
        .get("name")?
        .as_str()
        .filter(|name| (1..=80).contains(&name.chars().count()))?;
    if let Some(emoji) = entry.get("emoji") {
        short(emoji, 16)?;
    }
    let mut kept = Map::new();
    for name in ["id", "name", "emoji"] {
        if let Some(value) = entry.get(name) {
            kept.insert(name.into(), value.clone());
        }
    }
    Some(kept)
}

fn playbook(entry: &Value) -> Option<()> {
    let entry = entry.as_object()?;
    short(entry.get("key")?, 200)?;
    short(entry.get("name")?, 200)?;
    short(entry.get("summary")?, 4000)?;
    list(entry.get("triggers")?, 50)?
        .iter()
        .all(|trigger| short(trigger, 400).is_some())
        .then_some(())?;
    short(entry.get("instructions")?, 50_000).map(|_| ())
}

fn truthy(value: Option<&Value>) -> bool {
    !matches!(value, None | Some(Value::Null | Value::Bool(false)))
}

/// `botFieldsSchema`: every field it names, as it would be kept, in the order the record gives them; None where it refuses.
fn parse(record: &Value) -> Option<Vec<(&'static str, Value)>> {
    let mut out = Vec::new();
    for (name, value) in record.as_object()? {
        let name: &'static str = [
            "hidden",
            "pinned",
            "chiefOfStaff",
            "managedSections",
            "fallback",
            "projects",
            "playbooks",
            "installedPackage",
            "assignedSkills",
            "defaultBot",
            "sidebarHidden",
            "welcomed",
        ]
        .into_iter()
        .find(|known| *known == name)?;
        let kept = if value.is_null() {
            Value::Null
        } else {
            match name {
                "hidden" | "pinned" | "chiefOfStaff" | "sidebarHidden" | "welcomed" => {
                    value.as_bool().map(Value::Bool)?
                }
                "managedSections" => Value::Array(
                    list(value, 100)?
                        .iter()
                        .map(|one| {
                            let one = js_trim(one.as_str()?);
                            (one.chars().count() <= 60).then(|| json!(one))
                        })
                        .collect::<Option<_>>()?,
                ),
                "fallback" => Value::Array(
                    list(value, 5)?
                        .iter()
                        .map(fallback_entry)
                        .collect::<Option<_>>()?,
                ),
                "projects" => Value::Array(
                    list(value, 200)?
                        .iter()
                        .map(|one| project(one).map(Value::Object))
                        .collect::<Option<_>>()?,
                ),
                "playbooks" => {
                    let items = list(value, 50)?;
                    items
                        .iter()
                        .all(|one| playbook(one).is_some())
                        .then_some(())?;
                    value.clone()
                }
                "installedPackage" => value.is_object().then(|| value.clone())?,
                "assignedSkills" => {
                    let items = list(value, 200)?;
                    items
                        .iter()
                        .all(|one| short(one, 64).is_some())
                        .then_some(())?;
                    value.clone()
                }
                _ => {
                    let object = value.as_object()?;
                    object.keys().all(|key| key == "person").then_some(())?;
                    if let Some(person) = object.get("person") {
                        short(person, 320)?;
                    }
                    value.clone()
                }
            }
        };
        out.push((name, kept));
    }
    Some(out)
}

/// What `applyBotFields` sets on `bot` for a record sent with `source`.
pub fn plan(bot: &Value, record: &Value, source: &Source, place: &Place) -> Plan {
    let Some(parsed) = parse(record) else {
        return Plan::Invalid;
    };
    let mut fields: Vec<(&'static str, Value)> = parsed;
    let has =
        |fields: &[(&'static str, Value)], name: &str| fields.iter().any(|(key, _)| *key == name);
    let field = |fields: &[(&'static str, Value)], name: &str| -> Option<Value> {
        fields
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.clone())
    };
    let handing = truthy(field(&fields, "defaultBot").as_ref());
    let coming = bot["movedTo"]["back"] == true;
    if source.copy {
        if source.first && handing {
            return Plan::Refused;
        }
        fields.retain(|(key, _)| !matches!(*key, "chiefOfStaff" | "managedSections"));
    }
    if !coming && (handing || field(&fields, "chiefOfStaff") == Some(json!(true))) {
        return Plan::Refused;
    }
    let mut patch: Vec<(&'static str, Option<Value>)> = Vec::new();
    let nullable = |name: &str| field(&fields, name).filter(|value| !value.is_null());
    for name in ["hidden", "pinned", "sidebarHidden", "welcomed"] {
        if has(&fields, name) {
            patch.push((name, nullable(name)));
        }
    }
    if has(&fields, "managedSections") {
        let mut seen = HashSet::new();
        let kept = nullable("managedSections").map(|sections| {
            Value::Array(
                sections
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|one| one.as_str().is_some_and(|one| !one.is_empty()))
                    .filter(|one| seen.insert(one.as_str().unwrap_or_default().to_owned()))
                    .cloned()
                    .collect(),
            )
        });
        patch.push(("managedSections", kept));
    }
    if has(&fields, "fallback") {
        let mut kept = None;
        if let Some(Value::Array(entries)) = nullable("fallback") {
            let mut held = Vec::new();
            for entry in entries {
                match (place.engine)(entry["instanceId"].as_str().unwrap_or_default()) {
                    None => return Plan::Refused,
                    Some(true) => held.push(entry),
                    Some(false) => {}
                }
            }
            kept = Some(Value::Array(held));
        }
        patch.push(("fallback", kept));
    }
    if let Some(Value::Array(arriving)) = nullable("projects") {
        let own = match bot.get("projects") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(own)) => own.clone(),
            Some(_) => return Plan::Refused,
        };
        let ids: HashSet<&str> = arriving
            .iter()
            .filter_map(|one| one["id"].as_str())
            .collect();
        let rest: Vec<Value> = own
            .iter()
            .filter(|one| one["id"].as_str().is_none_or(|id| !ids.contains(id)))
            .cloned()
            .collect();
        patch.push((
            "projects",
            Some(Value::Array(arriving.iter().cloned().chain(rest).collect())),
        ));
    }
    for name in ["playbooks", "installedPackage"] {
        if has(&fields, name) {
            patch.push((name, nullable(name)));
        }
    }
    if has(&fields, "assignedSkills") {
        let held = |name: &str| place.library.contains_key(name) || OBJECT_NAMES.contains(&name);
        patch.push((
            "assignedSkills",
            nullable("assignedSkills").map(|names| {
                Value::Array(
                    names
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|name| name.as_str().is_some_and(held))
                        .cloned()
                        .collect(),
                )
            }),
        ));
    }
    if has(&fields, "chiefOfStaff") {
        patch.push(("chiefOfStaff", nullable("chiefOfStaff")));
    }
    if field(&fields, "chiefOfStaff") == Some(json!(true)) {
        patch.retain(|(key, _)| *key != "hidden");
    }
    if coming {
        if let Some((_, hidden)) = patch.iter().find(|(key, _)| *key == "hidden") {
            let mut moved = bot["movedTo"].clone();
            moved["archived"] = json!(hidden == &Some(json!(true)));
            patch.push(("movedTo", Some(moved)));
        }
        patch.retain(|(key, _)| !matches!(*key, "hidden" | "chiefOfStaff" | "managedSections"));
    }
    Plan::Set(patch)
}

/// `retireUnusedStarter`: whether, once `bot` has the patch, this computer's own starter (`seed`) is one that move puts away
/// unless someone used it, and nothing here says it was used.
pub fn starter_may_retire(
    bots: &[Value],
    seed: &str,
    arriving: &str,
    patch: &[(&'static str, Option<Value>)],
) -> bool {
    let Some(seed) = bots.iter().find(|bot| bot["id"] == seed) else {
        return false;
    };
    let mut seed = seed.clone();
    if seed["id"] == arriving {
        for (key, value) in patch {
            match value {
                Some(value) => seed[*key] = value.clone(),
                None => {
                    seed.as_object_mut().map(|object| object.remove(*key));
                }
            }
        }
    }
    let text = |name: &str| seed[name].as_str().is_some_and(|text| !text.is_empty());
    let used = seed["soul"]
        .as_str()
        .is_some_and(|soul| !js_trim(soul).is_empty())
        || text("title")
        || text("description")
        || text("avatarUrl")
        || seed["tasks"].as_array().map_or(0, Vec::len) > 1;
    !(truthy(seed.get("defaultBot"))
        || truthy(seed.get("chiefOfStaff"))
        || truthy(seed.get("hidden"))
        || used)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(bot: Value, record: Value, copy: bool) -> Plan {
        let library = json!({"held": {}}).as_object().cloned().unwrap();
        let engine = |id: &str| (id != "unknown").then_some(id == "claude");
        plan(
            &bot,
            &record,
            &Source { copy, first: false },
            &Place {
                library: &library,
                engine: &engine,
            },
        )
    }

    fn set(plan: Plan) -> Vec<(&'static str, Option<Value>)> {
        match plan {
            Plan::Set(patch) => patch,
            _ => panic!("not a patch"),
        }
    }

    #[test]
    fn a_record_sets_each_field_in_node_s_order_and_nulls_take_a_field_away() {
        let bot = json!({"projects": [{"id": "a", "name": "A"}, {"id": "b", "name": "B"}]});
        let record = json!({"welcomed": true, "assignedSkills": ["held", "gone", "toString"], "hidden": null,
            "managedSections": [" x ", "", "x", "y"], "projects": [{"id": "b", "name": "New", "extra": 1}]});
        let patch = set(run(bot, record, false));
        assert_eq!(
            patch,
            vec![
                ("hidden", None),
                ("welcomed", Some(json!(true))),
                ("managedSections", Some(json!(["x", "y"]))),
                (
                    "projects",
                    Some(json!([{"id": "b", "name": "New"}, {"id": "a", "name": "A"}]))
                ),
                ("assignedSkills", Some(json!(["held", "toString"]))),
            ]
        );
    }

    #[test]
    fn a_record_outside_the_schema_is_invalid() {
        for record in [
            json!(null),
            json!({"name": "x"}),
            json!({"hidden": "yes"}),
            json!({"managedSections": ["x".repeat(61)]}),
            json!({"fallback": [{"instanceId": "claude", "model": "m", "effort": "high", "variant": "v"}]}),
            json!({"defaultBot": {"other": 1}}),
        ] {
            assert!(matches!(run(json!({}), record, false), Plan::Invalid));
        }
    }

    #[test]
    fn a_handover_is_refused_unless_the_bot_is_coming_back() {
        for record in [json!({"chiefOfStaff": true}), json!({"defaultBot": {}})] {
            assert!(matches!(
                run(json!({}), record.clone(), false),
                Plan::Refused
            ));
            let coming = json!({"movedTo": {"back": true, "state": "moving"}});
            let patch = set(run(coming, record, false));
            assert!(patch.is_empty());
        }
    }

    #[test]
    fn a_copy_leaves_the_chief_and_its_sections_alone_and_a_bot_coming_back_keeps_its_hold() {
        let record = json!({"chiefOfStaff": false, "managedSections": ["a"], "hidden": true});
        assert_eq!(
            set(run(json!({}), record.clone(), true)),
            vec![("hidden", Some(json!(true)))]
        );
        let coming = json!({"movedTo": {"back": true, "state": "moving"}});
        assert_eq!(
            set(run(coming, record, false)),
            vec![(
                "movedTo",
                Some(json!({"back": true, "state": "moving", "archived": true}))
            )]
        );
    }

    #[test]
    fn a_fallback_keeps_only_engines_that_are_configured() {
        let record = json!({"fallback": [{"instanceId": "claude", "model": "m", "x": 1}, {"instanceId": "other", "model": "m"}]});
        assert_eq!(
            set(run(json!({}), record, false)),
            vec![(
                "fallback",
                Some(json!([{"instanceId": "claude", "model": "m"}]))
            )]
        );
        let record = json!({"fallback": [{"instanceId": "unknown", "model": "m"}]});
        assert!(matches!(run(json!({}), record, false), Plan::Refused));
    }

    #[test]
    fn the_starter_retires_only_when_it_is_plain_and_unused() {
        let plain = json!({"id": "s"});
        let bots = [plain.clone(), json!({"id": "t"})];
        assert!(starter_may_retire(&bots, "s", "t", &[]));
        assert!(!starter_may_retire(&bots, "none", "t", &[]));
        assert!(!starter_may_retire(
            &[json!({"id": "s", "chiefOfStaff": true})],
            "s",
            "t",
            &[]
        ));
        assert!(!starter_may_retire(
            &[json!({"id": "s", "title": "x"})],
            "s",
            "t",
            &[]
        ));
        assert!(!starter_may_retire(
            &bots,
            "s",
            "s",
            &[("hidden", Some(json!(true)))]
        ));
    }
}
