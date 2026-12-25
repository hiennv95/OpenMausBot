use std::io::Write;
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

/// Gives a department that has none a stable key; false when the file cannot be read or written.
pub(super) fn ensure_key(directory: &Path, name: &str) -> bool {
    let path = directory.join(FILE);
    if !path.exists() {
        return true;
    }
    let Some(Value::Object(_)) = std::fs::read(&path)
        .ok()
        .and_then(|bytes| omb_backend::json_input::from_slice::<Value>(&bytes).ok())
    else {
        return false;
    };
    let catalog = read(directory);
    let name = trim(name).to_owned();
    if name.is_empty()
        || !catalog.sections().contains(&name)
        || catalog.memory_keys.contains_key(&name)
    {
        return true;
    }
    let mut keys = catalog.memory_keys.clone();
    keys.insert(name.clone(), Value::String(name));
    let mut out = Map::new();
    out.insert("version".into(), json!(1));
    out.insert("memoryKeys".into(), Value::Object(keys));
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
    let Ok(text) = serde_json::to_string_pretty(&Value::Object(out)) else {
        return false;
    };
    let write = || -> std::io::Result<()> {
        let mut staged = tempfile::NamedTempFile::new_in(directory)?;
        staged.write_all(text.as_bytes())?;
        staged.as_file().sync_all()?;
        staged.persist(&path).map_err(|error| error.error)?;
        Ok(())
    };
    write().is_ok()
}
