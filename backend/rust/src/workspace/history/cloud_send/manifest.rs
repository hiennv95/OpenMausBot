//! `GET /api/cloud-send/manifest`: everything of the person's this server holds that a move carries, with the content hash of
//! each part. Pinned Node: server/cloud-send-manifest.ts, server/routes/cloud-send.ts.

use super::{
    Caller, Reads, answer, attachment, data_root, io_failed, js_truthy, query, roster, unserved,
    valid_id, with_rows,
};
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use omb_backend::cloud_send::chats::{self, Roster};
use omb_backend::cloud_send::manifest::{self, EMPTY, LibraryRow, Options, SkillRow, Sources};
use omb_backend::cloud_send::{copied, files, memory, moves, stores};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::sync::{LazyLock, Mutex};

const PICTURES_KEPT: usize = 1000;

/// A stored picture never changes under its name, as Node assumes: its hash is kept for as long as this server runs.
static PICTURES: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Mutex::default);

fn picture_hash(folder: &Path, url: &str) -> String {
    if let Some(known) = PICTURES.lock().expect("pictures lock").get(url) {
        return known.clone();
    }
    let Some((mut file, _)) =
        manifest::avatar_name(url).and_then(|name| attachment::open_contained(folder, name))
    else {
        return EMPTY.to_owned();
    };
    let mut bytes = Vec::new();
    if file.read_to_end(&mut bytes).is_err() {
        return EMPTY.to_owned();
    }
    let hash = manifest::sha256_24(&bytes);
    let mut kept = PICTURES.lock().expect("pictures lock");
    if kept.len() > PICTURES_KEPT {
        kept.clear();
    }
    kept.insert(url.to_owned(), hash.clone());
    hash
}

type Skills = (HashMap<String, Vec<SkillRow>>, Vec<LibraryRow>);

/// Each candidate's own skills and the library, or `None` where Node would read what this server does not: skills for every
/// bot. Reading a bot's skills kept only in its workspace moves them into its state, switched off, as Node does.
fn skill_rows(dir: &Path, root: &File, candidates: &[&str]) -> Option<Skills> {
    let own = omb_backend::skills::own::OwnSkills::new(dir.to_path_buf());
    if stores::all_bots_skills_held(root) {
        return None;
    }
    let mut rows = HashMap::new();
    for bot in candidates {
        own.manifest_if_readable(bot)?;
        let listed: Vec<SkillRow> = own
            .list(bot)
            .iter()
            .map(|skill| SkillRow {
                name: skill["name"].as_str().unwrap_or_default().to_owned(),
                sha256: skill["sha256"].as_str().unwrap_or_default().to_owned(),
                enabled: skill["enabled"] == true,
            })
            .collect();
        rows.insert((*bot).to_owned(), listed);
    }
    let library = omb_backend::skills::library::Library::new(dir.to_path_buf());
    let held = library.index();
    let mut listed: Vec<LibraryRow> = held
        .iter()
        .filter(|(name, _)| library.read_file(name).is_some())
        .map(|(name, entry)| LibraryRow {
            name: name.clone(),
            sha256: entry["sha256"].as_str().unwrap_or_default().to_owned(),
            state: entry["reviewState"].as_str().unwrap_or_default().to_owned(),
        })
        .collect();
    omb_backend::cloud_send::manifest::js_key_order(&mut listed, |row| &row.name);
    Some((rows, listed))
}

/// The settings a summary reads, as `config.json` holds them. `None` where the file is not one this server reads as Node does.
pub(super) struct Settings {
    profile: Option<Value>,
    language: Option<Value>,
    claude_user_skills: bool,
}

