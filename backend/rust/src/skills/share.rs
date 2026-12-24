//! A learned skill shared with the bot's team through the library (`skill-share.ts` of pinned Node). Invariants: a share
//! never changes the skills index of a conversation that started before it (the provider's cached prefix survives; the
//! conversation gets a one-time note instead), and a skill reaches only teammates that no more people can see than could
//! see where it was learned.

use std::fs;
use std::path::PathBuf;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use super::files::sha256_hex;
use super::learned::{STAGED_SKILL_FILE_MAX_BYTES, prepared_learned};
use super::library::{Install, Library, pretty, write_private};
use super::migration::{archive_skill_directory, read_pending};
use super::own::{LEARN_SOURCE_PREFIX, OwnSkills};
use crate::template_privacy::redact_credentials;

const WIDER_AUDIENCE: &str = "more people can see it than could see where the skill was learned";
const MAX_VISIBILITY_PEOPLE: usize = 500;
pub const SHARED_REVISION_CHARS: usize = 12;

/// A bot as a share sees it. `visibility` absent: everyone may see the bot.
#[derive(Clone, Default)]
pub struct ShareBot {
    pub id: String,
    pub name: String,
    pub section: Option<String>,
    pub assigned_skills: Option<Vec<String>>,
    pub visibility: Option<Value>,
}

enum Visibility {
    Everyone,
    Admins,
    People(Vec<String>),
}

/// `storedVisibility`: what cannot be read is admins only.
fn stored_visibility(value: Option<&Value>) -> Visibility {
    static ENTRY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"\A(?:[^\s@,;<>"]+@[^\s@,;<>"]+\.[^\s@,;<>"]+|@[^\s@,;<>"]+\.[^\s@,;<>"]+)\z"#)
            .expect("visibility entry")
    });
    match value {
        None | Some(Value::Null) => return Visibility::Everyone,
        Some(Value::String(text)) if text == "everyone" => return Visibility::Everyone,
        Some(Value::String(text)) if text == "admins" => return Visibility::Admins,
        _ => {}
    }
    let Some(object) = value
        .and_then(Value::as_object)
        .filter(|object| object.len() == 1)
    else {
        return Visibility::Admins;
    };
    let Some(raw) = object
        .get("people")
        .and_then(Value::as_array)
        .filter(|people| people.len() <= MAX_VISIBILITY_PEOPLE)
    else {
        return Visibility::Admins;
    };
    let mut people: Vec<String> = Vec::new();
    for entry in raw {
        let Some(entry) = entry
            .as_str()
            .filter(|entry| entry.encode_utf16().count() <= 320)
        else {
            return Visibility::Admins;
        };
        let entry = crate::js_data::trim(entry).to_lowercase();
        if entry.is_empty() {
            continue;
        }
        if !ENTRY.is_match(&entry) {
            return Visibility::Admins;
        }
        if !people.contains(&entry) {
            people.push(entry);
        }
    }
    if people.is_empty() {
        Visibility::Admins
    } else {
        Visibility::People(people)
    }
}

fn entry_matches(entry: &str, email: &str) -> bool {
    if entry.starts_with('@') {
        email.ends_with(entry) && email.len() > entry.len()
    } else {
        entry == email
    }
}

/// `audienceWithin`: everyone who may see `inner` may also see `outer`.
pub fn audience_within(inner: Option<&Value>, outer: Option<&Value>) -> bool {
    match (stored_visibility(inner), stored_visibility(outer)) {
        (_, Visibility::Everyone) | (Visibility::Admins, _) => true,
        (Visibility::Everyone, _) | (_, Visibility::Admins) => false,
        (Visibility::People(small), Visibility::People(large)) => small.iter().all(|entry| {
            large.contains(entry)
                || (!entry.starts_with('@')
                    && large
                        .iter()
                        .any(|other| other.starts_with('@') && entry_matches(other, entry)))
        }),
    }
}

fn section_key(section: Option<&str>) -> &str {
    section.map(crate::js_data::trim).unwrap_or_default()
}

