//! `section-contexts.json`, the departments as pinned Node's `section-context.ts` keeps them, read and saved whole.
use std::io::{self, Write};
use std::path::Path;

use omb_backend::js_data::trim;
use serde_json::{Map, Value, json};

const FILE: &str = "section-contexts.json";
/// `ensureSectionMemoryKey` rewrites the whole file; these keep the order Node writes them in.
const KEPT: [&str; 5] = [
    "members",
    "coordination",
    "defaults",
    "colors",
    "everyoneRemoved",
];

pub(super) struct Catalog {
    file: Map<String, Value>,
    pub(super) memory_keys: Map<String, Value>,
}

/// An absent or unreadable file reads as no departments, as Node's `loadFile` does.
pub(super) fn read(directory: &Path) -> Catalog {
    let file = std::fs::read(directory.join(FILE))
        .ok()
        .and_then(|bytes| omb_backend::json_input::from_slice::<Value>(&bytes).ok())
        .and_then(|value| match value {
            Value::Object(file) => Some(file),
            _ => None,
        })
        .unwrap_or_default();
    let memory_keys = file
        .get("memoryKeys")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    Catalog { file, memory_keys }
}

impl Catalog {
    fn keys_of(&self, field: &str) -> Vec<String> {
        self.file
            .get(field)
            .and_then(Value::as_object)
            .map(|map| map.keys().cloned().collect())
            .unwrap_or_default()
    }

    fn contexts(&self) -> Map<String, Value> {
        let mut kept = Map::new();
        for (name, record) in self
            .file
            .get("contexts")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            if record["text"].is_string() && record["updatedAt"].is_number() {
                kept.insert(trim(name).to_owned(), record.clone());
            }
        }
        kept
    }

    pub(super) fn sections(&self) -> Vec<String> {
        let named = self.file.get("sections").and_then(Value::as_array);
        let mut all: Vec<String> = named
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .chain(self.contexts().keys().cloned())
            .chain(self.keys_of("members"))
            .chain(self.keys_of("defaults"))
            .map(|name| trim(&name).to_owned())
            .filter(|name| !name.is_empty())
            .collect();
        let mut seen = std::collections::HashSet::new();
        all.retain(|name| seen.insert(name.clone()));
        all
    }
}

/// Saves the file as Node's `saveFile` writes it, after `change`; not when that leaves nothing to save or the file is one
/// Node would refuse to write over.
fn rewrite(directory: &Path, change: impl FnOnce(&mut Catalog) -> bool) -> io::Result<bool> {
    if !super::projection::departments_readable(directory)? {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the departments file cannot be read",
        ));
    }
    let mut catalog = read(directory);
    if !change(&mut catalog) {
        return Ok(false);
    }
    let mut out = Map::new();
    out.insert("version".into(), json!(1));
    out.insert(
        "memoryKeys".into(),
        Value::Object(catalog.memory_keys.clone()),
    );
    if catalog.file.get("ordered") == Some(&Value::Bool(true)) {
        out.insert("ordered".into(), Value::Bool(true));
    }
    for key in KEPT {
        if let Some(value) = catalog.file.get(key).filter(|value| {
            !value.is_null() && value.as_object().is_none_or(|object| !object.is_empty())
        }) {
            out.insert(key.into(), value.clone());
        }
    }
    out.insert("sections".into(), json!(catalog.sections()));
    out.insert("contexts".into(), Value::Object(catalog.contexts()));
    let text = serde_json::to_string_pretty(&Value::Object(out))?;
    let mut staged = tempfile::NamedTempFile::new_in(directory)?;
    staged.write_all(text.as_bytes())?;
    staged.as_file().sync_all()?;
    staged
        .persist(directory.join(FILE))
        .map_err(|error| error.error)?;
    Ok(true)
}

