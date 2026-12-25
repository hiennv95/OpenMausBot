//! A skill on all of the person's bots: one record kept in the library's own format, and a marked copy of it among each
//! bot's own skills, brought up to date as that bot's skills are listed. Pinned Node: server/skills-for-all-bots.ts,
//! server/skills-for-all-bots-ops.ts, server/host/skills-for-all-bots-host.ts. Off a team every bot of the server is the
//! person's, which is the only case served here.

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Map, Value, json};

use super::bot::{BotSkills, SkillBot};
use super::files::{read_no_follow, sha256_hex, write_json};
use super::folder::{self, FolderFile};
use super::learned::{
    File, STAGED_GIST_MAX, STAGED_SKILL_FILE_MAX_BYTES, prepared_learned, squeeze,
};
use super::library::{Install, Library};
use super::manage::{
    Reply, SkillManage, SwitchAnswer, Turn, UNDO_STALE, failed, learn_source, parse_references,
    redact, trimmed,
};
use super::own::{OwnSkills, folder_digest};
use crate::data::js_slice;

const DIRECTORY: &str = "skills-for-all-bots";
/// Node's store for a server that is no Team Cloud.
const SCOPE: &str = "mine";
const SHARED_WITHOUT_TEAM: &str = "Several people use this server without it being a Team Cloud, so \"all my bots\" is not available here.";
const NO_LONGER_MATCHES: &str = "this approval card no longer matches its skill";

/// One bot that a skill on all bots reaches.
#[derive(Clone)]
pub struct ReachedBot {
    pub id: String,
    pub name: String,
}

/// Security invariant: a copy is stored and handed on only while every file of it still hashes as reviewed.
#[derive(Clone, PartialEq)]
struct SkillCopy {
    skill_md: String,
    files: Vec<(String, Vec<u8>)>,
    source: String,
}

impl SkillCopy {
    /// `copyDigest`.
    fn digest(&self) -> String {
        let mut files: Vec<&(String, Vec<u8>)> = self.files.iter().collect();
        files.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
        let mut parts = vec![sha256_hex(self.skill_md.as_bytes())];
        parts.extend(
            files
                .iter()
                .map(|(path, content)| format!("{path}\0{}", sha256_hex(content))),
        );
        sha256_hex(parts.join("\n").as_bytes())
    }

    fn folder_files(&self) -> Vec<FolderFile> {
        self.files
            .iter()
            .map(|(path, content)| FolderFile {
                path: path.clone(),
                content: content.clone(),
                executable: false,
            })
            .collect()
    }

    fn stored(&self) -> Value {
        let files: Vec<Value> = self
            .files
            .iter()
            .map(|(path, content)| match std::str::from_utf8(content) {
                Ok(text) => json!({ "path": path, "content": text }),
                Err(_) => {
                    json!({ "path": path, "content": STANDARD.encode(content), "base64": true })
                }
            })
            .collect();
        json!({ "skillMd": self.skill_md, "source": self.source, "files": files })
    }

    fn loaded(value: &Value) -> Option<Self> {
        let files = value["files"]
            .as_array()?
            .iter()
            .map(|file| {
                let content = file["content"].as_str()?;
                let bytes = if file["base64"] == true {
                    STANDARD.decode(content).ok()?
                } else {
                    content.as_bytes().to_vec()
                };
                Some((file["path"].as_str()?.to_owned(), bytes))
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            skill_md: value["skillMd"].as_str()?.to_owned(),
            files,
            source: value["source"].as_str()?.to_owned(),
        })
    }
}

/// The bots that keep a different copy of their own, and those that could not be brought in step yet.
#[derive(Default)]
struct Fanned {
    kept: Vec<String>,
    failed: Vec<String>,
}

struct Removed {
    fanned: Fanned,
    copy: Option<SkillCopy>,
    switches: Vec<(String, bool)>,
}

/// One change of the record at a time: a listing brings a bot's copies in step and may meet another one.
fn turn() -> MutexGuard<'static, ()> {
    static TURN: Mutex<()> = Mutex::new(());
    TURN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `entryKey`.
fn entry_key(entry: &Value) -> String {
    format!(
        "{}:{}",
        entry["sha256"].as_str().unwrap_or_default(),
        entry["filesSha256"].as_str().unwrap_or_default()
    )
}

/// The person's skills on all of their bots.
pub struct AllBots<'a> {
    own: &'a OwnSkills,
}

impl<'a> AllBots<'a> {
    pub fn new(own: &'a OwnSkills) -> Self {
        Self { own }
    }

    fn root(&self) -> PathBuf {
        self.own.data_dir().join(DIRECTORY).join(SCOPE)
    }

    fn library(&self) -> Library {
        Library::at(self.root(), self.own.data_dir().to_path_buf())
    }

    fn store_id(&self) -> Option<String> {
        let store = super::files::read_json(&self.root().join("store.json"))?;
        let id = store["id"].as_str()?;
        (id.len() == 36
            && id
                .bytes()
                .all(|byte| byte == b'-' || matches!(byte, b'0'..=b'9' | b'a'..=b'f')))
        .then(|| id.to_owned())
    }

    /// `ensureAllBotsStore`: a bot's copy names the store, so a copy that came with a moved bot is never taken away.
    fn ensure_store(&self) -> Result<String, String> {
        if let Some(id) = self.store_id() {
            return Ok(id);
        }
        let id = uuid::Uuid::new_v4().to_string();
        write_json(&self.root().join("store.json"), &json!({ "id": id }))
            .map_err(|error| error.to_string())?;
        Ok(id)
    }