/// `teammatesOf`: unsectioned bots form one team.
pub fn teammates_of<'a>(author: &ShareBot, bots: &'a [ShareBot]) -> Vec<&'a ShareBot> {
    let team = section_key(author.section.as_deref());
    bots.iter()
        .filter(|bot| bot.id != author.id && section_key(bot.section.as_deref()) == team)
        .collect()
}

fn sorted_unique(names: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for name in names {
        if !out.contains(&name) {
            out.push(name);
        }
    }
    out.sort_by_key(|name| name.encode_utf16().collect::<Vec<_>>());
    out
}

fn read_record(path: &std::path::Path) -> Map<String, Value> {
    let Some(value) = fs::read(path)
        .ok()
        .and_then(|bytes| crate::json_input::from_slice::<Value>(&bytes).ok())
    else {
        return Map::new();
    };
    value
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, value)| value.is_object())
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

fn write_record(path: &std::path::Path, value: &Map<String, Value>) -> Result<(), String> {
    write_private(path, &pretty(&Value::Object(value.clone()))).map_err(|error| error.to_string())
}

fn assignments_path(library: &Library) -> PathBuf {
    library.root().join("shared-assignments.json")
}

fn notes_path(library: &Library) -> PathBuf {
    library.root().join("share-notes.json")
}

/// `sharedAssignmentTimes`: when each skill was shared to this bot.
pub fn shared_assignment_times(library: &Library, bot_id: &str) -> Vec<(String, f64)> {
    read_record(&assignments_path(library))
        .get(bot_id)
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(name, at)| {
            at.as_f64()
                .filter(|at| at.is_finite())
                .map(|at| (name.clone(), at))
        })
        .collect()
}

fn record_shared_assignments(library: &Library, changes: &[(String, String, Option<i64>)]) {
    if changes.is_empty() {
        return;
    }
    let mut all = read_record(&assignments_path(library));
    for (bot_id, name, at) in changes {
        let mut entry = all
            .get(bot_id)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        match at {
            None => {
                entry.shift_remove(name);
            }
            Some(at) => {
                entry.insert(name.clone(), json!(at));
            }
        }
        if entry.is_empty() {
            all.shift_remove(bot_id);
        } else {
            all.insert(bot_id.clone(), Value::Object(entry));
        }
    }
    let _ = write_record(&assignments_path(library), &all);
}

fn withheld(library: &Library, bot_id: &str, started_at: Option<f64>) -> Vec<String> {
    let Some(started_at) = started_at else {
        return Vec::new();
    };
    shared_assignment_times(library, bot_id)
        .into_iter()
        .filter(|(_, at)| started_at < *at)
        .map(|(name, _)| name)
        .collect()
}

/// `conversationAssignedSkills`: a conversation that started before a share keeps the skills it had.
pub fn conversation_assigned_skills(
    library: &Library,
    bot_id: &str,
    assigned: Option<&[String]>,
    started_at: Option<f64>,
) -> Option<Vec<String>> {
    let assigned = assigned?;
    if assigned.is_empty() {
        return Some(Vec::new());
    }
    let withheld = withheld(library, bot_id, started_at);
    Some(
        assigned
            .iter()
            .filter(|name| !withheld.contains(name))
            .cloned()
            .collect(),
    )
}