/// Gives a department that has none a stable key; false when the file cannot be read or written.
#[cfg(feature = "companion-direct")]
pub(super) fn ensure_key(directory: &Path, name: &str) -> bool {
    if !directory.join(FILE).exists() {
        return true;
    }
    let name = trim(name).to_owned();
    rewrite(directory, |catalog| {
        if name.is_empty()
            || !catalog.sections().contains(&name)
            || catalog.memory_keys.contains_key(&name)
        {
            return false;
        }
        catalog
            .memory_keys
            .insert(name.clone(), Value::String(name.clone()));
        true
    })
    .is_ok()
}

/// `ensureSections` for one name; whether it was not a department yet.
pub(super) fn register(directory: &Path, name: &str) -> io::Result<bool> {
    let name = trim(name).to_owned();
    rewrite(directory, |catalog| {
        let mut sections = catalog.sections();
        if name.is_empty() || sections.contains(&name) {
            return false;
        }
        catalog.memory_keys.insert(
            name.clone(),
            json!(format!("team:{}", uuid::Uuid::new_v4())),
        );
        sections.push(name.clone());
        catalog.file.insert("sections".into(), json!(sections));
        true
    })
}

/// `writeEveryoneRemoved`: whether the person deleted the "Everyone" room; true when that changed.
pub(super) fn set_everyone_removed(directory: &Path, removed: bool) -> io::Result<bool> {
    rewrite(directory, |catalog| {
        if (catalog.file.get("everyoneRemoved") == Some(&Value::Bool(true))) == removed {
            return false;
        }
        if removed {
            catalog
                .file
                .insert("everyoneRemoved".into(), Value::Bool(true));
        } else {
            catalog.file.shift_remove("everyoneRemoved");
        }
        true
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(directory: &Path) -> Value {
        serde_json::from_slice(&std::fs::read(directory.join(FILE)).unwrap()).unwrap()
    }

    #[test]
    fn a_new_department_keeps_every_other_thing_the_file_says() {
        let dir = tempfile::tempdir().unwrap();
        let before = json!({
            "version": 1, "sections": ["Ops"], "memoryKeys": {"Ops": "team:x"}, "ordered": true,
            "members": {"Ops": [{"id": "a@x.test", "name": "A", "email": "a@x.test"}]},
            "coordination": {"enabled": true, "mode": "chiefs"},
            "contexts": {"Ops": {"text": "Be kind", "updatedAt": 5}},
        });
        std::fs::write(dir.path().join(FILE), before.to_string()).unwrap();
        assert!(register(dir.path(), "  Sales ").unwrap());
        assert!(!register(dir.path(), "Sales").unwrap());
        assert!(!register(dir.path(), " ").unwrap());
        let after = saved(dir.path());
        assert_eq!(after["sections"], json!(["Ops", "Sales"]));
        for key in ["members", "coordination", "contexts", "ordered"] {
            assert_eq!(after[key], before[key], "{key}");
        }
        assert_eq!(after["memoryKeys"]["Ops"], "team:x");
        assert!(
            after["memoryKeys"]["Sales"]
                .as_str()
                .unwrap()
                .starts_with("team:")
        );
    }

    #[test]
    fn a_file_that_cannot_be_read_is_never_written_over() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(FILE), "{broken").unwrap();
        assert!(register(dir.path(), "Sales").is_err());
        assert!(set_everyone_removed(dir.path(), true).is_err());
        assert_eq!(std::fs::read(dir.path().join(FILE)).unwrap(), b"{broken");
    }

    #[test]
    fn the_everyone_room_s_removal_is_remembered_until_it_is_opened_again() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!set_everyone_removed(dir.path(), false).unwrap());
        assert!(set_everyone_removed(dir.path(), true).unwrap());
        assert!(!set_everyone_removed(dir.path(), true).unwrap());
        assert_eq!(saved(dir.path())["everyoneRemoved"], true);
        assert!(set_everyone_removed(dir.path(), false).unwrap());
        assert!(saved(dir.path()).get("everyoneRemoved").is_none());
    }
}