    fn set_mark(&self, bot: &str, name: &str, mark: Option<Value>) -> bool {
        let mut manifest = self.own.manifest(bot);
        let Some(entry) = manifest.get_mut(name).and_then(Value::as_object_mut) else {
            return false;
        };
        match mark {
            Some(mark) => {
                entry.insert("allBots".into(), mark);
            }
            None => {
                entry.shift_remove("allBots");
            }
        }
        self.own.write_manifest(bot, &manifest).is_ok()
    }

    /// `ownCopy`: the bot's own copy as stored, while every file still verifies.
    fn own_copy(&self, bot: &str, name: &str) -> Option<SkillCopy> {
        let manifest = self.own.manifest(bot);
        let entry = manifest.get(name)?.as_object()?;
        let skill_md = self.own.read_file(bot, name)?;
        let listed: Vec<String> = entry
            .get("files")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|path| path.as_str().map(str::to_owned))
            .collect();
        let files = if listed.is_empty() {
            self.own
                .references(bot, name)?
                .into_iter()
                .map(|(path, content)| (path, content.into_bytes()))
                .collect()
        } else {
            let directory = self.own.directory(bot, name, entry)?;
            let expected = entry.get("filesSha256").and_then(Value::as_str)?;
            if folder_digest(&directory, &listed).as_deref() != Some(expected) {
                return None;
            }
            listed
                .into_iter()
                .map(|path| {
                    let bytes = read_no_follow(&directory.join(&path), None)?;
                    Some((path, bytes))
                })
                .collect::<Option<Vec<_>>>()?
        };
        Some(SkillCopy {
            skill_md,
            files,
            source: entry.get("source")?.as_str()?.to_owned(),
        })
    }

    /// `sharedCopy`.
    fn shared_copy(&self, name: &str) -> Option<SkillCopy> {
        let library = self.library();
        Some(SkillCopy {
            skill_md: library.read_file(name)?,
            files: library.read_files(name)?,
            source: library.index().get(name)?["source"].as_str()?.to_owned(),
        })
    }

    fn install_copy(
        &self,
        bot: &str,
        store: &str,
        name: &str,
        enabled: bool,
        adopted: bool,
    ) -> bool {
        let Some(copy) = self.shared_copy(name) else {
            return false;
        };
        let index = self.library().index();
        let Some(entry) = index.get(name) else {
            return false;
        };
        let mut files = vec![FolderFile {
            path: "SKILL.md".into(),
            content: copy.skill_md.clone().into_bytes(),
            executable: false,
        }];
        files.extend(copy.folder_files());
        if folder::install(self.own, bot, &copy.source, &files).is_err()
            || (enabled && self.own.set_enabled(bot, name, true).is_err())
        {
            return false;
        }
        self.set_mark(bot, name, Some(mark(store, entry, adopted)))
    }

    /// `syncBotCopies`: adds what the bot lacks, rewrites what changed and keeps its switch, takes away what was removed
    /// and adopts an identical copy of its own. The names that could not be brought in step are tried again next time.
    pub fn sync(&self, bot: &str) -> Vec<String> {
        if self.store_id().is_none() {
            return Vec::new();
        }
        let _turn = turn();
        self.sync_held(bot)
    }

    fn sync_held(&self, bot: &str) -> Vec<String> {
        let Some(store) = self.store_id() else {
            return Vec::new();
        };
        // An index that cannot be read says nothing about what was removed.
        let Ok(entries) = self.library().index_state(false) else {
            return Vec::new();
        };
        let Some(manifest) = self.own.manifest_if_readable(bot) else {
            return Vec::new();
        };
        let mut failed = Vec::new();
        for (name, entry) in &manifest {
            let mark = &entry["allBots"];
            if mark["store"] != store.as_str() {
                continue;
            }
            let adopted = mark["adopted"] == true;
            let done = match entries.get(name) {
                None if adopted => self.set_mark(bot, name, None),
                None => self.own.remove(bot, name).is_ok(),
                Some(wanted) if mark["sha256"] == entry_key(wanted).as_str() => true,
                // The new copy must be whole before the old one goes.
                Some(_) => {
                    self.shared_copy(name).is_some()
                        && self.own.remove(bot, name).is_ok()
                        && self.install_copy(bot, &store, name, entry["enabled"] == true, adopted)
                }
            };
            if !done {
                failed.push(name.clone());
            }
        }
        for (name, wanted) in &entries {
            let Some(entry) = manifest.get(name) else {
                if !self.install_copy(bot, &store, name, true, false) {
                    failed.push(name.clone());
                }
                continue;
            };
            if entry["allBots"]["store"] == store.as_str() {
                continue;
            }
            if let (Some(theirs), Some(shared)) = (self.own_copy(bot, name), self.shared_copy(name))
                && theirs.digest() == shared.digest()
            {
                self.set_mark(bot, name, Some(mark(&store, wanted, true)));
            }
        }
        failed
    }

    /// `listSkills` once the copies are in step, each current one marked.
    pub fn list(&self, bot: &str) -> Vec<Value> {
        self.sync(bot);
        let mut listed = self.own.list(bot);
        let Some(store) = self.store_id() else {
            return listed;
        };
        let manifest = self.own.manifest(bot);
        for skill in &mut listed {
            let name = skill["name"].as_str().unwrap_or_default();
            if manifest
                .get(name)
                .is_some_and(|entry| entry["allBots"]["store"] == store.as_str())
            {
                skill["allBots"] = json!(true);
            }
        }
        listed
    }

    /// Whether the bot's own skill of this name is a copy of one on all bots.
    pub fn holds(&self, bot: &str, name: &str) -> bool {
        self.list(bot)
            .iter()
            .any(|skill| skill["name"] == name && skill["allBots"] == true)
    }

    fn fan_out(&self, name: &str, bots: &[ReachedBot]) -> Fanned {
        let mut fanned = Fanned::default();
        let store = self.store_id();
        let on_all = self.library().index().contains_key(name);
        for bot in bots {
            if self.sync_held(&bot.id).iter().any(|other| other == name) {
                fanned.failed.push(bot.id.clone());
            }
            if on_all
                && self
                    .own
                    .manifest(&bot.id)
                    .get(name)
                    .is_some_and(|entry| entry["allBots"]["store"].as_str() != store.as_deref())
            {
                fanned.kept.push(bot.id.clone());
            }
        }
        fanned
    }

    /// `putOnAllBots`: a replacement that cannot be stored puts back the copy it replaced.
    fn put(&self, name: &str, copy: &SkillCopy, bots: &[ReachedBot]) -> Result<Fanned, String> {
        let _turn = turn();
        self.ensure_store()?;
        let library = self.library();
        let current = library.index_state(false)?.get(name).cloned();
        let existing = current.as_ref().and_then(|_| self.shared_copy(name));
        if current.is_some() && existing.is_none() {
            return Err(format!(
                "the copy of \"{name}\" on all your bots changed outside OpenMausBot; remove it and add it again"
            ));
        }
        if existing.as_ref().map(SkillCopy::digest) != Some(copy.digest()) {
            self.store(&library, name, copy, current.as_ref(), existing.as_ref())?;
        }
        Ok(self.fan_out(name, bots))
    }

    fn store(
        &self,
        library: &Library,
        name: &str,
        copy: &SkillCopy,
        current: Option<&Value>,
        existing: Option<&SkillCopy>,
    ) -> Result<(), String> {
        let changed = || format!("\"{name}\" changed while it was being updated; try again");
        let install = |copy: &SkillCopy| {
            library
                .install(Install {
                    name: name.to_owned(),
                    instructions: copy.skill_md.clone(),
                    source: copy.source.clone(),
                    approved: true,
                    files: copy.folder_files(),
                    ..Install::default()
                })
                .map(drop)
        };
        let Some(current) = current else {
            return install(copy);
        };
        let expect = current["sha256"].as_str().unwrap_or_default();
        if copy.files.is_empty() && existing.is_some_and(|existing| existing.files.is_empty()) {
            return library
                .update(name, &copy.skill_md, expect, Some(&copy.source))?
                .map(drop)
                .ok_or_else(changed);
        }
        if !library.retire(name, expect)? {
            return Err(changed());
        }
        install(copy).inspect_err(|_| {
            if let Some(existing) = existing {
                let _ = install(existing);
            }
        })
    }

    /// `removeFromAllBots`: the record's bytes go to the library's archive, never deleted.
    fn remove(&self, name: &str, bots: &[ReachedBot]) -> Result<Removed, String> {
        let _turn = turn();
        let library = self.library();
        let index = library.index_state(false)?;
        let Some(current) = index.get(name) else {
            return Err(format!("no skill named \"{name}\" is on all your bots"));
        };
        let copy = self.shared_copy(name);
        let store = self.store_id();
        let switches = bots
            .iter()
            .filter_map(|bot| {
                let manifest = self.own.manifest(&bot.id);
                let entry = manifest.get(name)?;
                (store.is_some() && entry["allBots"]["store"].as_str() == store.as_deref())
                    .then(|| (bot.id.clone(), entry["enabled"] == true))
            })
            .collect();
        if !library.retire(name, current["sha256"].as_str().unwrap_or_default())? {
            return Err(format!("\"{name}\" changed outside OpenMausBot; try again"));
        }
        Ok(Removed {
            fanned: self.fan_out(name, bots),
            copy,
            switches,
        })
    }

    /// `restoreSwitches`: each bot's switch as it was before a removal that is undone.
    fn restore_switches(&self, name: &str, switches: &[(String, bool)]) -> Vec<String> {
        switches
            .iter()
            .filter(|(bot, enabled)| {
                !self.holds(bot, name) || self.own.set_enabled(bot, name, *enabled).is_err()
            })
            .map(|(bot, _)| bot.clone())
            .collect()
    }

    fn record_path(&self, request_id: &str) -> Option<PathBuf> {
        (!request_id.is_empty()
            && request_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'))
        .then(|| {
            self.own
                .data_dir()
                .join(DIRECTORY)
                .join("requests")
                .join(format!("{request_id}.json"))
        })
    }

    fn drop_record(&self, request_id: &str) {
        if let Some(path) = self.record_path(request_id) {
            let _ = std::fs::remove_file(path);
        }
    }

    fn read_record(&self, request_id: &str) -> Option<Record> {
        Record::parse(&super::files::read_json(&self.record_path(request_id)?)?)
    }

    fn write_record(&self, request_id: &str, record: &Record) -> Result<(), String> {
        let path = self
            .record_path(request_id)
            .ok_or("the change could not be recorded")?;
        write_json(&path, &record.to_value()).map_err(|error| error.to_string())
    }

    /// `apply`: a recorded change; what Undo needs goes back into the record.
    fn apply(&self, record: &Record, bots: &[ReachedBot]) -> Result<(Record, Fanned), String> {
        let name = &record.name;
        let current = self.shared_copy(name);
        let changed = || {
            format!(
                "skill \"{name}\" changed after this card was shown; ask the bot to propose it again"
            )
        };
        let as_shown = current
            .as_ref()
            .is_some_and(|current| current.digest() == record.digest);
        let mut done = record.clone();
        if record.action == Action::Delete {
            if !as_shown {
                return Err(changed());
            }
            let removed = self.remove(name, bots)?;
            done.previous = removed.copy;
            done.switches = removed.switches;
            return Ok((done, removed.fanned));
        }
        if record.action == Action::Create && current.is_some() {
            return Err(format!(
                "\"{name}\" is already on all your bots; update it instead"
            ));
        }
        if record.action == Action::Update && !as_shown {
            return Err(changed());
        }
        let copy = record.copy.as_ref().ok_or(NO_LONGER_MATCHES)?;
        let fanned = self.put(name, copy, bots)?;
        done.digest = copy.digest();
        done.previous = current;
        Ok((done, fanned))
    }
}