fn noted_names(library: &Library, bot_id: &str, thread_id: &str) -> Vec<String> {
    read_record(&notes_path(library))
        .get(bot_id)
        .and_then(|entry| entry.get(thread_id))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

/// The one-time note of the team skills a conversation that started before their share has not seen yet.
pub struct ShareNote {
    pub text: String,
    fresh: Vec<String>,
}

impl ShareNote {
    /// Call only after the provider accepted the turn, so a failed dispatch repeats the note.
    pub fn commit(&self, library: &Library, bot_id: &str, thread_id: &str) {
        if self.fresh.is_empty() {
            return;
        }
        let mut latest = read_record(&notes_path(library));
        let names = sorted_unique(
            noted_names(library, bot_id, thread_id)
                .into_iter()
                .chain(self.fresh.iter().cloned()),
        );
        let mut entry = latest
            .get(bot_id)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        entry.insert(thread_id.to_owned(), json!(names));
        latest.insert(bot_id.to_owned(), Value::Object(entry));
        let _ = write_record(&notes_path(library), &latest);
    }
}

/// `prepareShareNote`.
pub fn prepare_share_note(
    library: &Library,
    bot_id: &str,
    thread_id: &str,
    assigned: Option<&[String]>,
    started_at: Option<f64>,
    private_names: &[String],
) -> ShareNote {
    let none = ShareNote {
        text: String::new(),
        fresh: Vec::new(),
    };
    let Some(assigned) = assigned.filter(|assigned| !assigned.is_empty()) else {
        return none;
    };
    let withheld = withheld(library, bot_id, started_at);
    if withheld.is_empty() {
        return none;
    }
    let noted = noted_names(library, bot_id, thread_id);
    let fresh: Vec<Value> = library
        .list()
        .into_iter()
        .filter(|skill| {
            let name = skill["name"].as_str().unwrap_or_default().to_owned();
            skill["enabled"] == true
                && withheld.contains(&name)
                && assigned.contains(&name)
                && !noted.contains(&name)
                && !private_names.contains(&name)
        })
        .collect();
    if fresh.is_empty() {
        return none;
    }
    let lines: Vec<String> = fresh
        .iter()
        .map(|skill| {
            let name = skill["name"].as_str().unwrap_or_default();
            let path = library.skill_dir(name).join("SKILL.md");
            format!(
                "New team skill available: {name} — {} Read {} with your file tools before a task it covers.",
                skill["description"].as_str().unwrap_or_default(),
                Value::String(path.to_string_lossy().into_owned())
            )
        })
        .collect();
    ShareNote {
        text: format!("\n\n{}", lines.join("\n")),
        fresh: fresh
            .iter()
            .map(|skill| skill["name"].as_str().unwrap_or_default().to_owned())
            .collect(),
    }
}

/// `prepareLearnedSkillMd`: the checks a staged write applies, for a library write that is never staged.
pub fn prepare_learned_skill_md(
    content: &str,
) -> Result<(String, String, String, String, Vec<String>), String> {
    let redacted = redact_credentials(content, &[]);
    if redacted.len() > STAGED_SKILL_FILE_MAX_BYTES {
        return Err(format!(
            "learned SKILL.md files must be at most {}KB",
            STAGED_SKILL_FILE_MAX_BYTES / 1024
        ));
    }
    let prepared = prepared_learned(&[("SKILL.md".to_owned(), redacted)])?;
    let text = prepared
        .files
        .first()
        .map(|(_, content)| content.clone())
        .unwrap_or_default();
    let sha256 = sha256_hex(text.as_bytes());
    Ok((
        text,
        prepared.name,
        prepared.description,
        sha256,
        prepared.warnings,
    ))
}

pub type PatchAssigned<'a> = super::migration::SaveAssigned<'a>;

struct Team {
    assigned: Vec<Value>,
    skipped: Vec<Value>,
}

struct TeamArgs<'a> {
    author: &'a ShareBot,
    bots: &'a [ShareBot],
    name: &'a str,
    patch: PatchAssigned<'a>,
    at: i64,
    assign_author: bool,
    audience: Option<&'a Value>,
}

