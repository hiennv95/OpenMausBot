//! The language of a line this server writes into a conversation.
use std::path::Path;

use serde_json::Value;

fn stored(path: &Path) -> Option<Value> {
    omb_backend::json_input::from_slice(&std::fs::read(path).ok()?).ok()
}

/// `personLanguages.forThread` outside a Team Cloud: the language set on this server, else the one every app that
/// pinged it shows, else none (English).
pub(in crate::workspace) fn of(directory: &Path) -> Option<String> {
    if let Some(tag) = stored(&directory.join("config.json"))
        .as_ref()
        .and_then(|config| config["language"].as_str())
    {
        return Some(tag.to_owned());
    }
    let file = stored(&directory.join("person-languages.json"))?;
    let tag = regex::Regex::new(r"\A[a-z]{2,3}(?:-[a-z0-9]{2,8}){0,3}\z").expect("language tag");
    let people = file["people"]
        .as_object()
        .filter(|_| file["version"] == 1)?;
    let mut heard = std::collections::BTreeSet::new();
    for (person, entry) in people {
        let language = entry["language"].as_str().filter(|text| tag.is_match(text));
        let (Some(language), true) = (language, entry["at"].is_number()) else {
            return None;
        };
        if person.is_empty() || person.chars().count() > 200 {
            return None;
        }
        heard.insert(language.to_owned());
    }
    (heard.len() == 1).then(|| heard.into_iter().next().expect("one language"))
}
