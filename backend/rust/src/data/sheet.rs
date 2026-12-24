//! Pinned Node's `server/data/sheet.ts`, the parts the bot's tools read: the saved cards and the counter that names
//! result tables. Card ids and result tables draw from one counter, so an old id never answers with another card.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Map, Value, json};

use super::limits::SHEET_CARDS_MAX;

pub const SHEET_FILE: &str = "sheet.json";

pub struct Sheet {
    dir: PathBuf,
    bot_id: String,
    stored: Map<String, Value>,
    broadcast: Option<Broadcast>,
}

/// Receives `DataBroadcast` frames.
pub type Broadcast = Arc<dyn Fn(Value) + Send + Sync>;

pub(super) fn now() -> String {
    // `Date.prototype.toISOString`: milliseconds and `Z`.
    let now = jiff::Timestamp::now();
    now.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

fn card_seq(card: &Value) -> u64 {
    card.get("id")
        .and_then(Value::as_str)
        .and_then(|id| id.strip_prefix("c_"))
        .filter(|digits| !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|digits| digits.parse().ok())
        .unwrap_or(0)
}

impl Sheet {
    /// Reads `<bot folder>/sheet.json` the way Node's store loads it: an unreadable or misshapen file starts empty, and a
    /// card a restart cut off while running is failed.
    pub fn load(dir: &Path, bot_id: &str) -> Self {
        let fresh = || {
            let mut stored = Map::new();
            stored.insert("version".into(), json!(1));
            stored.insert("botId".into(), json!(bot_id));
            stored.insert("cards".into(), json!([]));
            stored.insert("sources".into(), json!([]));
            stored.insert("updatedAt".into(), json!(now()));
            stored.insert("seq".into(), json!(0));
            stored
        };
        let parsed = fs::read(dir.join(SHEET_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        let stored = match parsed {
            Some(Value::Object(sheet))
                if sheet.get("version") == Some(&json!(1))
                    && sheet.get("cards").is_some_and(Value::is_array)
                    && sheet.get("sources").is_some_and(Value::is_array) =>
            {
                let at = now();
                let mut cards: Vec<Value> = sheet["cards"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|card| card.get("id").is_some_and(Value::is_string))
                    .cloned()
                    .collect();
                for card in &mut cards {
                    if card.get("status").and_then(Value::as_str) == Some("running") {
                        card["status"] = json!("failed");
                        card["error"] = json!({"code": "cancelled", "message": "The server restarted while this ran."});
                        card["updatedAt"] = json!(at);
                    }
                }
                let highest = cards.iter().map(card_seq).max().unwrap_or(0);
                let seq = sheet
                    .get("seq")
                    .and_then(Value::as_f64)
                    .filter(|seq| seq.fract() == 0.0 && seq.abs() <= 9_007_199_254_740_991.0)
                    .map_or(0, |seq| seq.max(0.0) as u64);
                let sources: Vec<Value> = sheet["sources"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|source| source.get("name").is_some_and(Value::is_string))
                    .cloned()
                    .collect();
                let mut stored = Map::new();
                stored.insert("version".into(), json!(1));
                stored.insert("botId".into(), json!(bot_id));
                stored.insert("cards".into(), Value::Array(cards));
                stored.insert("sources".into(), Value::Array(sources));
                stored.insert(
                    "updatedAt".into(),
                    sheet
                        .get("updatedAt")
                        .filter(|at| at.is_string())
                        .cloned()
                        .unwrap_or(json!(at)),
                );
                stored.insert("seq".into(), json!(seq.max(highest)));
                stored
            }
            _ => fresh(),
        };
        Self {
            dir: dir.to_owned(),
            bot_id: bot_id.to_owned(),
            stored,
            broadcast: None,
        }
    }

    pub fn with_broadcast(mut self, broadcast: Option<Broadcast>) -> Self {
        self.broadcast = broadcast;
        self
    }

    pub fn bot_id(&self) -> &str {
        &self.bot_id
    }

    pub fn cards(&self) -> &[Value] {
        self.stored["cards"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    /// Reserves `q_<n>` on disk before the query can replace an older result.
    pub fn next_result_name(&mut self) -> io::Result<String> {
        let seq = self.stored["seq"].as_u64().unwrap_or(0) + 1;
        self.stored.insert("seq".into(), json!(seq));
        self.persist()?;
        Ok(format!("q_{seq}"))
    }

    /// `recordSource`: one entry a table name, the newest load kept.
    pub fn record_source(&mut self, source: Value) -> io::Result<()> {
        let sources = self.stored["sources"].as_array_mut().expect("sources list");
        match sources
            .iter_mut()
            .find(|entry| entry["name"] == source["name"])
        {
            Some(entry) => *entry = source,
            None => sources.push(source),
        }
        self.save()
    }

    /// `DataSheet`: what a client sees, without the counter.
    pub fn view(&self) -> Value {
        let mut sheet = self.stored.clone();
        sheet.remove("seq");
        Value::Object(sheet)
    }

    pub fn card(&self, id: &str) -> Option<&Value> {
        self.cards().iter().find(|card| card["id"] == id)
    }

    pub fn outline(&self) -> Vec<Value> {
        self.cards()
            .iter()
            .map(|card| json!({"id": card["id"], "title": card["title"], "kind": card["kind"]}))
            .collect()
    }

    fn cards_mut(&mut self) -> &mut Vec<Value> {
        self.stored["cards"].as_array_mut().expect("cards list")
    }

    /// Adds a running card; answers its id and the results of the cards that made room for it.
    pub fn add_card(&mut self, mut card: Map<String, Value>) -> io::Result<(String, Vec<String>)> {
        let seq = self.stored["seq"].as_u64().unwrap_or(0) + 1;
        self.stored.insert("seq".into(), json!(seq));
        let (id, at) = (format!("c_{seq}"), now());
        card.insert("id".into(), json!(id));
        card.insert("status".into(), json!("running"));
        card.insert("createdAt".into(), json!(at));
        card.insert("updatedAt".into(), json!(at));
        let cards = self.cards_mut();
        cards.push(Value::Object(card));
        let mut dropped = Vec::new();
        while cards.len() > SHEET_CARDS_MAX {
            let oldest = cards[..cards.len() - 1]
                .iter()
                .position(|card| card["pinned"] != true)
                .unwrap_or(0);
            let gone = cards.remove(oldest);
            dropped.extend(gone["result"].as_str().map(str::to_owned));
        }
        self.save()?;
        Ok((id, dropped))
    }

    /// Sets the patch's fields and drops the named ones; `None` without such a card.
    pub fn update_card(
        &mut self,
        id: &str,
        patch: Map<String, Value>,
        dropped: &[&str],
    ) -> io::Result<Option<Value>> {
        let Some(card) = self
            .cards_mut()
            .iter_mut()
            .find(|card| card["id"] == id)
            .and_then(Value::as_object_mut)
        else {
            return Ok(None);
        };
        card.retain(|key, _| !dropped.contains(&key.as_str()));
        card.extend(patch);
        card.insert("updatedAt".into(), json!(now()));
        let card = Value::Object(card.clone());
        self.save()?;
        Ok(Some(card))
    }

    pub fn remove_card(&mut self, id: &str) -> io::Result<Option<Value>> {
        let cards = self.cards_mut();
        let Some(index) = cards.iter().position(|card| card["id"] == id) else {
            return Ok(None);
        };
        let card = cards.remove(index);
        self.save()?;
        Ok(Some(card))
    }

    fn save(&mut self) -> io::Result<()> {
        self.stored.insert("updatedAt".into(), json!(now()));
        self.persist()?;
        if let Some(broadcast) = &self.broadcast {
            broadcast(json!({"kind": "data", "botId": self.bot_id, "sheet": self.view()}));
        }
        Ok(())
    }

    fn persist(&self) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.dir, fs::Permissions::from_mode(0o700));
        }
        let text = to_pretty(&Value::Object(self.stored.clone()));
        let mut temp = tempfile::NamedTempFile::new_in(&self.dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            temp.as_file()
                .set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        temp.write_all(text.as_bytes())?;
        temp.as_file().sync_all()?;
        temp.persist(self.dir.join(SHEET_FILE))
            .map_err(|error| error.error)?;
        Ok(())
    }
}

/// `JSON.stringify(value, null, 2)`.
fn to_pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn result_names_continue_after_the_highest_card_and_survive_a_reload() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join(SHEET_FILE),
            r#"{"version":1,"botId":"b","cards":[{"id":"c_7","status":"running","updatedAt":"x"}],"sources":[],"updatedAt":"u","seq":3}"#,
        )
        .unwrap();
        let mut sheet = Sheet::load(dir.path(), "b");
        assert_eq!(sheet.cards()[0]["status"], "failed");
        assert_eq!(sheet.next_result_name().unwrap(), "q_8");
        let mut again = Sheet::load(dir.path(), "b");
        assert_eq!(again.next_result_name().unwrap(), "q_9");
    }

    #[test]
    fn a_missing_or_misshapen_sheet_starts_empty() {
        let dir = tempfile::tempdir().unwrap();
        let mut sheet = Sheet::load(dir.path(), "b");
        assert!(sheet.cards().is_empty());
        assert_eq!(sheet.next_result_name().unwrap(), "q_1");
        fs::write(dir.path().join(SHEET_FILE), "{\"version\":2}").unwrap();
        assert_eq!(
            Sheet::load(dir.path(), "b").next_result_name().unwrap(),
            "q_1"
        );
    }
}
