use super::js::{js_slice, js_trim, utf16_len};
use super::unsupported;
use serde::Deserialize;
use serde::de::{Deserializer, IgnoredAny, MapAccess, Visitor};
use serde_json::{Map, Value, json};
use std::fmt;
use std::io::{self, Read};
use std::path::Path;

const FILE: &str = "section-contexts.json";
const LIMIT: u64 = 4 * 1024 * 1024;
const CONTEXT_MAX_BYTES: usize = 24_000;
const PEOPLE_MAX: usize = 200;
const MCP_SERVERS_MAX: usize = 100;

pub(super) struct Departments {
    pub(super) sections: Vec<String>,
    pub(super) meta: Value,
    writable: bool,
}

impl Departments {
    pub(super) fn read(directory: &Path) -> io::Result<Self> {
        let path = directory.join(FILE);
        let file = match std::fs::File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::empty(true)),
            Err(error) => return Err(error),
        };
        if !file.metadata()?.is_file() {
            return Err(unsupported("the department catalog is not a regular file"));
        }
        let mut bytes = Vec::new();
        file.take(LIMIT + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > LIMIT {
            return Err(unsupported("the department catalog is too large"));
        }
        Ok(parse(&bytes)?.unwrap_or_else(|| Self::empty(false)))
    }

    pub(super) fn writable(&self) -> bool {
        self.writable
    }

    fn empty(writable: bool) -> Self {
        Self {
            sections: Vec::new(),
            meta: json!({ "members": {}, "coordination": { "enabled": false, "mode": "all" } }),
            writable,
        }
    }

    pub(super) fn register<'a>(
        &mut self,
        names: impl IntoIterator<Item = &'a Value>,
    ) -> io::Result<()> {
        let mut added = Vec::new();
        for name in names {
            let key = match name {
                Value::Null => continue,
                Value::String(name) => js_trim(name),
                _ => return Err(unsupported("a section that is not text")),
            };
            if !key.is_empty()
                && !self.sections.iter().any(|known| known == key)
                && !added.contains(&key)
            {
                added.push(key);
            }
        }
        if self.writable {
            self.sections.extend(added.into_iter().map(str::to_owned));
        }
        Ok(())
    }
}

fn parse(bytes: &[u8]) -> io::Result<Option<Departments>> {
    let Ok(file) = serde_json::from_slice::<Map<String, Value>>(bytes) else {
        return Ok(None);
    };
    let order = serde_json::from_slice::<KeyOrder>(bytes).unwrap_or_default();
    if !valid_file(&file) {
        return Ok(None);
    }
    let mut sections: Vec<String> = file
        .get("sections")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    sections.extend(trimmed_keys(order.contexts, |key| {
        file["contexts"][key]["text"]
            .as_str()
            .is_some_and(|text| text.len() <= CONTEXT_MAX_BYTES)
    }));
    let mut members = Map::new();
    let mut member_keys = Vec::new();
    for (name, keys) in grouped_keys(order.members) {
        let mut kept = None;
        for key in keys {
            let people = people(file["members"][&key].as_array().expect("validated members"))?;
            if !people.is_empty() {
                kept = Some(people);
            }
        }
        if let Some(people) = kept {
            members.insert(name.clone(), Value::Array(people));
            member_keys.push(name);
        }
    }
    let mut defaults = Map::new();
    let mut default_keys = Vec::new();
    for (name, keys) in grouped_keys(order.defaults) {
        if let Some(cleaned) = keys
            .iter()
            .filter_map(|key| bot_defaults(&file["defaults"][key]))
            .next_back()
        {
            defaults.insert(name.clone(), cleaned);
            default_keys.push(name);
        }
    }
    sections.extend(member_keys);
    sections.extend(default_keys);
    let mut unique = Vec::new();
    for section in sections {
        let key = js_trim(&section);
        if !key.is_empty() && !unique.iter().any(|known: &String| known == key) {
            unique.push(key.to_owned());
        }
    }
    let coordination = match file.get("coordination") {
        Some(raw) => coordination(raw)?,
        None => json!({ "enabled": false, "mode": "all" }),
    };
    let mut meta = Map::from_iter([
        ("members".into(), Value::Object(members)),
        ("coordination".into(), coordination),
    ]);
    if !defaults.is_empty() {
        meta.insert("defaults".into(), Value::Object(defaults));
    }
    Ok(Some(Departments {
        sections: unique,
        meta: Value::Object(meta),
        writable: true,
    }))
}

