//! A library skill a move carries (`PUT /api/cloud-send/kind`, key `library-skill:`): pinned Node's `librarySkillSchema`
//! (server/cloud-send-kinds.ts).

use crate::skills::md::is_skill_name;
use serde_json::Value;

pub struct Arriving {
    pub text: String,
    pub description: String,
    pub source: String,
    pub approved: bool,
    pub license: Option<String>,
    pub compatibility: Option<String>,
    pub tags: Option<Vec<String>>,
    pub warnings: Option<Vec<String>>,
}

fn short(value: &Value, most: usize) -> Option<String> {
    value
        .as_str()
        .filter(|text| text.chars().count() <= most)
        .map(str::to_owned)
}

fn strings(value: &Value, count: usize, most: usize) -> Option<Vec<String>> {
    let items = value.as_array().filter(|items| items.len() <= count)?;
    items.iter().map(|item| short(item, most)).collect()
}

/// The skill's name and what arrives, or None where the record is not what the schema takes.
pub fn parse(record: &Value) -> Option<(String, Arriving)> {
    let record = record.as_object()?;
    let text = short(record.get("text")?, 512 * 1024)?;
    let entry = record.get("entry")?.as_object()?;
    let name = entry
        .get("name")?
        .as_str()
        .filter(|name| is_skill_name(name))?;
    let optional = |key: &str, most: usize| match entry.get(key) {
        None => Some(None),
        Some(value) => short(value, most).map(Some),
    };
    let list = |key: &str, count: usize, most: usize| match entry.get(key) {
        None => Some(None),
        Some(value) => strings(value, count, most).map(Some),
    };
    let approved = match entry.get("reviewState")?.as_str()? {
        "approved" => true,
        "disabled" => false,
        _ => return None,
    };
    Some((
        name.to_owned(),
        Arriving {
            text,
            description: short(entry.get("description")?, 4000)?,
            source: short(entry.get("source")?, 2000)?,
            approved,
            license: optional("license", 400)?,
            compatibility: optional("compatibility", 400)?,
            tags: list("tags", 40, 80)?,
            warnings: list("warnings", 100, 2000)?,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn entry(extra: Value) -> Value {
        let mut entry =
            json!({"name": "a-b", "description": "d", "source": "s", "reviewState": "approved"});
        entry
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        json!({"text": "t", "entry": entry})
    }

    #[test]
    fn a_record_is_taken_whole_or_refused() {
        assert!(parse(&entry(json!({}))).is_some());
        assert!(parse(&entry(json!({"extra": 1, "tags": ["x"], "warnings": []}))).is_some());
        for bad in [
            json!({"reviewState": "gone"}),
            json!({"name": "A"}),
            json!({"license": null}),
            json!({"tags": [1]}),
            json!({"warnings": vec!["w"; 101]}),
            json!({"description": "d".repeat(4001)}),
        ] {
            assert!(parse(&entry(bad)).is_none());
        }
        assert!(parse(&json!({"text": "t"})).is_none());
        assert!(parse(&json!(null)).is_none());
    }
}