fn assign_team(own: &OwnSkills, library: &Library, args: TeamArgs) -> Team {
    let TeamArgs {
        author,
        bots,
        name,
        patch,
        at,
        assign_author,
        audience,
    } = args;
    let mut team = Team {
        assigned: Vec::new(),
        skipped: Vec::new(),
    };
    let mut recorded = Vec::new();
    let has = |bot: &ShareBot| {
        bot.assigned_skills
            .as_ref()
            .is_some_and(|names| names.iter().any(|one| one == name))
    };
    if assign_author && !has(author) {
        patch(
            &author.id,
            &sorted_unique(
                author
                    .assigned_skills
                    .clone()
                    .unwrap_or_default()
                    .into_iter()
                    .chain([name.to_owned()]),
            ),
        );
        team.assigned
            .push(json!({ "botId": author.id, "name": author.name }));
    }
    for mate in teammates_of(author, bots) {
        if own.list(&mate.id).iter().any(|skill| skill["name"] == name) {
            team.skipped.push(json!({ "botId": mate.id, "name": mate.name, "reason": format!("has its own skill named \"{name}\"") }));
            continue;
        }
        if has(mate) {
            continue;
        }
        if !audience_within(mate.visibility.as_ref(), audience) {
            team.skipped
                .push(json!({ "botId": mate.id, "name": mate.name, "reason": WIDER_AUDIENCE }));
            continue;
        }
        patch(
            &mate.id,
            &sorted_unique(
                mate.assigned_skills
                    .clone()
                    .unwrap_or_default()
                    .into_iter()
                    .chain([name.to_owned()]),
            ),
        );
        team.assigned
            .push(json!({ "botId": mate.id, "name": mate.name }));
        recorded.push((mate.id.clone(), name.to_owned(), Some(at)));
    }
    record_shared_assignments(library, &recorded);
    team
}

/// Why a share was refused; `stale` when the receipt's version is no longer the skill's.
#[derive(Debug, PartialEq)]
pub struct Refused {
    pub error: String,
    pub stale: bool,
}

fn refused(error: impl Into<String>) -> Refused {
    Refused {
        error: error.into(),
        stale: false,
    }
}

fn write_pending_map(library: &Library, pending: &[(String, Vec<String>)]) -> Result<(), String> {
    let mut out = Map::new();
    for (bot, names) in pending {
        out.insert(bot.clone(), json!(names));
    }
    write_private(
        &library.root().join("pending-assignments.json"),
        &pretty(&Value::Object(out)),
    )
    .map_err(|error| error.to_string())
}

fn pending_ordered(library: &Library) -> Vec<(String, Vec<String>)> {
    let read = read_pending(library);
    let order: Vec<String> = fs::read(library.root().join("pending-assignments.json"))
        .ok()
        .and_then(|bytes| crate::json_input::from_slice::<Value>(&bytes).ok())
        .and_then(|value| {
            value
                .as_object()
                .map(|object| object.keys().cloned().collect())
        })
        .unwrap_or_default();
    order
        .into_iter()
        .filter_map(|bot| read.get(&bot).cloned().map(|names| (bot, names)))
        .collect()
}

/// What `shareLearnedSkill` asks for.
pub struct Share<'a> {
    pub author: &'a ShareBot,
    pub bots: &'a [ShareBot],
    pub name: &'a str,
    pub patch: PatchAssigned<'a>,
    /// The SKILL.md sha256 the receipt applied; any other version is stale.
    pub expect_sha256: Option<&'a str>,
    /// Who could see where it was learned; the author's audience if None.
    pub audience: Option<Option<&'a Value>>,
    pub now: i64,
}

