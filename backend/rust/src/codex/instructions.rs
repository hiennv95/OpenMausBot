//! Codex owns the chat history; the receipt on disk only remembers which bot rules a native thread last carried.
use super::text::utf16_len;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

const NATIVE_RULES_SEPARATOR: &str = "\n\n";
const NO_BOT_RULES: &str = "No OpenMausBot bot-specific instructions remain.";
const REPLACEMENT_PREFIX: &str = "The following replaces the previous developer instruction block supplied by OpenMausBot, including its native configured rules and bot-specific instructions. Other Codex instructions and permissions still apply.\n\n";
const LINUX_SANDBOX_NOTE: &str = "Shell commands here run in Codex's Linux sandbox: root-owned files appear owned by nobody (uid 65534) and the network may be blocked, so ssh and git over SSH can fail with \"Bad owner or permissions on /etc/ssh/...\". That is usually the sandbox, not a host fault: run them through an approved escalation outside the sandbox before calling it one.";

fn digest(value: &str) -> String {
    Sha256::digest(value.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub(super) fn sandbox_note(thread: &Value, turn: &Value) -> &'static str {
    if cfg!(not(target_os = "linux")) {
        return "";
    }
    if let Some(kind) = turn["sandboxPolicy"]["type"].as_str() {
        return if kind == "dangerFullAccess" || kind == "externalSandbox" {
            ""
        } else {
            LINUX_SANDBOX_NOTE
        };
    }
    if thread["permissions"].is_string() {
        return "";
    }
    match thread["sandbox"].as_str() {
        Some("danger-full-access") | None => "",
        Some(_) => LINUX_SANDBOX_NOTE,
    }
}

/// Native configured rules go last, keeping their precedence over the bot's.
pub(super) fn developer_instructions(
    config: &Value,
    bot: &str,
    sandbox_note: &str,
) -> Result<String, String> {
    let Some(config) = config.as_object() else {
        return Err(
            "Codex returned no effective configuration; cannot safely update bot instructions."
                .into(),
        );
    };
    let configured = match config.get("developer_instructions") {
        None | Some(Value::Null) => "",
        Some(Value::String(text)) => text,
        Some(_) => return Err(
            "Codex returned invalid developer instructions; cannot safely update bot instructions."
                .into(),
        ),
    };
    let trailing = [sandbox_note, configured]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    Ok(if trailing.is_empty() {
        bot.to_owned()
    } else {
        format!(
            "{}{NATIVE_RULES_SEPARATOR}{trailing}",
            if bot.is_empty() { NO_BOT_RULES } else { bot }
        )
    })
}

/// Providers merge developer content into one system prompt with a hard cap (GLM rejects above 100,000). Only Codex's own
/// ChatGPT login on OpenAI's provider was measured at 800,000.
pub(super) fn limit(chatgpt_login: bool, provider: Option<&str>) -> u64 {
    if chatgpt_login && provider == Some("openai") {
        800_000
    } else {
        85_000
    }
}

/// Section digests in prompt order, as a JavaScript object keeps them.
#[derive(Clone, Default, PartialEq)]
struct Sections(Vec<(String, String)>);

impl Sections {
    fn insert(&mut self, key: String, digest: String) {
        match self.0.iter_mut().find(|(id, _)| *id == key) {
            Some(entry) => entry.1 = digest,
            None => self.0.push((key, digest)),
        }
    }
    fn get(&self, key: &str) -> Option<&String> {
        self.0
            .iter()
            .find(|(id, _)| id == key)
            .map(|(_, digest)| digest)
    }
    fn contains_key(&self, key: &str) -> bool {
        self.get(key).is_some()
    }
    fn keys(&self) -> impl Iterator<Item = &String> {
        self.0.iter().map(|(id, _)| id)
    }
    fn values(&self) -> impl Iterator<Item = &String> {
        self.0.iter().map(|(_, digest)| digest)
    }
}

impl FromIterator<(String, String)> for Sections {
    fn from_iter<I: IntoIterator<Item = (String, String)>>(items: I) -> Self {
        let mut sections = Self::default();
        for (key, digest) in items {
            sections.insert(key, digest);
        }
        sections
    }
}

impl serde::Serialize for Sections {
    fn serialize<S: serde::Serializer>(&self, out: S) -> Result<S::Ok, S::Error> {
        out.collect_map(self.0.iter().map(|(key, digest)| (key, digest)))
    }
}
type Openings = std::collections::BTreeMap<String, [String; 2]>;

/// The stable prompt's sections, in order: id, length in UTF-16 units, and the label people read.
pub type Layout = Vec<(String, usize, Option<String>)>;

#[derive(Clone, Default)]
struct Receipt {
    instructions: String,
    volatile: Option<String>,
    roster: Option<String>,
    launched_instructions: Option<String>,
    launched_roster: Option<String>,
    launched_length: Option<u64>,
    injected: Option<u64>,
    sections: Option<Sections>,
    launched_sections: Option<Sections>,
    openings: Option<Openings>,
}

impl Receipt {
    fn to_json(&self) -> Value {
        let mut map = Map::new();
        map.insert("instructions".into(), json!(self.instructions));
        for (key, value) in [
            ("volatile", &self.volatile),
            ("roster", &self.roster),
            ("launchedInstructions", &self.launched_instructions),
            ("launchedRoster", &self.launched_roster),
        ] {
            if let Some(value) = value {
                map.insert(key.into(), json!(value));
            }
        }
        for (key, value) in [
            ("launchedLength", self.launched_length),
            ("injected", self.injected),
        ] {
            if let Some(value) = value {
                map.insert(key.into(), json!(value));
            }
        }
        for (key, value) in [
            ("sections", &self.sections),
            ("launchedSections", &self.launched_sections),
        ] {
            if let Some(value) = value {
                map.insert(key.into(), json!(value));
            }
        }
        if let Some(openings) = &self.openings {
            map.insert("openings".into(), json!(openings));
        }
        Value::Object(map)
    }
}

fn is_fingerprint(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn safe_count(value: &Value) -> Option<u64> {
    value.as_u64().filter(|n| *n <= 9_007_199_254_740_991)
}

fn section_digests(value: Option<&Value>) -> Option<Sections> {
    let map = value?.as_object()?;
    map.iter()
        .map(|(key, digest)| {
            let digest = digest.as_str()?;
            (digest.len() == 16
                && digest
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
            .then(|| (key.clone(), digest.to_owned()))
        })
        .collect()
}

fn read_openings(value: Option<&Value>) -> Option<Openings> {
    let map = value?.as_object()?;
    map.iter()
        .map(|(key, pair)| {
            let [label, text] = pair.as_array()?.as_slice() else {
                return None;
            };
            Some((
                key.clone(),
                [label.as_str()?.to_owned(), text.as_str()?.to_owned()],
            ))
        })
        .collect()
}

fn parse_receipt(raw: &str) -> Result<Option<Receipt>, String> {
    let trimmed = super::text::trim(raw);
    if trimmed.is_empty() {
        return Ok(None);
    }
    if is_fingerprint(trimmed) {
        return Ok(Some(Receipt {
            instructions: trimmed.to_owned(),
            ..Receipt::default()
        }));
    }
    let Ok(Value::Object(record)) = crate::json_input::from_str::<Value>(trimmed) else {
        return Ok(None);
    };
    let Some(instructions) = record
        .get("instructions")
        .and_then(Value::as_str)
        .filter(|text| is_fingerprint(text))
    else {
        return Ok(None);
    };
    let fingerprint = |key: &str| {
        record
            .get(key)
            .and_then(Value::as_str)
            .filter(|text| is_fingerprint(text))
            .map(str::to_owned)
    };
    Ok(Some(Receipt {
        instructions: instructions.to_owned(),
        volatile: fingerprint("volatile"),
        roster: fingerprint("roster"),
        launched_instructions: fingerprint("launchedInstructions"),
        launched_roster: fingerprint("launchedRoster"),
        launched_length: record.get("launchedLength").and_then(safe_count),
        injected: record.get("injected").and_then(safe_count),
        sections: section_digests(record.get("sections")),
        launched_sections: section_digests(record.get("launchedSections")),
        openings: read_openings(record.get("openings")),
    }))
}

fn receipt_path(data_dir: &Path, key: &str, native_thread_id: &str) -> PathBuf {
    let name = serde_json::to_string(&[key, native_thread_id]).unwrap_or_default();
    data_dir
        .join("codex-instructions")
        .join(format!("{}.sha256", digest(&name)))
}

fn read_receipt(path: &Path) -> Result<Option<Receipt>, String> {
    match fs::read_to_string(path) {
        Ok(raw) => parse_receipt(&raw),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

fn write_atomic(path: &Path, value: &Value) -> Result<(), String> {
    let directory = path.parent().ok_or("receipt path has no folder")?;
    fs::create_dir_all(directory).map_err(|error| error.to_string())?;
    let mut file = tempfile::Builder::new()
        .prefix(".receipt-")
        .tempfile_in(directory)
        .map_err(|error| error.to_string())?;
    file.write_all(value.to_string().as_bytes())
        .map_err(|error| error.to_string())?;
    file.persist(path)
        .map_err(|error| error.error.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

const EMPTY_SECTION_TEXT: &str = "";
const OPENING_CHARS: usize = 100;
const SECTIONS_PREFIX: &str = "The following updates the developer instruction block supplied by OpenMausBot. Only the sections named below changed: each one replaces or withdraws the earlier text it quotes, and every other part of the latest block, its native configured rules included, still applies. Other Codex instructions and permissions still apply.";

fn section_digest(text: &str) -> String {
    digest(text)[..16].to_owned()
}

fn units(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

fn slice(units: &[u16], from: usize, to: usize) -> String {
    let (from, to) = (from.min(units.len()), to.min(units.len()));
    String::from_utf16_lossy(&units[from.min(to)..to])
}

fn opening(text: &str) -> String {
    let words = super::text::trim(text)
        .split(super::text::is_js_space)
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let all = units(&words);
    if all.len() <= OPENING_CHARS {
        return words;
    }
    let cut = slice(&all, 0, OPENING_CHARS);
    let space = cut
        .encode_utf16()
        .collect::<Vec<_>>()
        .iter()
        .rposition(|unit| *unit == 32);
    match space {
        Some(at) if at > OPENING_CHARS / 2 => slice(&all, 0, at),
        _ => cut,
    }
}

fn section_openings(
    instructions: &[u16],
    layout: Option<&Layout>,
    previous: Option<&Receipt>,
    keep: &[Option<&Sections>],
) -> Option<Openings> {
    let layout = layout?;
    let mut all = previous
        .and_then(|p| p.openings.clone())
        .unwrap_or_default();
    let mut offset = 0;
    for (id, length, label) in layout {
        let text = slice(instructions, offset, offset + length);
        offset += length;
        if !super::text::trim(&text).is_empty() {
            all.insert(
                section_digest(&text),
                [label.clone().unwrap_or_else(|| id.clone()), opening(&text)],
            );
        }
    }
    let wanted: std::collections::HashSet<&String> = keep
        .iter()
        .flatten()
        .flat_map(|sections| sections.values())
        .collect();
    let kept: Openings = all
        .into_iter()
        .filter(|(key, _)| wanted.contains(key))
        .collect();
    (!kept.is_empty()).then_some(kept)
}

fn section_digests_without_roster(
    instructions: &[u16],
    layout: Option<&Layout>,
    roster: &str,
) -> Option<Sections> {
    let layout = layout.filter(|layout| !layout.is_empty())?;
    let mut sections = Sections::default();
    let mut offset = 0;
    for (id, length, _) in layout {
        let text = slice(instructions, offset, offset + length);
        offset += length;
        if roster.is_empty() || text != roster {
            sections.insert(id.clone(), section_digest(&text));
        }
    }
    let native = slice(instructions, offset, instructions.len());
    if offset > instructions.len()
        || (!native.is_empty() && !native.starts_with(NATIVE_RULES_SEPARATOR))
    {
        return None;
    }
    if !native.is_empty() {
        sections.insert("native-rules".into(), section_digest(&native));
    }
    Some(sections)
}

fn sections_update(
    instructions: &[u16],
    layout: Option<&Layout>,
    roster: &str,
    before: Option<&Sections>,
    after: Option<&Sections>,
    openings: Option<&Openings>,
) -> Option<String> {
    let (layout, before, after) = (layout?, before?, after?);
    if before.get("native-rules") != after.get("native-rules") {
        return None;
    }
    let kept = |from: &Sections, other: &Sections| {
        from.keys()
            .filter(|id| other.contains_key(*id))
            .cloned()
            .collect::<Vec<_>>()
    };
    if kept(before, after) != kept(after, before) {
        return None;
    }
    let empty = section_digest(EMPTY_SECTION_TEXT);
    let mut parts = Vec::new();
    let mut skipped = false;
    let mut offset = 0;
    for (id, length, label) in layout {
        let text = slice(instructions, offset, offset + length);
        offset += length;
        if !roster.is_empty() && text == roster {
            continue;
        }
        if before.get(id) == after.get(id) {
            skipped |= !super::text::trim(&text).is_empty();
            continue;
        }
        let earlier = before
            .get(id)
            .filter(|digest| **digest != empty)
            .and_then(|digest| openings.and_then(|o| o.get(digest)));
        if before.get(id).is_some_and(|digest| *digest != empty) && earlier.is_none() {
            return None;
        }
        let name = format!(
            "\"{}\"",
            label
                .clone()
                .or_else(|| earlier.map(|e| e[0].clone()))
                .unwrap_or_else(|| id.clone())
        );
        let trimmed = super::text::trim(&text);
        if !trimmed.is_empty() {
            parts.push(match earlier {
                Some(earlier) => format!("## {name} section: the earlier text that began \"{}\" is replaced and now reads:\n{trimmed}", earlier[1]),
                None => format!("## {name} section, new:\n{trimmed}"),
            });
        } else if let Some(earlier) = earlier {
            parts.push(format!("## {name} section is withdrawn: the earlier text that began \"{}\" no longer applies. Disregard it.", earlier[1]));
        }
    }
    for (id, was) in &before.0 {
        if after.contains_key(id) || id == "native-rules" || *was == empty {
            continue;
        }
        let earlier = openings?.get(was)?;
        parts.push(format!("## \"{}\" section is withdrawn: the earlier text that began \"{}\" no longer applies. Disregard it.", earlier[0], earlier[1]));
    }
    (skipped && !parts.is_empty()).then(|| format!("{SECTIONS_PREFIX}\n\n{}", parts.join("\n\n")))
}

/// What the turn hands `sync`: the block, the split halves, and what Codex already carries.
pub(super) struct Block<'a> {
    pub instructions: &'a str,
    pub volatile: &'a str,
    pub roster: &'a str,
    pub layout: Option<&'a Layout>,
    pub resumed: bool,
    pub limit: u64,
    pub can_reset: bool,
    pub mention: bool,
    /// False only for a warm connection Node reuses; Rust launches every turn's process itself.
    pub config_updated: bool,
}

/// What a turn must still do after the receipt is read: send an update first, and write the receipt once Codex took the input.
pub(super) struct Sync {
    pub inject: Option<Value>,
    /// The session is replaced instead: its instructions would outgrow what the provider takes.
    pub reset: Option<&'static str>,
    pub deliver_volatile: bool,
    pub had_volatile: bool,
    pub deliver_roster: bool,
    pub had_roster: bool,
    path: PathBuf,
    previous: Option<Receipt>,
    after_inject: Option<Receipt>,
    committed: Option<Receipt>,
    pending: Option<Receipt>,
    persisted: Option<Receipt>,
}

pub(super) fn sync(
    data_dir: &Path,
    key: &str,
    native_thread_id: &str,
    block: Block<'_>,
) -> Result<Sync, String> {
    let Block {
        instructions,
        volatile,
        roster,
        layout,
        resumed,
        limit,
        can_reset,
        mention,
        config_updated,
    } = block;
    let path = receipt_path(data_dir, key, native_thread_id);
    let previous = read_receipt(&path)?;
    let keyed = if !roster.is_empty() && instructions.contains(roster) {
        instructions.replacen(roster, "", 1)
    } else {
        instructions.to_owned()
    };
    let fingerprint = digest(&keyed);
    let full_fingerprint = digest(instructions);
    let roster_fingerprint = digest(roster);
    let volatile_fingerprint = digest(volatile);
    let empty = digest("");
    let all = units(instructions);
    let length = all.len() as u64;
    let injected = previous
        .as_ref()
        .and_then(|p| p.injected.or(p.launched_length))
        .unwrap_or(if resumed { length } else { 0 });
    let sections = section_digests_without_roster(&all, layout, roster);
    let had_volatile = previous
        .as_ref()
        .and_then(|p| p.volatile.as_deref())
        .is_some_and(|v| v != empty);
    let had_roster = previous
        .as_ref()
        .and_then(|p| p.roster.as_deref())
        .is_some_and(|v| v != empty);
    let legacy_unchanged = previous.as_ref().is_some_and(|p| {
        p.roster.is_none() && !roster.is_empty() && p.instructions == full_fingerprint
    });
    let changed = resumed
        && previous.as_ref().map(|p| p.instructions.as_str()) != Some(fingerprint.as_str())
        && !legacy_unchanged;
    let sections_only = if changed {
        sections_update(
            &all,
            layout,
            roster,
            previous.as_ref().and_then(|p| p.sections.as_ref()),
            sections.as_ref(),
            previous.as_ref().and_then(|p| p.openings.as_ref()),
        )
    } else {
        None
    };
    let full_block = format!(
        "{REPLACEMENT_PREFIX}{}",
        if instructions.is_empty() {
            NO_BOT_RULES
        } else {
            instructions
        }
    );
    let replacement = match sections_only {
        Some(update) if utf16_len(&update) < utf16_len(&full_block) => update,
        _ => full_block.clone(),
    };
    let replacement_length = utf16_len(&replacement) as u64;
    if can_reset && changed && injected + replacement_length > limit {
        return Ok(Sync {
            inject: None,
            reset: Some("instruction-overflow"),
            deliver_volatile: false,
            had_volatile,
            deliver_roster: false,
            had_roster,
            path,
            previous,
            after_inject: None,
            committed: None,
            pending: None,
            persisted: None,
        });
    }
    let tracking_roster = !roster.is_empty()
        || previous
            .as_ref()
            .is_some_and(|p| p.roster.is_some() || p.launched_roster.is_some());
    let roster_in_developer =
        !resumed || (changed && replacement == full_block) || legacy_unchanged;
    let deliver_roster = !roster_in_developer
        && match previous.as_ref().and_then(|p| p.roster.as_ref()) {
            Some(had) => *had != roster_fingerprint,
            None => !roster.is_empty(),
        };
    let deliver_volatile = !resumed
        || previous.as_ref().and_then(|p| p.volatile.as_deref())
            != Some(volatile_fingerprint.as_str())
        || mention;
    let previous_launched = previous
        .as_ref()
        .and_then(|p| p.launched_instructions.clone());
    let launched_instructions = if config_updated {
        Some(fingerprint.clone())
    } else {
        previous_launched.clone().or_else(|| {
            previous.as_ref().map(|p| {
                if legacy_unchanged {
                    fingerprint.clone()
                } else {
                    p.instructions.clone()
                }
            })
        })
    };
    let launched_roster = tracking_roster.then(|| {
        if config_updated {
            roster_fingerprint.clone()
        } else {
            previous
                .as_ref()
                .and_then(|p| p.launched_roster.clone())
                .or_else(|| legacy_unchanged.then(|| roster_fingerprint.clone()))
                .or_else(|| previous.as_ref().and_then(|p| p.roster.clone()))
                .unwrap_or_else(|| empty.clone())
        }
    });
    let launched_length = if config_updated {
        Some(length)
    } else {
        previous.as_ref().and_then(|p| p.launched_length)
    };
    let launched_sections = if config_updated {
        sections.clone()
    } else if previous_launched.is_some() {
        previous.as_ref().and_then(|p| p.launched_sections.clone())
    } else {
        previous.as_ref().and_then(|p| p.sections.clone())
    };
    let openings = section_openings(
        &all,
        layout,
        previous.as_ref(),
        &[sections.as_ref(), launched_sections.as_ref()],
    );
    let next_injected = if !resumed {
        length
    } else if changed {
        injected + replacement_length
    } else {
        injected
    };
    let launched_differs = launched_instructions
        .as_ref()
        .filter(|launched| **launched != fingerprint)
        .cloned();
    let acknowledged_roster = if roster_in_developer {
        tracking_roster.then(|| roster_fingerprint.clone())
    } else {
        previous.as_ref().and_then(|p| p.roster.clone())
    };
    let acknowledged = Receipt {
        instructions: fingerprint.clone(),
        volatile: None,
        roster: acknowledged_roster,
        launched_instructions: launched_differs.clone(),
        launched_roster: launched_roster.clone(),
        launched_length,
        injected: Some(next_injected),
        sections: sections.clone(),
        launched_sections: launched_sections
            .clone()
            .filter(|_| launched_differs.is_some()),
        openings,
    };
    let launched_changed = launched_differs != previous_launched
        || launched_roster != previous.as_ref().and_then(|p| p.launched_roster.clone())
        || launched_length != previous.as_ref().and_then(|p| p.launched_length);
    let pending = changed.then(|| {
        let mut rest = previous.clone().unwrap_or_default();
        rest.sections = None;
        Receipt {
            instructions: digest("\0unconfirmed"),
            injected: Some(injected + replacement_length),
            launched_instructions: previous.as_ref().map(|p| {
                p.launched_instructions
                    .clone()
                    .unwrap_or_else(|| p.instructions.clone())
            }),
            launched_sections: previous.as_ref().and_then(|p| {
                if p.launched_instructions.is_some() {
                    p.launched_sections.clone()
                } else {
                    p.sections.clone()
                }
            }),
            ..rest
        }
    });
    let persisted =
        (!resumed || changed || legacy_unchanged || launched_changed).then(|| Receipt {
            volatile: (resumed && !changed)
                .then(|| previous.as_ref().and_then(|p| p.volatile.clone()))
                .flatten(),
            ..acknowledged.clone()
        });
    let final_roster = tracking_roster.then(|| roster_fingerprint.clone());
    let needs_commit = !resumed
        || changed
        || legacy_unchanged
        || previous.as_ref().and_then(|p| p.volatile.as_deref())
            != Some(volatile_fingerprint.as_str())
        || final_roster != previous.as_ref().and_then(|p| p.roster.clone());
    let committed = needs_commit.then(|| Receipt {
        volatile: Some(volatile_fingerprint.clone()),
        roster: final_roster.or(acknowledged.roster.clone()),
        ..acknowledged.clone()
    });
    let inject = changed.then(|| json!({
        "threadId": native_thread_id,
        "items": [{"type": "message", "role": "developer", "content": [{"type": "input_text", "text": replacement}]}],
    }));
    Sync {
        inject,
        reset: None,
        deliver_volatile,
        had_volatile,
        deliver_roster,
        had_roster,
        path,
        previous,
        after_inject: None,
        committed,
        pending,
        persisted,
    }
    .start()
}

impl Sync {
    fn start(mut self) -> Result<Self, String> {
        if let Some(pending) = &self.pending {
            write_atomic(&self.path, &pending.to_json())?;
        }
        self.after_inject = self.persisted.clone();
        Ok(self)
    }

    /// Codex refused the update: the receipt goes back to what it was.
    pub fn refused(&self) {
        match &self.previous {
            Some(previous) => {
                let _ = write_atomic(&self.path, &previous.to_json());
            }
            None => {
                let _ = fs::remove_file(&self.path);
            }
        }
    }

    pub fn accepted(&self) -> Result<(), String> {
        match &self.after_inject {
            Some(receipt) => write_atomic(&self.path, &receipt.to_json()),
            None => Ok(()),
        }
    }

    /// Only after `turn/start` took the input may the receipt claim delivery.
    pub fn commit(&self) {
        if let Some(receipt) = &self.committed {
            let _ = write_atomic(&self.path, &receipt.to_json());
        }
    }
}

/// Codex compaction keeps only the thread's configured instructions, so the receipt returns to what the thread launched with.
pub(super) fn note_compaction(data_dir: &Path, key: &str, native_thread_id: &str) {
    let path = receipt_path(data_dir, key, native_thread_id);
    let Ok(Some(previous)) = read_receipt(&path) else {
        return;
    };
    let launched_sections = if previous.launched_instructions.is_some() {
        previous.launched_sections.clone()
    } else {
        previous.sections.clone()
    };
    let compacted = Receipt {
        instructions: previous
            .launched_instructions
            .clone()
            .unwrap_or(previous.instructions.clone()),
        volatile: None,
        roster: previous.launched_roster.clone(),
        launched_instructions: previous.launched_instructions.clone(),
        launched_roster: previous.launched_roster.clone(),
        launched_length: previous.launched_length,
        injected: previous.launched_length,
        sections: launched_sections.clone(),
        launched_sections: previous
            .launched_instructions
            .is_some()
            .then(|| launched_sections.clone())
            .flatten(),
        openings: previous.openings.clone(),
    };
    let _ = write_atomic(&path, &compacted.to_json());
}

const VOLATILE_NOTE: &str = "Context from OpenMausBot updated since this conversation started; it replaces any earlier copy:";
const VOLATILE_CLEARED: &str = "The OpenMausBot context notes from earlier in this conversation have been cleared; the standing instructions still apply.";
const ROSTER_NOTE: &str = "The team roster changed since this session started. It replaces the roster in your instructions:";
const ROSTER_CLEARED: &str =
    "The team roster in your instructions is out of date: it has no members now.";

pub(super) fn volatile_note(volatile: &str, had: bool) -> String {
    let text = super::text::trim(volatile);
    if !text.is_empty() {
        format!("{VOLATILE_NOTE}\n\n{text}")
    } else if had {
        VOLATILE_CLEARED.to_owned()
    } else {
        String::new()
    }
}

pub(super) fn roster_note(roster: &str, had: bool) -> String {
    let text = super::text::trim(roster);
    if !text.is_empty() {
        format!("{ROSTER_NOTE}\n\n{text}")
    } else if had {
        ROSTER_CLEARED.to_owned()
    } else {
        String::new()
    }
}

pub(super) fn with_note(note: &str, text: &str) -> String {
    match (note.is_empty(), text.is_empty()) {
        (true, _) => text.to_owned(),
        (false, true) => note.to_owned(),
        (false, false) => format!("{note}\n\n{text}"),
    }
}