fn mark(store: &str, entry: &Value, adopted: bool) -> Value {
    let mut mark = json!({ "store": store, "sha256": entry_key(entry) });
    if adopted {
        mark["adopted"] = json!(true);
    }
    mark
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Create,
    Update,
    Delete,
}

impl Action {
    fn of(word: &str) -> Option<Self> {
        match word {
            "create" => Some(Self::Create),
            "update" => Some(Self::Update),
            "delete" => Some(Self::Delete),
            _ => None,
        }
    }

    fn word(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Update => "update",
            Self::Delete => "delete",
        }
    }

    fn option(self) -> &'static str {
        match self {
            Self::Create => "Enable",
            Self::Update => "Update",
            Self::Delete => "Delete",
        }
    }

    fn line(self, which: &str) -> String {
        format!("server.allBotsSkill.{}.{which}", self.word())
    }
}

/// The exact change behind a card, kept on the server: an approval applies these files and no others.
#[derive(Clone)]
struct Record {
    action: Action,
    name: String,
    digest: String,
    copy: Option<SkillCopy>,
    previous: Option<SkillCopy>,
    switches: Vec<(String, bool)>,
}

impl Record {
    fn to_value(&self) -> Value {
        let mut record = json!({
            "scope": SCOPE, "action": self.action.word(), "name": self.name, "digest": self.digest,
        });
        if let Some(copy) = &self.copy {
            record["copy"] = copy.stored();
        }
        if let Some(previous) = &self.previous {
            record["previous"] = previous.stored();
        }
        if self.action == Action::Delete {
            record["switches"] = self
                .switches
                .iter()
                .map(|(bot, enabled)| json!({ "botId": bot, "enabled": enabled }))
                .collect();
        }
        record
    }

