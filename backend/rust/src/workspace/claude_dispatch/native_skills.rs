use crate::workspace::folder;
use rustix::fs::{Mode, openat};
use serde_json::Value;
use std::{fs::File, io};

const STATE_BYTES: usize = 1024 * 1024;

fn skill_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

fn open_dir(dir: &File, name: &str) -> io::Result<File> {
    Ok(File::from(openat(dir, name, folder::DIR, Mode::empty())?))
}

fn skill_state(root: &File, bot_id: &str, name: &str) -> Option<serde_json::Map<String, Value>> {
    let bot = open_dir(&open_dir(root, "skill-state").ok()?, bot_id).ok()?;
    match serde_json::from_slice(&folder::read(&bot, name, STATE_BYTES).ok()?).ok()? {
        Value::Object(fields) => Some(fields),
        _ => None,
    }
}

fn strings(value: &Value) -> Option<Vec<String>> {
    value
        .as_array()?
        .iter()
        .map(|item| item.as_str().map(str::to_owned))
        .collect()
}

fn sha256_hex(value: &Value) -> bool {
    value.as_str().is_some_and(|text| {
        text.len() == 64
            && text
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

pub(super) fn disabled_native_skills(root: &File, bot_id: &str) -> Vec<String> {
    if !super::super::writable::is_task_id(bot_id) {
        return Vec::new();
    }
    let native = skill_state(root, bot_id, "native-skills.json")
        .and_then(|fields| strings(fields.get("off")?));
    let imported = skill_state(root, bot_id, "imported-skills.json").and_then(|fields| {
        let on_ok = fields
            .get("on")
            .is_none_or(|on| on.as_object().is_some_and(|on| on.values().all(sha256_hex)));
        let listed_ok = fields
            .get("listed")
            .is_none_or(|listed| strings(listed).is_some());
        (on_ok && listed_ok).then_some(())?;
        strings(fields.get("off")?)
    });
    let removed = skill_state(root, bot_id, "imported-skills-removed.json")
        .and_then(|fields| fields.get("removed").map_or(Some(Vec::new()), strings));
    let mut names: Vec<String> = [native, imported, removed]
        .into_iter()
        .flatten()
        .flatten()
        .filter(|name| skill_name(name))
        .collect();
    names.sort();
    names.dedup();
    names
}