pub(super) fn settings_of(root: &File) -> io::Result<Option<Settings>> {
    let Some(read) = moves::read_file(root, "config.json")? else {
        return Ok(Some(Settings {
            profile: None,
            language: None,
            claude_user_skills: false,
        }));
    };
    let Some(bytes) = read else {
        return Ok(None);
    };
    let Ok(Value::Object(config)) = omb_backend::json_input::from_slice::<Value>(&bytes) else {
        return Ok(None);
    };
    let text = |value: Option<&Value>| value.is_none_or(Value::is_string);
    let profile = match config.get("profile") {
        None => None,
        Some(Value::Object(profile))
            if ["name", "email"].iter().all(|key| text(profile.get(*key)))
                && profile.get("aboutMe").is_none_or(|about| {
                    about
                        .as_str()
                        .is_some_and(|about| about.chars().count() <= 24_000)
                })
                && profile.get("avatarUrl").is_none_or(|url| {
                    url.as_str()
                        .is_some_and(|url| url.is_empty() || manifest::avatar_name(url).is_some())
                }) =>
        {
            config.get("profile").cloned()
        }
        Some(_) => return Ok(None),
    };
    if !text(config.get("language")) {
        return Ok(None);
    }
    let claude_user_skills = match config.get("features") {
        None => false,
        Some(Value::Object(features)) => features.get("claudeUserSkills") == Some(&json!(true)),
        Some(_) => return Ok(None),
    };
    Ok(Some(Settings {
        profile,
        language: config.get("language").cloned(),
        claude_user_skills,
    }))
}

/// Whether the person's own Claude Code skills are on; `None` where the settings cannot be read as Node reads them.
pub(super) fn claude_user_skills(root: &File) -> io::Result<Option<bool>> {
    Ok(settings_of(root)?.map(|settings| settings.claude_user_skills))
}

fn utf16_sorted(mut list: Vec<String>) -> Vec<String> {
    list.sort_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
    list
}

type MemoryLists = (Vec<Value>, Vec<Value>, Vec<String>, Vec<String>);

/// Each memory file of the bots a move carries with its pieces' identities, each bot's newest journal rows by id, and what
/// bots learned about the person and what the person removed of it, by identity.
fn memory_lists(dir: &Path, sent: &[String]) -> io::Result<MemoryLists> {
    let files = std::sync::Arc::new(omb_backend::memory::MemoryFiles::new(dir.to_owned()));
    let journal = omb_backend::memory::MemoryJournal::new(files.clone());
    let mut kept = Vec::new();
    for bot in sent {
        for (path, text) in memory::memory_files(&files, bot)? {
            kept.push(json!({
                "bot": bot, "path": path,
                "hash": omb_backend::memory::store::hash_text(&text), "lines": memory::memory_lines(&text),
            }));
        }
    }
    let journals = sent
        .iter()
        .map(|bot| {
            let ids: Vec<Value> = super::memory_route::journal_rows(&journal, bot)
                .iter()
                .map(|row| row["id"].clone())
                .collect();
            json!({"bot": bot, "ids": ids})
        })
        .filter(|entry| entry["ids"].as_array().is_some_and(|ids| !ids.is_empty()))
        .collect();
    let (facts, removed) = omb_backend::memory::adopt::learned_state(dir);
    let mut learned: Vec<String> = facts
        .iter()
        .map(|fact| {
            omb_backend::memory::update::fact_identity(fact["text"].as_str().unwrap_or_default())
        })
        .filter(|identity| !identity.is_empty())
        .collect();
    learned.sort_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
    learned.dedup();
    let mut forgotten = removed;
    forgotten.sort_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
    forgotten.dedup();
    Ok((kept, journals, learned, forgotten))
}

/// What a read of a move needs of this server, or `None` where a store Rust does not run holds something of it.
pub(super) struct Gathered {
    pub(super) summary: Value,
    pub(super) bots: Vec<Value>,
    pub(super) rooms: Vec<Value>,
    pub(super) dir: String,
    pub(super) root: File,
    pub(super) automations: Option<super::automations::Held>,
}

pub(super) struct Asked {
    pub bot: Option<String>,
    pub scope: Option<HashSet<String>>,
    pub move_: bool,
    pub keep: Option<String>,
}