    /// `None` for another person's record too: only this server's one store is served.
    fn parse(value: &Value) -> Option<Self> {
        if value["scope"] != SCOPE {
            return None;
        }
        let copy = |key: &str| match value.get(key) {
            None => Some(None),
            Some(copy) => SkillCopy::loaded(copy).map(Some),
        };
        let switches = match value.get("switches") {
            None => Vec::new(),
            Some(switches) => switches
                .as_array()?
                .iter()
                .map(|one| Some((one["botId"].as_str()?.to_owned(), one["enabled"].as_bool()?)))
                .collect::<Option<_>>()?,
        };
        Some(Self {
            action: Action::of(value["action"].as_str()?)?,
            name: value["name"].as_str()?.to_owned(),
            digest: value["digest"].as_str()?.to_owned(),
            copy: copy("copy")?,
            previous: copy("previous")?,
            switches,
        })
    }
}

/// What a card shows of a change.
struct Shown {
    gist: String,
    preview: String,
    source: String,
    warnings: Vec<String>,
}

struct Proposed {
    copy: SkillCopy,
    name: String,
    gist: String,
    warnings: Vec<String>,
}

/// `proposed`: an update keeps the files beside SKILL.md that it does not mention, and a reference sent empty removes one.
fn proposed(
    body: &Map<String, Value>,
    update: bool,
    name: &str,
    current: Option<&SkillCopy>,
) -> Result<Proposed, String> {
    let skill_md = redact(
        body.get("skill_md")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    );
    if crate::js_data::trim(&skill_md).is_empty() {
        return Err(
            "skill_manage needs skill_md: the full SKILL.md including YAML frontmatter".into(),
        );
    }
    if skill_md.len() > STAGED_SKILL_FILE_MAX_BYTES {
        return Err(format!(
            "SKILL.md files must be at most {}KB",
            STAGED_SKILL_FILE_MAX_BYTES / 1024
        ));
    }
    let source = trimmed(body, "source");
    if source.is_empty() {
        return Err("source must be a URL, folder, or \"conversation\"".into());
    }
    let (removals, kept): (Vec<File>, Vec<File>) = parse_references(body.get("references"))?
        .into_iter()
        .partition(|(_, content)| crate::js_data::trim(content).is_empty());
    if let Some((path, _)) = removals.first().filter(|_| !update) {
        return Err(format!(
            "empty reference content removes a file only on update; give {path} its content"
        ));
    }
    let mut files = vec![("SKILL.md".to_owned(), skill_md)];
    files.extend(
        kept.into_iter()
            .filter(|(path, _)| !removals.iter().any(|(gone, _)| gone == path))
            .map(|(path, content)| (path, redact(&content))),
    );
    let prepared = prepared_learned(&files)?;
    if update && prepared.name != name {
        return Err(format!("updated SKILL.md name must remain \"{name}\""));
    }
    let mut beside: std::collections::BTreeMap<String, Vec<u8>> = current
        .filter(|_| update)
        .map(|current| current.files.iter().cloned().collect())
        .unwrap_or_default();
    let gone: std::collections::BTreeSet<&String> = removals.iter().map(|(path, _)| path).collect();
    for path in gone {
        if beside.remove(path).is_none() {
            return Err(format!(
                "cannot remove {path}: the skill has no such reference file"
            ));
        }
    }
    let mut prepared_files = prepared.files.into_iter();
    let (_, skill_md) = prepared_files.next().ok_or("SKILL.md is missing")?;
    beside.extend(prepared_files.map(|(path, content)| (path, content.into_bytes())));
    let asked = squeeze(&redact(
        body.get("gist").and_then(Value::as_str).unwrap_or_default(),
    ));
    let gist = js_slice(
        if asked.is_empty() {
            &prepared.description
        } else {
            &asked
        },
        STAGED_GIST_MAX,
    );
    Ok(Proposed {
        copy: SkillCopy {
            skill_md,
            files: beside.into_iter().collect(),
            source: learn_source(&source),
        },
        name: prepared.name,
        gist,
        warnings: prepared.warnings,
    })
}

