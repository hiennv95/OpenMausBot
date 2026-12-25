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
    if has(&fields, "chiefOfStaff") && field(&fields, "chiefOfStaff") != Some(json!(true)) {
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

pub type Patch = Vec<(&'static str, Option<Value>)>;

fn apply(bot: &mut Value, patch: &[(&'static str, Option<Value>)]) {
    let Some(fields) = bot.as_object_mut() else {
        return;
    };
    for (key, value) in patch {
        match value {
            Some(value) => {
                fields.insert((*key).to_owned(), value.clone());
            }
            None => {
                fields.shift_remove(*key);
            }
        }
    }
}

fn person(bot: &Value) -> String {
    js_trim(bot["defaultBot"]["person"].as_str().unwrap_or_default()).to_lowercase()
}

/// `chiefScope`: a bot someone owns is its owner's Chief, any other one its department's.
fn chief_scope(bot: &Value) -> String {
    let named = |value: &Value| {
        value
            .as_str()
            .map(js_trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    };
    match named(&bot["defaultBot"]["person"])
        .or_else(|| named(&bot["reportsTo"]))
        .or_else(|| named(&bot["createdBy"]))
    {
        Some(owner) => format!("owner:{}", owner.to_lowercase()),
        None => format!(
            "section:{}",
            js_trim(bot["section"].as_str().unwrap_or_default())
        ),
    }
}

/// `usedBot`: the person has made the bot their own; `written`: they wrote in its own chat.
fn used(bot: &Value, written: &dyn Fn(&str) -> bool) -> bool {
    let text = |name: &str| bot[name].as_str().is_some_and(|text| !text.is_empty());
    bot["soul"]
        .as_str()
        .is_some_and(|soul| !js_trim(soul).is_empty())
        || text("title")
        || text("description")
        || text("avatarUrl")
        || bot["tasks"].as_array().map_or(0, Vec::len) > 1
        || written(bot["threadId"].as_str().unwrap_or_default())
}

/// What a body says of the bot it brings, beside the record.
pub struct Arrival<'a> {
    pub copy: bool,
    pub source_default: bool,
    pub computer: Option<&'a str>,
    /// The bot this computer made for itself.
    pub starter: Option<&'a str>,
}

/// What `applyBotFields` does after the arriving bot's own patch, which `bots` already has: the Chief's crown, the
/// MausBot mark and the unused starter. Each change in the order Node makes it.
pub fn handover(
    mut bots: Vec<Value>,
    arriving: &str,
    record: &Value,
    from: &Arrival<'_>,
    written: &dyn Fn(&str) -> bool,
) -> Vec<(String, Patch)> {
    let mut changes: Vec<(String, Patch)> = Vec::new();
    let mut change = |bot: &mut Value, patch: Patch| {
        apply(bot, &patch);
        changes.push((bot["id"].as_str().unwrap_or_default().to_owned(), patch));
    };
    let mark = |bot: &Value| truthy(bot.get("defaultBot")) && person(bot).is_empty();
    let shown = |bot: &Value| !truthy(bot.get("hidden"));
    let handing = truthy(record.get("defaultBot"));
    let kept = |bots: &[Value]| {
        bots.iter()
            .find(|bot| bot["id"] != arriving && mark(bot) && shown(bot) && used(bot, written))
            .map(|bot| bot["name"].as_str().unwrap_or_default().to_owned())
    };
    let keeps_crown = (handing || from.source_default)
        && kept(&bots).is_some()
        && bots
            .iter()
            .any(|bot| bot["id"] != arriving && truthy(bot.get("chiefOfStaff")));
    if record["chiefOfStaff"] == true && !from.copy && !keeps_crown {
        let scope = bots
            .iter()
            .find(|bot| bot["id"] == arriving)
            .map(chief_scope)
            .unwrap_or_default();
        for bot in bots.iter_mut().filter(|bot| chief_scope(bot) == scope) {
            let next = bot["id"] == arriving;
            if truthy(bot.get("chiefOfStaff")) == next && !(next && !shown(bot)) {
                continue;
            }
            if next {
                change(
                    bot,
                    vec![
                        ("chiefOfStaff", Some(json!(true))),
                        ("hidden", Some(json!(false))),
                    ],
                );
            } else {
                change(
                    bot,
                    vec![
                        ("chiefOfStaff", Some(json!(false))),
                        ("managedSections", None),
                    ],
                );
            }
        }
    }
    let unmark = || vec![("defaultBot", None), ("sidebarHidden", None)];
    if handing {
        let stays = kept(&bots).or_else(|| {
            bots.iter()
                .find(|bot| from.copy && bot["id"] != arriving && mark(bot) && shown(bot))
                .map(|bot| bot["name"].as_str().unwrap_or_default().to_owned())
        });
        for bot in &mut bots {
            let mine = bot["id"] == arriving;
            match &stays {
                Some(stays) if mine => {
                    let mut patch = unmark();
                    let named = |name: &str| js_trim(name).to_lowercase();
                    let name = named(bot["name"].as_str().unwrap_or_default());
                    if name == named("MausBot") || name == named(stays) {
                        let place = from
                            .computer
                            .map(js_trim)
                            .filter(|place| !place.is_empty())
                            .unwrap_or("another computer");
                        patch.push(("name", Some(json!(format!("MausBot (from {place})")))));
                    }
                    change(bot, patch);
                }
                Some(_) => {}
                None if !mine && mark(bot) => change(bot, unmark()),
                None => {}
            }
        }
        if stays.is_none()
            && let Some(bot) = bots.iter_mut().find(|bot| bot["id"] == arriving)
            && (!truthy(bot.get("defaultBot")) || !person(bot).is_empty())
        {
            change(bot, vec![("defaultBot", Some(json!({})))]);
        }
    }
    if let Some(seed) = bots
        .iter_mut()
        .find(|bot| bot["id"].as_str() == from.starter)
        && !truthy(seed.get("defaultBot"))
        && !truthy(seed.get("chiefOfStaff"))
        && shown(seed)
        && !used(seed, written)
    {
        change(seed, vec![("hidden", Some(json!(true))), ("pinned", None)]);
    }
    changes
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

    fn changed(bots: &[Value], record: Value, copy: bool) -> Vec<(String, Patch)> {
        let from = Arrival {
            copy,
            source_default: false,
            computer: Some("Mac"),
            starter: Some("s"),
        };
        handover(bots.to_vec(), "a", &record, &from, &|thread| {
            thread == "spoken"
        })
    }

    #[test]
    fn an_arriving_chief_and_mausbot_take_over_from_an_unused_starter() {
        let bots = [
            json!({"id": "s", "name": "MausBot", "chiefOfStaff": true, "defaultBot": {}}),
            json!({"id": "a", "name": "MausBot"}),
        ];
        let changes = changed(
            &bots,
            json!({"chiefOfStaff": true, "defaultBot": {}}),
            false,
        );
        let named: Vec<&str> = changes.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(named, ["s", "a", "s", "a", "s"]);
        assert_eq!(changes[4].1[0], ("hidden", Some(json!(true))));
    }

    #[test]
    fn a_used_mausbot_keeps_its_mark_and_crown_and_the_arriving_one_is_renamed() {
        let bots = [
            json!({"id": "s", "name": "MausBot", "chiefOfStaff": true, "defaultBot": {}, "threadId": "spoken"}),
            json!({"id": "a", "name": "MausBot"}),
        ];
        let changes = changed(
            &bots,
            json!({"chiefOfStaff": true, "defaultBot": {}}),
            false,
        );
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].1[2], ("name", Some(json!("MausBot (from Mac)"))));
        assert!(changed(&bots, json!({"chiefOfStaff": true}), true).is_empty());
    }
}