/// The summary of this server for a move or a comparison, and what it was made from; `Err` is the answer to give instead.
pub(super) fn gather(
    reads: &Reads,
    bots: &[Value],
    rooms: &[Value],
    dir: &Path,
    root: File,
    home: bool,
    asked: &Asked,
) -> Result<Gathered, Box<Response>> {
    let failed = |cause: &io::Error| Box::new(io_failed("move", cause));
    let Some(settings) = settings_of(&root).map_err(|cause| failed(&cause))? else {
        return Err(Box::new(unserved()));
    };
    let candidates: Vec<&str> = bots
        .iter()
        .filter_map(|bot| bot["id"].as_str())
        .filter(|id| asked.bot.as_deref().is_none_or(|only| only == *id))
        .collect();
    let only = asked.bot.is_some();
    let Some((own_skills, library)) = skill_rows(dir, &root, &candidates) else {
        return Err(Box::new(unserved()));
    };
    let held = (asked.move_ && !only && settings.claude_user_skills)
        || (!only && stores::vault_held(&root))
        || asked.move_ && stores::automations_held(&root).map_err(|cause| failed(&cause))?;
    if held {
        return Err(Box::new(unserved()));
    }
    let automations = if asked.move_ {
        match super::automations::read(&root).map_err(|cause| failed(&cause))? {
            Some(held) => Some(held),
            None => return Err(Box::new(unserved())),
        }
    } else {
        None
    };
    let listed = match &automations {
        Some(held) => match super::automations::listed(held, &dir.to_string_lossy()) {
            Some(listed) => listed,
            None => return Err(Box::new(unserved())),
        },
        None => Vec::new(),
    };
    let imported: Vec<Value> = if asked.move_ && !only {
        match omb_backend::cloud_send::imported::records(dir) {
            Ok(records) => records
                .iter()
                .map(omb_backend::cloud_send::imported::item)
                .collect(),
            Err(_) => return Err(Box::new(unserved())),
        }
    } else {
        Vec::new()
    };
    let brought: HashSet<String> = copied::kept(&root).keys().cloned().collect();
    let folder = dir.join("attachments");
    let picture = |url: &str| picture_hash(&folder, url);
    let in_room = |id: &str| {
        rooms.iter().any(|room| {
            !js_truthy(&room["dm"])
                && room["memberIds"]
                    .as_array()
                    .is_some_and(|members| members.iter().any(|member| member == id))
        })
    };
    let failure: std::cell::RefCell<Option<io::Error>> = std::cell::RefCell::new(None);
    let greeting = |thread: &str, name: &str| {
        with_rows(reads, |db| {
            let mut query = db
                .prepare_cached(
                    "SELECT json FROM messages WHERE thread_id = ?1 ORDER BY rowid LIMIT 2",
                )
                .map_err(io::Error::other)?;
            let rows: Vec<String> = query
                .query_map([thread], |row| row.get(0))
                .map_err(io::Error::other)?
                .collect::<Result<_, _>>()
                .map_err(io::Error::other)?;
            Ok(match rows.as_slice() {
                [only] => {
                    omb_backend::json_input::from_slice::<Value>(only.as_bytes()).is_ok_and(|row| {
                        row["role"] == "bot"
                            && row["text"].as_str().is_some_and(|text| text.contains(name))
                    })
                }
                _ => false,
            })
        })
        .unwrap_or_else(|cause| {
            failure.borrow_mut().get_or_insert(cause);
            false
        })
    };
    let version = std::env::var("OMB_APP_VERSION")
        .ok()
        .map(|version| omb_backend::js_data::trim(&version).to_owned())
        .filter(|version| !version.is_empty())
        .unwrap_or_else(|| crate::workspace::first_bot::WRITTEN_BY.to_owned());
    let own = |bot: &str| {
        own_skills.get(bot).map_or_else(Vec::new, |rows| {
            rows.iter()
                .map(|row| SkillRow {
                    name: row.name.clone(),
                    sha256: row.sha256.clone(),
                    enabled: row.enabled,
                })
                .collect()
        })
    };
    let sources = Sources {
        skills: &own,
        library: &library,
        app_version: version,
        bots,
        greeting_only: &greeting,
        in_room: &in_room,
        brought: &brought,
        picture: &picture,
        profile: settings.profile.as_ref(),
        language: settings.language.as_ref(),
        automations: &listed,
        imported: &imported,
    };
    let summary = manifest::summary(
        &sources,
        &Options {
            move_: asked.move_,
            bot: asked.bot.clone(),
            bots: asked.scope.clone(),
            leaving: !home,
            keep: asked.keep.clone(),
        },
    );
    if let Some(cause) = failure.into_inner() {
        return Err(failed(&cause));
    }
    Ok(Gathered {
        summary,
        bots: bots.to_vec(),
        rooms: rooms.to_vec(),
        dir: dir.to_string_lossy().into_owned(),
        root,
        automations,
    })
}