/// `shareLearnedSkill`: every refusal leaves the skill where it was.
pub fn share_learned_skill(
    own: &OwnSkills,
    library: &Library,
    args: Share,
) -> Result<Value, Refused> {
    let Share { author, name, .. } = args;
    let audience = args.audience.unwrap_or(author.visibility.as_ref());
    let changed = || Refused {
        error: format!("\"{name}\" changed since this receipt — share it from its latest receipt"),
        stale: true,
    };
    let manifest = own.manifest(&author.id);
    let copy = manifest.get(name).and_then(Value::as_object).cloned();
    let outcome;
    if let Some(entry) = &copy {
        let sha256 = entry
            .get("sha256")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if args.expect_sha256.is_some_and(|expect| expect != sha256) {
            return Err(changed());
        }
        let source = entry
            .get("source")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if !source.starts_with(LEARN_SOURCE_PREFIX) {
            return Err(refused(format!(
                "\"{name}\" was imported, not learned — only learned skills are shared"
            )));
        }
        let Some(directory) = own
            .directory(&author.id, name, entry)
            .filter(|_| own.intact(&author.id, name, entry))
        else {
            return Err(refused(
                "the stored SKILL.md is missing or changed after review",
            ));
        };
        if entry.get("enabled") != Some(&Value::Bool(true)) {
            return Err(refused(format!("\"{name}\" is switched off")));
        }
        let instructions = (|| {
            let names = fs::read_dir(&directory).ok()?;
            let mut extra = false;
            for one in names {
                extra |= one.ok()?.file_name() != "SKILL.md";
            }
            Some((
                extra,
                String::from_utf8_lossy(&fs::read(directory.join("SKILL.md")).ok()?).into_owned(),
            ))
        })();
        let instructions = match instructions {
            Some((true, _)) => {
                return Err(refused(
                    "the skill has supporting files — the library stores SKILL.md only",
                ));
            }
            Some((false, text)) => text,
            None => return Err(refused("could not read the stored SKILL.md")),
        };
        if sha256_hex(instructions.as_bytes()) != sha256 {
            return Err(refused("the stored SKILL.md changed after review"));
        }
        let existing = library.index().get(name).cloned();
        if existing
            .as_ref()
            .is_some_and(|existing| existing["sha256"] != sha256.as_str())
        {
            return Err(refused(format!(
                "the library already has a different skill named \"{name}\""
            )));
        }
        if existing
            .as_ref()
            .is_some_and(|existing| existing["reviewState"] != "approved")
        {
            return Err(refused(format!("the library's \"{name}\" is switched off")));
        }
        if existing.is_none() {
            library
                .install(Install {
                    name: name.to_owned(),
                    description: entry
                        .get("description")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    instructions,
                    source: source.clone(),
                    approved: true,
                    ..Install::default()
                })
                .map_err(refused)?;
        }
        outcome = if existing.is_some() {
            "deduplicated"
        } else {
            "installed"
        };
        let moved = (|| -> Result<(), String> {
            let mut pending = pending_ordered(library);
            let mut names = pending
                .iter()
                .find(|(bot, _)| *bot == author.id)
                .map(|(_, names)| names.clone())
                .unwrap_or_default();
            names.push(name.to_owned());
            let names = sorted_unique(names);
            match pending.iter_mut().find(|(bot, _)| *bot == author.id) {
                Some((_, slot)) => *slot = names,
                None => pending.push((author.id.clone(), names)),
            }
            write_pending_map(library, &pending)?;
            archive_skill_directory(
                &directory,
                &library.root().join("archive").join(&author.id).join(name),
                &sha256,
            )
        })();
        if let Err(error) = moved {
            return Err(refused(format!(
                "could not move the private copy into the library: {error}"
            )));
        }
        let mut manifest = own.manifest(&author.id);
        if manifest
            .get(name)
            .is_some_and(|entry| entry["sha256"] == sha256.as_str())
        {
            manifest.shift_remove(name);
            if own.write_manifest(&author.id, &manifest).is_ok() {
                own.sync_links(&author.id);
            }
        }
    } else {
        let index = library.index();
        let Some(entry) = index.get(name).filter(|_| {
            author
                .assigned_skills
                .as_ref()
                .is_some_and(|names| names.iter().any(|one| one == name))
        }) else {
            return Err(refused(format!("no learned skill named \"{name}\"")));
        };
        if args
            .expect_sha256
            .is_some_and(|expect| entry["sha256"] != expect)
        {
            return Err(changed());
        }
        if !entry["source"]
            .as_str()
            .unwrap_or_default()
            .starts_with(LEARN_SOURCE_PREFIX)
        {
            return Err(refused(format!(
                "\"{name}\" was imported, not learned — only learned skills are shared"
            )));
        }
        if entry["reviewState"] != "approved" {
            return Err(refused(format!("the library's \"{name}\" is switched off")));
        }
        outcome = "assigned";
    }
    let sha256 = library
        .index()
        .get(name)
        .and_then(|entry| entry["sha256"].as_str())
        .unwrap_or_default()
        .to_owned();
    let team = assign_team(
        own,
        library,
        TeamArgs {
            author,
            bots: args.bots,
            name,
            patch: args.patch,
            at: args.now,
            assign_author: true,
            audience,
        },
    );
    if copy.is_some() {
        let mut pending = pending_ordered(library);
        if let Some(at) = pending.iter().position(|(bot, _)| *bot == author.id) {
            let rest: Vec<String> = pending[at]
                .1
                .iter()
                .filter(|one| *one != name)
                .cloned()
                .collect();
            if rest.is_empty() {
                pending.remove(at);
            } else {
                pending[at].1 = rest;
            }
        }
        let _ = write_pending_map(library, &pending);
    }
    Ok(
        json!({ "library": outcome, "sha256": sha256, "sharedAt": args.now, "assigned": team.assigned, "skipped": team.skipped }),
    )
}