fn names_of(ids: &[String], bots: &[ReachedBot]) -> Vec<String> {
    ids.iter()
        .map(|id| {
            bots.iter()
                .find(|bot| bot.id == *id)
                .map_or_else(|| id.clone(), |bot| bot.name.clone())
        })
        .collect()
}

/// A bot's own skills with its copies of the person's all-bots skills in step (`listSkills`).
pub fn own_list(skills: &BotSkills, bot_id: &str) -> Vec<Value> {
    if skills.source().all_bots(bot_id).is_some() {
        AllBots::new(&skills.own).list(bot_id)
    } else {
        skills.own.list(bot_id)
    }
}

impl SkillManage<'_> {
    fn all_bots(&self) -> AllBots<'_> {
        AllBots::new(&self.skills.own)
    }

    /// `claimed`: the change a call means for all of the person's bots; `None` when it is about the bot's own skill.
    fn claimed(&self, bot_id: &str, body: &Map<String, Value>) -> Option<(Action, String)> {
        let name = trimmed(body, "skill_name");
        let everywhere = body.get("all_bots") == Some(&Value::Bool(true));
        match body.get("action").and_then(Value::as_str)? {
            "create" | "import" if everywhere => Some((Action::Create, name)),
            word @ ("update" | "delete")
                if everywhere
                    || (self.skills.source().all_bots(bot_id).is_some()
                        && self.all_bots().holds(bot_id, &name)) =>
            {
                Some((Action::of(word)?, name))
            }
            _ => None,
        }
    }

    /// `stage` of the all-bots host. `None` leaves the call to the bot's own skills.
    pub(super) fn stage_all_bots(&self, turn: &Turn, body: &Map<String, Value>) -> Option<Reply> {
        let (action, name) = self.claimed(&turn.from.id, body)?;
        Some(
            self.stage_claimed(turn, body, action, &name)
                .unwrap_or_else(|refused| refused),
        )
    }

    fn stage_claimed(
        &self,
        turn: &Turn,
        body: &Map<String, Value>,
        action: Action,
        name: &str,
    ) -> Result<Reply, Reply> {
        let Some(bots) = self.skills.source().all_bots(&turn.from.id) else {
            return Err(failed(422, SHARED_WITHOUT_TEAM));
        };
        if body.get("action") == Some(&json!("import")) {
            return Err(failed(
                501,
                "importing a skill from GitHub, skills.sh or an MCP server is not ported to the Rust backend, so this call was not answered",
            ));
        }
        if !(turn.active)() {
            return Err(failed(401, "This turn has ended."));
        }
        let direct = self.level(&turn.from.id, turn.thread_id);
        self.persistence(turn, direct.is_none())?;
        let unprocessable = |error: String| failed(422, error);
        let store = self.all_bots();
        let current = store.shared_copy(name);
        let (record, shown) = if action == Action::Delete {
            let Some(current) = current else {
                return Err(unprocessable(format!(
                    "no skill named \"{name}\" is on all your bots; copy the exact name from skills_list"
                )));
            };
            let record = Record {
                action,
                name: name.to_owned(),
                digest: current.digest(),
                copy: None,
                previous: None,
                switches: Vec::new(),
            };
            let shown = Shown {
                gist: String::new(),
                preview: current.skill_md,
                source: current.source,
                warnings: Vec::new(),
            };
            (record, shown)
        } else {
            let update = action == Action::Update;
            let change = proposed(body, update, name, current.as_ref()).map_err(unprocessable)?;
            let current = store.shared_copy(&change.name);
            if !update && current.is_some() {
                return Err(unprocessable(format!(
                    "\"{}\" is already on all your bots; change it with action \"patch\" or \"update\" instead",
                    change.name
                )));
            }
            if update && current.is_none() {
                return Err(unprocessable(format!(
                    "no skill named \"{name}\" is on all your bots; to put one on all of them, call create with all_bots and its full SKILL.md"
                )));
            }
            let shown = Shown {
                gist: change.gist,
                preview: change.copy.skill_md.clone(),
                source: change.copy.source.clone(),
                warnings: change.warnings,
            };
            let record = Record {
                action,
                name: change.name,
                digest: current.as_ref().map(SkillCopy::digest).unwrap_or_default(),
                copy: Some(change.copy),
                previous: None,
                switches: Vec::new(),
            };
            (record, shown)
        };
        let answer = |state: &str, summary: String| {
            (
                201,
                json!({
                    "state": state, "name": record.name, "action": action.word(), "allBots": true,
                    "warnings": shown.warnings, "summary": summary,
                }),
            )
        };
        if let Some(direct) = direct {
            return match self.apply_with_receipt(
                turn.from,
                turn.thread_id,
                &record,
                &shown,
                direct,
                &bots,
            ) {
                Err(error) => Ok((422, json!({ "state": "failed", "error": error }))),
                Ok((done, kept, failed)) => {
                    let kept = if kept.is_empty() {
                        String::new()
                    } else {
                        format!(" Kept their own different copy: {}.", kept.join(", "))
                    };
                    let failed = if failed.is_empty() {
                        String::new()
                    } else {
                        format!(
                            " Not yet on: {}; it is tried again when each is next used.",
                            failed.join(", ")
                        )
                    };
                    Ok(answer("applied", format!("{done}.{kept}{failed}")))
                }
            };
        }
        let request_id = uuid::Uuid::new_v4().to_string();
        store
            .write_record(&request_id, &record)
            .map_err(|error| failed(500, error))?;
        let summary = self
            .all_bots_card(
                turn.from,
                turn.thread_id,
                &request_id,
                &record,
                &shown,
                false,
            )
            .map_err(|error| {
                store.drop_record(&request_id);
                failed(500, error)
            })?;
        self.decide(json!({
            "threadId": turn.thread_id, "requestId": request_id, "botId": turn.from.id,
            "botName": turn.from.name, "tool": "stage_skill", "summary": summary,
            "decision": "card-shown", "source": "skill",
        }));
        Ok(answer("pending", summary))
    }

    /// `appendCard`: the card that waits on the person, or the receipt of a change that applied.
    fn all_bots_card(
        &self,
        bot: &SkillBot,
        thread_id: &str,
        request_id: &str,
        record: &Record,
        shown: &Shown,
        applied: bool,
    ) -> Result<String, String> {
        let language = self.cards.language(thread_id);
        let say = |key: &str| self.cards.line(language.as_deref(), key, &record.name);
        let action = record.action;
        let preview = redact(&shown.preview);
        let mut payload = json!({
            "version": 1, "requestId": request_id, "botId": bot.id, "threadId": thread_id,
            "stagedId": format!("all-bots-{request_id}"), "action": action.word(),
            "name": record.name, "gist": shown.gist, "source": shown.source, "preview": preview,
            "sha256": sha256_hex(preview.as_bytes()), "warnings": shown.warnings,
            "createdAt": jiff::Timestamp::now().as_millisecond(), "allBots": true,
        });
        if let Some(previous) = record.previous.as_ref().filter(|_| applied) {
            payload["previous"] =
                json!({ "preview": previous.skill_md, "source": previous.source });
        }
        let body = say(if action == Action::Delete {
            "server.allBotsSkill.deleteBody"
        } else {
            "server.allBotsSkill.body"
        });
        let subtitle = if shown.gist.is_empty() {
            body
        } else {
            format!("{}\n\n{body}", shown.gist)
        };
        let title = say(&action.line(if applied { "done" } else { "title" }));
        let mut card = json!({ "title": title, "subtitle": subtitle, "options": [] });
        if applied {
            card["answered"] = json!("allow");
            card["autoApplied"] = json!(true);
        } else {
            card["options"] = json!([action.option(), "Deny"]);
        }
        card["requestId"] = json!(request_id);
        card["tool"] = json!("stage_skill");
        card["skillRequest"] = payload;
        self.cards.append(
            thread_id,
            json!({ "role": "bot", "kind": "options", "from": Self::from_json(bot), "card": card }),
        )?;
        Ok(title)
    }

    /// `applyWithReceipt`: the line that says what was done, and the names of the bots that kept or miss it.
    fn apply_with_receipt(
        &self,
        bot: &SkillBot,
        thread_id: &str,
        record: &Record,
        shown: &Shown,
        direct: &str,
        bots: &[ReachedBot],
    ) -> Result<(String, Vec<String>, Vec<String>), String> {
        let store = self.all_bots();
        let (applied, fanned) = store.apply(record, bots)?;
        let request_id = uuid::Uuid::new_v4().to_string();
        store.write_record(&request_id, &applied)?;
        let done = self.all_bots_card(bot, thread_id, &request_id, &applied, shown, true)?;
        self.decide(json!({
            "threadId": thread_id, "requestId": request_id, "botId": bot.id, "botName": bot.name,
            "tool": "stage_skill", "summary": done, "decision": "auto-approved", "source": direct,
        }));
        self.cards.note_skill_change(&bot.id, thread_id);
        Ok((
            done,
            names_of(&fanned.kept, bots),
            names_of(&fanned.failed, bots),
        ))
    }

    /// The Skills page's "Use on all bots" (`fromSkillsPage`), with its receipt in the bot's main conversation.
    pub fn put_on_all_bots(&self, bot: &SkillBot, name: &str) -> Reply {
        let Some(bots) = self.skills.source().all_bots(&bot.id) else {
            return failed(409, SHARED_WITHOUT_TEAM);
        };
        let store = self.all_bots();
        let Some(own) = store
            .list(&bot.id)
            .into_iter()
            .find(|skill| skill["name"] == name)
        else {
            return failed(
                404,
                format!("This bot has no skill of its own named \"{name}\"."),
            );
        };
        if own["enabled"] != true {
            return failed(
                409,
                format!("Turn \"{name}\" on for this bot first, after reading it."),
            );
        }
        let Some(copy) = store.own_copy(&bot.id, name) else {
            return failed(
                409,
                format!("\"{name}\" changed outside OpenMausBot; remove it and add it again."),
            );
        };
        let existing = store.shared_copy(name);
        if existing
            .as_ref()
            .is_some_and(|existing| existing.digest() != copy.digest())
        {
            return failed(
                409,
                format!(
                    "A different \"{name}\" is already on all your bots. Remove this bot's own copy to use that one, or remove that one from all your bots first."
                ),
            );
        }
        let put = if existing.is_some() {
            store.put(name, &copy, &bots).map(|fanned| {
                (
                    names_of(&fanned.kept, &bots),
                    names_of(&fanned.failed, &bots),
                )
            })
        } else {
            let shown = Shown {
                gist: own["description"].as_str().unwrap_or_default().to_owned(),
                preview: copy.skill_md.clone(),
                source: copy.source.clone(),
                warnings: own["warnings"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|warning| warning.as_str().map(str::to_owned))
                    .collect(),
            };
            let record = Record {
                action: Action::Create,
                name: name.to_owned(),
                digest: String::new(),
                copy: Some(copy),
                previous: None,
                switches: Vec::new(),
            };
            self.apply_with_receipt(bot, &bot.thread_id, &record, &shown, "self", &bots)
                .map(|(_, kept, failed)| (kept, failed))
        };
        match put {
            Ok((kept, failed)) => (200, json!({ "name": name, "kept": kept, "failed": failed })),
            Err(error) => failed(409, error),
        }
    }

    /// Remove on the Skills page: the skill goes from every bot.
    pub fn take_off_all_bots(&self, bot: &SkillBot, name: &str) -> Reply {
        let bots = self.skills.source().all_bots(&bot.id);
        if bots.is_none() || !self.all_bots().holds(&bot.id, name) {
            return failed(
                404,
                format!("no skill named \"{name}\" is on all your bots"),
            );
        }
        match self.all_bots().remove(name, &bots.unwrap_or_default()) {
            Ok(_) => (200, json!({ "ok": true })),
            Err(error) => failed(409, error),
        }
    }

    /// `resolve`: the person's answer on a card for all of their bots.
    pub fn resolve_all_bots(&self, answer: &SwitchAnswer, message_id: &str, card: &Value) -> Reply {
        let request = &card["skillRequest"];
        let set = |key: &str| {
            !matches!(card.get(key), None | Some(Value::Null | Value::Bool(false)))
                && card[key] != ""
        };
        if set("answered") || set("dismissed") {
            let outcome = if card["answered"] == "allow" {
                "allowed-once"
            } else {
                "rejected"
            };
            return (200, json!({ "outcome": outcome, "alreadySettled": true }));
        }
        let decided = |decision: &str| {
            let mut row = json!({
                "threadId": answer.thread_id, "requestId": answer.request_id, "botId": answer.bot_id,
                "tool": card["tool"], "summary": card["subtitle"], "decision": decision, "source": "user",
            });
            if let Some(name) = &answer.bot_name {
                row["botName"] = json!(name);
            }
            self.decide(row);
        };
        let patch = |fields: &[(&str, Value)], keep_held: bool| {
            let mut next = card.clone();
            if let Some(next) = next.as_object_mut() {
                if !keep_held {
                    next.shift_remove("held");
                }
                for (key, value) in fields {
                    next.insert((*key).to_owned(), value.clone());
                }
            }
            self.cards.patch_card(answer.thread_id, message_id, next)
        };
        let store = self.all_bots();
        let request_id = request["requestId"].as_str().unwrap_or_default();
        if answer.behavior != "allow" {
            patch(
                &[("answered", json!("deny")), ("dismissed", json!(true))],
                false,
            );
            store.drop_record(request_id);
            decided("user-denied");
            return (200, json!({ "outcome": "rejected" }));
        }
        if request["sha256"].as_str().is_none_or(str::is_empty)
            || answer.reviewed_sha256.as_deref() != request["sha256"].as_str()
        {
            return failed(
                409,
                "reviewedSha256 must match the skill shown on the approval card",
            );
        }
        let applied = store
            .read_record(request_id)
            .filter(|record| request["name"] == record.name.as_str())
            .ok_or_else(|| NO_LONGER_MATCHES.to_owned())
            .and_then(|record| {
                let bots = self
                    .skills
                    .source()
                    .all_bots(answer.bot_id)
                    .ok_or(SHARED_WITHOUT_TEAM)?;
                store.apply(&record, &bots)
            })
            .and_then(|(record, _)| {
                store.write_record(request_id, &record)?;
                Ok(record)
            });
        let record = match applied {
            Ok(record) => record,
            Err(error) => {
                patch(&[("held", json!(error))], true);
                return failed(422, error);
            }
        };
        let language = self.cards.language(answer.thread_id);
        let done = self.cards.line(
            language.as_deref(),
            &record.action.line("done"),
            &record.name,
        );
        patch(
            &[("answered", json!("allow")), ("title", json!(done))],
            false,
        );
        self.cards
            .note_skill_change(answer.bot_id, answer.thread_id);
        decided("user-approved");
        (200, json!({ "outcome": "allowed-once" }))
    }

    /// `undo`: things as they were before the change, while nothing has changed the skill since.
    pub(super) fn undo_all_bots(
        &self,
        bot_id: &str,
        thread_id: &str,
        message_id: &str,
        card: &Value,
    ) -> Reply {
        let store = self.all_bots();
        let request_id = card["skillRequest"]["requestId"]
            .as_str()
            .unwrap_or_default();
        let (Some(record), Some(bots)) = (
            store.read_record(request_id),
            self.skills.source().all_bots(bot_id),
        ) else {
            return failed(409, "This change can't be undone here.");
        };
        let name = &record.name;
        let stale = || (409, json!({ "error": UNDO_STALE, "stale": true }));
        let current = store.shared_copy(name);
        let undone = if record.action == Action::Delete {
            let Some(previous) = record.previous.as_ref().filter(|_| current.is_none()) else {
                return stale();
            };
            store.put(name, previous, &bots).map(|fanned| {
                let mut missed = fanned.failed;
                for bot in store.restore_switches(name, &record.switches) {
                    if !missed.contains(&bot) {
                        missed.push(bot);
                    }
                }
                missed
            })
        } else {
            if current.is_none_or(|current| current.digest() != record.digest) {
                return stale();
            }
            match &record.previous {
                Some(previous) => store.put(name, previous, &bots).map(|fanned| fanned.failed),
                None => store
                    .remove(name, &bots)
                    .map(|removed| removed.fanned.failed),
            }
        };
        let missed = match undone {
            Ok(missed) => missed,
            Err(error) => return failed(409, error),
        };
        store.drop_record(request_id);
        let mut next = card.clone();
        next["undone"] = json!(true);
        self.cards.patch_card(thread_id, message_id, next);
        self.cards.note_skill_change(bot_id, thread_id);
        if !missed.is_empty() {
            return failed(
                409,
                format!(
                    "Undone, except on {}: open their Skills to check \"{name}\".",
                    names_of(&missed, &bots).join(", ")
                ),
            );
        }
        (200, json!({ "state": "undone" }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(name: &str, body: &str) -> String {
        format!("---\nname: {name}\ndescription: Does {name}. Use when asked.\n---\n\n{body}\n")
    }

    fn copy(body: &str) -> SkillCopy {
        SkillCopy {
            skill_md: text("tidy", body),
            files: Vec::new(),
            source: "learned:conversation".into(),
        }
    }

    fn bots() -> Vec<ReachedBot> {
        ["a", "b"]
            .map(|id| ReachedBot {
                id: id.into(),
                name: id.to_uppercase(),
            })
            .to_vec()
    }

    fn own(bot: &str, store: &OwnSkills, body: &str) {
        folder::install(
            store,
            bot,
            "Local folder",
            &[FolderFile {
                path: "SKILL.md".into(),
                content: text("tidy", body).into_bytes(),
                executable: false,
            }],
        )
        .unwrap();
    }

    #[test]
    fn a_skill_reaches_every_bot_and_leaves_each_ones_own_copy_and_switch_alone() {
        let dir = tempfile::tempdir().unwrap();
        let store = OwnSkills::new(dir.path().to_owned());
        let all = AllBots::new(&store);
        own("b", &store, "Its own way.");
        let fanned = all.put("tidy", &copy("One."), &bots()).unwrap();
        assert_eq!((fanned.kept, fanned.failed), (vec!["b".to_owned()], vec![]));
        assert_eq!(all.list("a")[0]["allBots"], true);
        assert_eq!(all.list("a")[0]["enabled"], true);
        assert!(!all.holds("b", "tidy"));

        store.set_enabled("a", "tidy", false).unwrap();
        all.put("tidy", &copy("Two."), &bots()).unwrap();
        assert!(store.read_file("a", "tidy").unwrap().contains("Two."));
        assert_eq!(all.list("a")[0]["enabled"], false);
        assert!(
            store
                .read_file("b", "tidy")
                .unwrap()
                .contains("Its own way.")
        );

        let removed = all.remove("tidy", &bots()).unwrap();
        assert_eq!(removed.switches, [("a".to_owned(), false)]);
        assert!(all.list("a").is_empty());
        assert_eq!(all.list("b").len(), 1);
    }

    #[test]
    fn an_identical_copy_is_adopted_and_given_back() {
        let dir = tempfile::tempdir().unwrap();
        let store = OwnSkills::new(dir.path().to_owned());
        let all = AllBots::new(&store);
        own("a", &store, "One.");
        all.put("tidy", &copy("One."), &bots()).unwrap();
        assert!(all.holds("a", "tidy"));
        all.remove("tidy", &bots()).unwrap();
        assert!(!all.holds("a", "tidy"));
        assert!(store.read_file("a", "tidy").is_some());
        assert!(store.read_file("b", "tidy").is_none());
    }

    #[test]
    fn a_record_that_cannot_be_read_takes_nothing_from_a_bot() {
        let dir = tempfile::tempdir().unwrap();
        let store = OwnSkills::new(dir.path().to_owned());
        let all = AllBots::new(&store);
        all.put("tidy", &copy("One."), &bots()).unwrap();
        std::fs::write(all.root().join("index.json"), "{").unwrap();
        all.sync("a");
        assert!(store.read_file("a", "tidy").is_some());
    }

    #[test]
    fn an_approval_applies_only_the_recorded_files() {
        let dir = tempfile::tempdir().unwrap();
        let store = OwnSkills::new(dir.path().to_owned());
        let all = AllBots::new(&store);
        let mut change = copy("One.");
        change.files = vec![("references/a.md".into(), vec![0xff, 0x00])];
        let record = Record {
            action: Action::Create,
            name: "tidy".into(),
            digest: String::new(),
            copy: Some(change.clone()),
            previous: None,
            switches: Vec::new(),
        };
        all.write_record("r-1", &record).unwrap();
        let read = all.read_record("r-1").unwrap();
        assert_eq!(read.copy.unwrap().digest(), change.digest());
        assert!(all.record_path("../x").is_none());
        let mut other = record.to_value();
        other["scope"] = json!("person-0");
        assert!(Record::parse(&other).is_none());
        let update = Record {
            action: Action::Update,
            digest: "stale".into(),
            ..record
        };
        assert!(all.apply(&update, &bots()).is_err());
    }
}