fn flag(uri: &Uri, key: &str) -> bool {
    query(uri, key).as_deref() != Some("0")
}

pub(super) async fn manifest_get(
    reads: &Reads,
    uri: &Uri,
    caller: &Caller,
    scope: Option<&HashSet<String>>,
) -> Response {
    let Some(permit) = reads.asset_slots.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let found = async {
        let (bots, rooms, dir) = roster(reads).await?;
        Ok::<_, io::Error>((bots, rooms, dir, data_root(reads).await?))
    }
    .await;
    let (bots, rooms, dir, root) = match found {
        Ok(found) => found,
        Err(cause) => return io_failed("move", &cause),
    };
    let asked = Asked {
        bot: query(uri, "bot").filter(|bot| valid_id(bot, 128)),
        scope: scope.cloned(),
        move_: true,
        keep: None,
    };
    let (attachments, listed) = (flag(uri, "attachments"), flag(uri, "files"));
    let (reads, home) = (reads.clone(), caller.home);
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let bots = crate::workspace::projection::loaded_bots(&dir, bots)?;
        let gathered = match gather(&reads, &bots, &rooms, &dir, root, home, &asked) {
            Ok(gathered) => gathered,
            Err(refusal) => return Ok(Err(*refusal)),
        };
        build(&reads, gathered, &asked, attachments, listed)
    })
    .await;
    match result {
        Ok(Ok(Ok(manifest))) => answer(StatusCode::OK, manifest),
        Ok(Ok(Err(refusal))) => refusal,
        Ok(Err(cause)) => io_failed("move", &cause),
        Err(_) => io_failed("move", &io::Error::other("the read did not finish")),
    }
}

type Built = io::Result<Result<Value, Response>>;