fn people(list: &[Value]) -> io::Result<Vec<Value>> {
    let mut seen = Vec::new();
    let mut out = Vec::new();
    for entry in list {
        let email = entry["email"]
            .as_str()
            .map(|email| js_trim(email).to_lowercase())
            .unwrap_or_default();
        let name = entry["name"]
            .as_str()
            .map(js_trim)
            .filter(|name| !name.is_empty())
            .map_or_else(|| email.clone(), str::to_owned);
        if name.is_empty() {
            continue;
        }
        let id = if !email.is_empty() {
            email.clone()
        } else if let Some(id) = entry["id"]
            .as_str()
            .map(|id| js_trim(id).to_lowercase())
            .filter(|id| !id.is_empty())
        {
            id
        } else {
            let slug = person_slug(&name);
            if slug.is_empty() {
                return Err(unsupported(
                    "a department person whose id Node draws at random",
                ));
            }
            format!("person:{slug}")
        };
        if seen.contains(&id) {
            continue;
        }
        seen.push(id.clone());
        let mut person = Map::from_iter([
            ("id".into(), json!(id)),
            ("name".into(), json!(js_slice(&name, 120)?)),
        ]);
        if !email.is_empty() {
            person.insert("email".into(), json!(js_slice(&email, 200)?));
        }
        if let Some(role) = entry["role"]
            .as_str()
            .map(js_trim)
            .filter(|role| !role.is_empty())
        {
            person.insert("role".into(), json!(js_slice(role, 80)?));
        }
        if entry["lead"] == true {
            person.insert("lead".into(), json!(true));
        }
        out.push(Value::Object(person));
        if out.len() >= PEOPLE_MAX {
            break;
        }
    }
    Ok(out)
}

fn person_slug(name: &str) -> String {
    let lowered = js_trim(name).to_lowercase();
    let mut slug = String::new();
    let mut gap = false;
    for character in lowered.chars() {
        if character.is_ascii_lowercase() || character.is_ascii_digit() {
            if gap && !slug.is_empty() {
                slug.push('-');
            }
            gap = false;
            slug.push(character);
        } else {
            gap = true;
        }
    }
    slug
}

fn coordination(raw: &Value) -> io::Result<Value> {
    if raw["links"].as_array().is_some_and(|links| {
        links.iter().any(|pair| {
            pair.as_array().is_some_and(|pair| {
                let [a, b] = pair.as_slice() else {
                    return false;
                };
                let (a, b) = (
                    a.as_str().map(js_trim).unwrap_or(""),
                    b.as_str().map(js_trim).unwrap_or(""),
                );
                !a.is_empty() && !b.is_empty() && a != b
            })
        })
    }) {
        return Err(unsupported(
            "department links that Node orders with the host locale",
        ));
    }
    let mut out = Map::new();
    if let Some(reach) = raw["reach"]
        .as_str()
        .filter(|reach| ["open", "chiefs", "closed"].contains(reach))
    {
        out.insert("reach".into(), json!(reach));
    }
    out.insert("enabled".into(), json!(raw["enabled"] == true));
    out.insert(
        "mode".into(),
        json!(if raw["mode"] == "chiefs" {
            "chiefs"
        } else {
            "all"
        }),
    );
    Ok(Value::Object(out))
}