/// What `updateSharedLearnedSkill` asks for.
pub struct SharedUpdate<'a> {
    pub bot: &'a ShareBot,
    pub bots: &'a [ShareBot],
    pub name: &'a str,
    pub skill_md: &'a str,
    /// The full hash or a revision prefix of the version the writer read.
    pub expect_sha256: &'a str,
    pub patch: PatchAssigned<'a>,
    pub assign_onward: bool,
    pub audience: Option<Option<&'a Value>>,
    pub now: i64,
}

/// `updateSharedLearnedSkill`: applies only while the library holds the version the writer read.
pub fn update_shared_learned_skill(
    own: &OwnSkills,
    library: &Library,
    args: SharedUpdate,
) -> Result<Value, String> {
    let name = args.name;
    let index = library.index();
    let Some(entry) = index.get(name).filter(|_| {
        args.bot
            .assigned_skills
            .as_ref()
            .is_some_and(|names| names.iter().any(|one| one == name))
    }) else {
        return Err(format!("no shared skill named \"{name}\""));
    };
    let source = entry["source"].as_str().unwrap_or_default().to_owned();
    if !source.starts_with(LEARN_SOURCE_PREFIX) {
        return Err(format!(
            "skill \"{name}\" was imported — it cannot be rewritten"
        ));
    }
    if entry["reviewState"] != "approved" {
        return Err(format!("the library's \"{name}\" is switched off"));
    }
    let audience = args.audience.unwrap_or(args.bot.visibility.as_ref());
    let wider: Vec<&str> = args
        .bots
        .iter()
        .filter(|other| {
            other.id != args.bot.id
                && other
                    .assigned_skills
                    .as_ref()
                    .is_some_and(|names| names.iter().any(|one| one == name))
                && !audience_within(other.visibility.as_ref(), audience)
        })
        .map(|other| other.name.as_str())
        .collect();
    if !wider.is_empty() {
        return Err(format!(
            "skill \"{name}\" is also assigned to {}, which more people can see than can see this conversation — it is not updated from here",
            wider.join(", ")
        ));
    }
    let (content, prepared_name, description, sha256, warnings) =
        prepare_learned_skill_md(args.skill_md)?;
    if prepared_name != name {
        return Err(format!("updated SKILL.md name must remain \"{name}\""));
    }
    let Some(previous) = library.read_file(name) else {
        return Err("stored SKILL.md changed after review — restore or remove it before proposing an update".into());
    };
    let read = crate::js_data::trim(args.expect_sha256).to_lowercase();
    let base = entry["sha256"].as_str().unwrap_or_default().to_owned();
    if read.encode_utf16().count() < SHARED_REVISION_CHARS || !base.starts_with(&read) {
        return Err(format!(
            "skill \"{name}\" changed since it was read — read it again first"
        ));
    }
    if sha256 == base {
        return Err(format!(
            "skill \"{name}\" already matches the proposed SKILL.md"
        ));
    }
    if library.update(name, &content, &base, None)?.is_none() {
        return Err(format!(
            "skill \"{name}\" changed since it was read — read it again first"
        ));
    }
    let team = if args.assign_onward {
        assign_team(
            own,
            library,
            TeamArgs {
                author: args.bot,
                bots: args.bots,
                name,
                patch: args.patch,
                at: args.now,
                assign_author: false,
                audience,
            },
        )
    } else {
        Team {
            assigned: Vec::new(),
            skipped: Vec::new(),
        }
    };
    Ok(json!({
        "share": { "library": "updated", "sha256": sha256, "sharedAt": args.now, "assigned": team.assigned, "skipped": team.skipped },
        "previous": { "skillMd": previous, "source": source },
        "content": content, "sha256": sha256, "warnings": warnings, "description": description,
    }))
}