fn build(
    reads: &Reads,
    gathered: Gathered,
    asked: &Asked,
    attachments: bool,
    listed: bool,
) -> Built {
    let Gathered {
        summary,
        bots,
        rooms,
        dir,
        root,
        automations,
    } = gathered;
    let only = asked.bot.as_deref();
    let items = summary["items"].as_array().cloned().unwrap_or_default();
    let mut sent: Vec<String> = Vec::new();
    for item in &items {
        if item["kind"] == "bot"
            && let Some(id) = item["id"].as_str().filter(|id| !id.is_empty())
            && !sent.iter().any(|known| known == id)
        {
            sent.push(id.to_owned());
        }
    }
    let by_id = |id: &str| bots.iter().find(|bot| bot["id"] == id);
    let manifest_rooms: Vec<Value> = if only.is_some() {
        Vec::new()
    } else {
        rooms
            .iter()
            .filter(|room| {
                !js_truthy(&room["dm"])
                    && asked.scope.as_ref().is_none_or(|chosen| {
                        let members: Vec<&str> = room["memberIds"]
                            .as_array()
                            .map(|list| list.iter().filter_map(Value::as_str).collect())
                            .unwrap_or_default();
                        members.iter().any(|id| chosen.contains(*id))
                            && members.iter().all(|id| {
                                chosen.contains(*id)
                                    || by_id(id).is_some_and(|bot| js_truthy(&bot["defaultBot"]))
                            })
                    })
            })
            .cloned()
            .collect()
    };
    let chosen_bots: Vec<Value> = match (only, &asked.scope) {
        (Some(id), _) => bots.iter().filter(|bot| bot["id"] == id).cloned().collect(),
        (None, Some(chosen)) => bots
            .iter()
            .filter(|bot| bot["id"].as_str().is_some_and(|id| chosen.contains(id)))
            .cloned()
            .collect(),
        (None, None) => bots.clone(),
    };
    let roster = Roster {
        bots: &chosen_bots,
        rooms: &manifest_rooms,
    };
    let conversations = with_rows(reads, |db| chats::manifest_conversations(db, &roster, None))?;
    let attachment_names = if attachments {
        let threads: Vec<String> = conversations
            .iter()
            .filter_map(|head| head["threadId"].as_str().map(str::to_owned))
            .collect();
        let names = with_rows(reads, |db| chats::attachment_names(db, &threads, &dir))?;
        Some(utf16_sorted(names))
    } else {
        None
    };
    let bot_files = if listed {
        Some(
            files::list(&root, &sent.iter().map(String::as_str).collect::<Vec<_>>())?
                .iter()
                .map(|file| json!({"path": file.path, "size": file.size, "sha256": file.sha256}))
                .collect::<Vec<_>>(),
        )
    } else {
        None
    };
    let mut manifest = serde_json::Map::new();
    manifest.insert("vault".into(), json!(1));
    manifest.insert("v".into(), json!(1));
    manifest.insert("appVersion".into(), summary["appVersion"].clone());
    manifest.insert("items".into(), Value::Array(items));
    if only.is_none() && (stores::teams_held(&root)? || stores::connections_held(&root)?) {
        return Ok(Err(unserved()));
    }
    let connections = match only {
        Some(_) => Vec::new(),
        None => match omb_backend::cloud_send::kinds::connection_ids(
            &root,
            crate::workspace::history::move_mcp::secrets,
        )? {
            Some(ids) => ids,
            None => return Ok(Err(unserved())),
        },
    };
    let (kept, journals, learned, forgotten) = match (only, memory_lists(Path::new(&dir), &sent)) {
        (None, Ok(lists)) => lists,
        (None, Err(cause)) if cause.kind() == io::ErrorKind::InvalidData => {
            return Ok(Err(unserved()));
        }
        (None, Err(cause)) => return Err(cause),
        (Some(_), _) => Default::default(),
    };
    manifest.insert("memory".into(), Value::Array(kept));
    manifest.insert("journal".into(), Value::Array(journals));
    manifest.insert("learned".into(), json!(learned));
    manifest.insert("forgotten".into(), json!(forgotten));
    manifest.insert("teams".into(), json!([]));
    manifest.insert(
        "rooms".into(),
        Value::Array(
            manifest_rooms
                .iter()
                .map(|room| {
                    let members = utf16_sorted(
                        room["memberIds"]
                            .as_array()
                            .map(|list| list.iter().filter_map(|id| id.as_str().map(str::to_owned)).collect())
                            .unwrap_or_default(),
                    );
                    let threads: Vec<&Value> = match room["tasks"].as_array().filter(|tasks| !tasks.is_empty()) {
                        Some(tasks) => tasks.iter().map(|task| &task["threadId"]).collect(),
                        None => vec![&room["threadId"]],
                    };
                    json!({"id": room["id"], "name": room["name"], "members": members, "threads": threads})
                })
                .collect(),
        ),
    );
    manifest.insert("connections".into(), json!(connections));
    manifest.insert("conversations".into(), Value::Array(conversations));
    if let Some(names) = attachment_names {
        manifest.insert("attachments".into(), json!(names));
    }
    if let Some(listed) = bot_files {
        manifest.insert("files".into(), json!(listed));
    }
    manifest.insert(
        "automations".into(),
        automations.as_ref().map_or_else(
            || json!([]),
            |held| json!(super::automations::switches(held, only)),
        ),
    );
    manifest.insert(
        "runs".into(),
        automations.as_ref().map_or_else(
            || json!([]),
            |held| json!(super::automations::run_ids(held, only)),
        ),
    );
    Ok(Ok(Value::Object(manifest)))
}