fn bot_defaults(raw: &Value) -> Option<Value> {
    let mut out = Map::new();
    if raw["modelSelection"].is_object() {
        let selection = &raw["modelSelection"];
        let instance = selection["instanceId"].as_str().map(js_trim).unwrap_or("");
        let model = selection["model"].as_str().map(js_trim).unwrap_or("");
        if !instance.is_empty() && !model.is_empty() {
            let mut chosen = Map::from_iter([
                ("instanceId".into(), json!(instance)),
                ("model".into(), json!(model)),
            ]);
            if let Some(effort) = selection["effort"]
                .as_str()
                .filter(|effort| EFFORTS.contains(effort))
            {
                chosen.insert("effort".into(), json!(effort));
            }
            out.insert("modelSelection".into(), Value::Object(chosen));
        }
    }
    if let Some(mode) = raw["approvalMode"]
        .as_str()
        .filter(|mode| ["ask", "auto"].contains(mode))
    {
        out.insert("approvalMode".into(), json!(mode));
    }
    if let Some(servers) = raw["mcpServers"].as_array() {
        let mut unique: Vec<&str> = Vec::new();
        for server in servers
            .iter()
            .map(|server| server.as_str().map(js_trim).unwrap_or(""))
        {
            if !server.is_empty() && !unique.contains(&server) {
                unique.push(server);
            }
        }
        unique.truncate(50);
        if !unique.is_empty() {
            out.insert("mcpServers".into(), json!(unique));
        }
    }
    if let Some(soul) = raw["soul"]
        .as_str()
        .map(js_trim)
        .filter(|soul| !soul.is_empty())
    {
        out.insert("soul".into(), json!(js_slice(soul, 12_000).ok()?));
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

const EFFORTS: [&str; 5] = ["low", "medium", "high", "max", "xhigh"];

fn valid_file(file: &Map<String, Value>) -> bool {
    let text = |value: &Value, min: usize, max: usize| {
        value
            .as_str()
            .is_some_and(|text| (min..=max).contains(&utf16_len(text)))
    };
    let optional = |key: &str, check: &dyn Fn(&Value) -> bool| file.get(key).is_none_or(check);
    let record = |value: &Value, check: &dyn Fn(&Value) -> bool| {
        value.as_object().is_some_and(|map| map.values().all(check))
    };
    let person = |value: &Value| {
        value.is_object()
            && text(&value["id"], 1, 200)
            && text(&value["name"], 1, 120)
            && value.get("email").is_none_or(|email| text(email, 0, 200))
            && value.get("role").is_none_or(|role| text(role, 0, 80))
            && value.get("lead").is_none_or(Value::is_boolean)
    };
    let coordination = |value: &Value| {
        value.is_object()
            && value["enabled"].is_boolean()
            && value.get("reach").is_none_or(|reach| {
                reach
                    .as_str()
                    .is_some_and(|reach| ["open", "chiefs", "closed"].contains(&reach))
            })
            && value
                .get("mode")
                .is_none_or(|mode| mode == "all" || mode == "chiefs")
            && value.get("links").is_none_or(|links| {
                links.as_array().is_some_and(|links| {
                    links.iter().all(|pair| {
                        pair.as_array().is_some_and(|pair| {
                            pair.len() == 2 && pair.iter().all(|name| text(name, 1, usize::MAX))
                        })
                    })
                })
            })
    };
    let defaults = |value: &Value| {
        value.is_object()
            && value.get("modelSelection").is_none_or(|selection| {
                selection.is_object()
                    && text(&selection["instanceId"], 1, usize::MAX)
                    && text(&selection["model"], 1, usize::MAX)
                    && selection.get("effort").is_none_or(|effort| {
                        effort
                            .as_str()
                            .is_some_and(|effort| EFFORTS.contains(&effort))
                    })
            })
            && value
                .get("approvalMode")
                .is_none_or(|mode| mode == "ask" || mode == "auto")
            && value.get("mcpServers").is_none_or(|servers| {
                servers.as_array().is_some_and(|servers| {
                    servers.len() <= MCP_SERVERS_MAX
                        && servers.iter().all(|server| text(server, 1, usize::MAX))
                })
            })
            && value.get("soul").is_none_or(|soul| text(soul, 0, 12_000))
    };
    file.get("version").and_then(Value::as_f64) == Some(1.0)
        && optional("sections", &|sections| {
            sections
                .as_array()
                .is_some_and(|names| names.iter().all(Value::is_string))
        })
        && optional("memoryKeys", &|keys| {
            record(keys, &|key| text(key, 1, usize::MAX))
        })
        && optional("ordered", &|ordered| ordered == true)
        && optional("members", &|members| {
            record(members, &|list| {
                list.as_array().is_some_and(|list| list.iter().all(person))
            })
        })
        && optional("coordination", &coordination)
        && optional("defaults", &|entries| record(entries, &defaults))
        && file.get("contexts").is_some_and(|contexts| {
            record(contexts, &|context| {
                context.is_object()
                    && context["text"].is_string()
                    && context["updatedAt"].is_number()
            })
        })
}

fn trimmed_keys(keys: Vec<String>, kept: impl Fn(&str) -> bool) -> Vec<String> {
    grouped_keys(keys.into_iter().filter(|key| kept(key)).collect())
        .into_iter()
        .map(|(name, _)| name)
        .collect()
}

fn grouped_keys(keys: Vec<String>) -> Vec<(String, Vec<String>)> {
    let mut groups: Vec<(String, Vec<String>)> = Vec::new();
    for key in js_key_order(keys) {
        let name = js_trim(&key);
        if name.is_empty() {
            continue;
        }
        match groups.iter_mut().find(|(known, _)| known == name) {
            Some((_, keys)) => keys.push(key),
            None => groups.push((name.to_owned(), vec![key])),
        }
    }
    let names = js_key_order(groups.iter().map(|(name, _)| name.clone()).collect());
    names
        .into_iter()
        .map(|name| {
            let at = groups
                .iter()
                .position(|(known, _)| *known == name)
                .expect("grouped name");
            groups.swap_remove(at)
        })
        .collect()
}

fn js_key_order(keys: Vec<String>) -> Vec<String> {
    let index = |key: &str| {
        key.parse::<u32>()
            .ok()
            .filter(|number| *number < u32::MAX && number.to_string() == key)
    };
    let mut indices: Vec<_> = keys
        .iter()
        .filter_map(|key| index(key).map(|at| (at, key.clone())))
        .collect();
    indices.sort();
    indices
        .into_iter()
        .map(|(_, key)| key)
        .chain(keys.into_iter().filter(|key| index(key).is_none()))
        .collect()
}

#[derive(Default)]
struct KeyOrder {
    contexts: Vec<String>,
    members: Vec<String>,
    defaults: Vec<String>,
}

struct Keys(Vec<String>);

impl<'de> Deserialize<'de> for Keys {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Collect;
        impl<'de> Visitor<'de> for Collect {
            type Value = Keys;
            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Keys, A::Error> {
                let mut keys: Vec<String> = Vec::new();
                while let Some(key) = map.next_key::<String>()? {
                    map.next_value::<IgnoredAny>()?;
                    if !keys.contains(&key) {
                        keys.push(key);
                    }
                }
                Ok(Keys(keys))
            }
        }
        deserializer.deserialize_map(Collect)
    }
}

impl<'de> Deserialize<'de> for KeyOrder {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Collect;
        impl<'de> Visitor<'de> for Collect {
            type Value = KeyOrder;
            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<KeyOrder, A::Error> {
                let mut order = KeyOrder::default();
                while let Some(key) = map.next_key::<String>()? {
                    let slot = match key.as_str() {
                        "contexts" => &mut order.contexts,
                        "members" => &mut order.members,
                        "defaults" => &mut order.defaults,
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                            continue;
                        }
                    };
                    *slot = map.next_value::<Keys>()?.0;
                }
                Ok(order)
            }
        }
        deserializer.deserialize_map(Collect)
    }
}