/// What `undoSharedLearnedSkill` asks for: the share record a receipt kept, and for an update what it replaced.
pub struct SharedUndo<'a> {
    pub author_id: &'a str,
    pub name: &'a str,
    /// "create" or "update".
    pub action: &'a str,
    pub share: &'a Value,
    pub previous: Option<&'a Value>,
    pub bots: &'a [ShareBot],
    pub patch: PatchAssigned<'a>,
}

/// `undoSharedLearnedSkill`: only while the library copy is exactly what the share left; Ok(false) when it is not.
pub fn undo_shared_learned_skill(library: &Library, args: SharedUndo) -> Result<bool, String> {
    let SharedUndo {
        author_id,
        name,
        action,
        share,
        previous,
        bots,
        patch,
    } = args;
    let share_sha = share["sha256"].as_str().unwrap_or_default();
    if !library
        .index()
        .get(name)
        .is_some_and(|entry| entry["sha256"] == share_sha)
        || library.read_file(name).is_none()
    {
        return Ok(false);
    }
    let kind = share["library"].as_str().unwrap_or_default();
    let mut unassign: Vec<String> = share["assigned"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|bot| bot["botId"].as_str())
        .map(str::to_owned)
        .collect();
    if kind == "installed" && action == "create" {
        if !library.retire(name, share_sha)? {
            return Ok(false);
        }
    } else if (kind == "installed" && action == "update") || kind == "updated" {
        let Some(previous) = previous else {
            return Err("This change can't be undone here.".into());
        };
        let restored = library.update(
            name,
            previous["skillMd"].as_str().unwrap_or_default(),
            share_sha,
            previous["source"].as_str(),
        )?;
        if restored.is_none() {
            return Ok(false);
        }
        if kind == "installed" {
            unassign.retain(|bot| bot != author_id);
        }
    } else if action == "update" {
        return Err("This change can't be undone here.".into());
    }
    let mut targets: Vec<String> = Vec::new();
    for bot in unassign {
        if !targets.contains(&bot) {
            targets.push(bot);
        }
    }
    for bot in bots {
        let Some(names) = bot
            .assigned_skills
            .as_ref()
            .filter(|names| targets.contains(&bot.id) && names.iter().any(|one| one == name))
        else {
            continue;
        };
        patch(
            &bot.id,
            &names
                .iter()
                .filter(|one| *one != name)
                .cloned()
                .collect::<Vec<_>>(),
        );
    }
    record_shared_assignments(
        library,
        &targets
            .iter()
            .map(|bot| (bot.clone(), name.to_owned(), None))
            .collect::<Vec<_>>(),
    );
    Ok(true)
}

/// `sharedSkillEditable`: a learned library skill this bot has, and no private skill of the same name.
pub fn shared_skill_editable(
    own: &OwnSkills,
    library: &Library,
    bot_id: &str,
    assigned: Option<&[String]>,
    name: &str,
) -> bool {
    if !assigned.is_some_and(|names| names.iter().any(|one| one == name)) {
        return false;
    }
    if own.list(bot_id).iter().any(|skill| skill["name"] == name) {
        return false;
    }
    library.index().get(name).is_some_and(|entry| {
        entry["source"]
            .as_str()
            .unwrap_or_default()
            .starts_with(LEARN_SOURCE_PREFIX)
            && entry["reviewState"] == "approved"
    }) && library.read_file(name).is_some()
}
