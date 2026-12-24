//! `GET` and `POST /api/cloud-send/memory`. Pinned Node: server/cloud-send-memory.ts.
//!
//! Team context and team memory are Team Cloud's: a read or a merge that would reach them is refused whole, nothing is written.
//! A memory file that is not UTF-8 is read by Node with replacement characters; here the request is refused whole instead.

use super::config_save;
use super::{Caller, Reads, answer, io_failed, query, read_body, roster_in, say, unserved};
use axum::body::Body;
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use omb_backend::cloud_send::memory::{self, About, Merge};
use omb_backend::cloud_send::stores;
use omb_backend::memory::adopt;
use omb_backend::memory::journal::{By, MemoryJournal};
use omb_backend::memory::store::{MEMORY_INDEX, MemoryFiles, parse_memory_path};
use serde_json::{Value, json};
use std::io;
use std::path::Path;
use std::sync::Arc;

enum Read {
    Body(Value),
    NoBot,
    Unserved,
}

fn invalid_text(cause: &io::Error) -> bool {
    cause.kind() == io::ErrorKind::InvalidData
}

pub(super) fn journal_rows(journal: &MemoryJournal, bot: &str) -> Vec<Value> {
    journal.read(bot, memory::JOURNAL_ROWS as f64)
}

pub(super) async fn memory_get(reads: &Reads, uri: &Uri) -> Response {
    let asked = query(uri, "bot");
    let lease = reads.lease.clone().lock_owned().await;
    let reads = reads.clone();
    let found = tokio::task::spawn_blocking(move || -> io::Result<Read> {
        let (bots, _, dir) = roster_in(&reads, &lease)?;
        let Some(bot) = asked else {
            if stores::teams_held(&lease.open_root()?)? {
                return Ok(Read::Unserved);
            }
            let (mut learned, removed) = adopt::learned_state(&dir);
            learned.iter_mut().for_each(adopt::as_js_numbers);
            return Ok(Read::Body(json!({
                "v": 1, "about": {"learned": learned, "removed": removed}, "teams": [],
            })));
        };
        if !memory::bot_id(&bot) || !bots.iter().any(|record| record["id"] == bot.as_str()) {
            return Ok(Read::NoBot);
        }
        let files = Arc::new(MemoryFiles::new(dir));
        let listed = match memory::memory_files(&files, &bot) {
            Ok(listed) => listed,
            Err(cause) if invalid_text(&cause) => return Ok(Read::Unserved),
            Err(cause) => return Err(cause),
        };
        let journal = MemoryJournal::new(files);
        let rows: Vec<Value> = journal_rows(&journal, &bot)
            .into_iter()
            .map(|mut row| {
                if let Some(fields) = row.as_object_mut() {
                    fields.shift_remove("before");
                }
                row
            })
            .collect();
        let listed: Vec<Value> = listed
            .into_iter()
            .map(|(path, text)| json!({"path": path, "text": text}))
            .collect();
        Ok(Read::Body(
            json!({"v": 1, "files": listed, "journal": rows}),
        ))
    })
    .await;
    match found {
        Ok(Ok(Read::Body(body))) => answer(StatusCode::OK, body),
        Ok(Ok(Read::NoBot)) => say(StatusCode::NOT_FOUND, "no such bot"),
        Ok(Ok(Read::Unserved)) => unserved(),
        Ok(Err(cause)) => io_failed("memory", &cause),
        Err(_) => io_failed("memory", &io::Error::other("the read did not finish")),
    }
}

enum Merged {
    Body(Value),
    NoBot,
    Unserved,
    Refused(String),
}

/// Pinned Node takes a file it cannot read for an empty one and then writes over it. Here the merge fails before it writes anything.
fn readable(path: &Path) -> io::Result<()> {
    match std::fs::File::open(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn utf8_held(path: &Path) -> bool {
    std::fs::read(path).is_ok_and(|bytes| std::str::from_utf8(&bytes).is_err())
}

/// Whether anything this merge would read is something Node reads differently, or something that is Team Cloud's.
fn unserved_by(files: &MemoryFiles, merge: &Merge, bot: Option<&str>) -> bool {
    let Some(bot) = bot else {
        return false;
    };
    merge.files.iter().any(|(path, _)| {
        parse_memory_path(path).is_ok_and(|doc| {
            let absolute = if path == MEMORY_INDEX {
                Some(files.workspace_dir(bot).join(MEMORY_INDEX))
            } else {
                files.resolve(bot, &doc.path).ok()
            };
            absolute.is_some_and(|absolute| utf8_held(&absolute))
        })
    })
}

fn merged(
    reads: &Reads,
    lease: &omb_backend::workspace_lease::WorkspaceLease,
    merge: &Merge,
) -> io::Result<Merged> {
    let (bots, _, dir) = roster_in(reads, lease)?;
    if let Some(bot) = &merge.bot
        && !bots.iter().any(|record| record["id"] == bot.as_str())
    {
        return Ok(Merged::NoBot);
    }
    let root = lease.open_root()?;
    let files = Arc::new(MemoryFiles::new(dir.clone()));
    let about_alike = merge.about.is_none() || config_save::read_alike(&dir, &root)?;
    if merge.teams || !about_alike || unserved_by(&files, merge, merge.bot.as_deref()) {
        return Ok(Merged::Unserved);
    }
    let journal = reads.app.workspace.memory_journal(&dir);
    if let Some(bot) = &merge.bot {
        if merge.files.iter().any(|(path, _)| path == MEMORY_INDEX) {
            readable(&files.workspace_dir(bot).join(MEMORY_INDEX))?;
        }
        if !merge.journal.is_empty() {
            readable(&journal.file(bot))?;
        }
    }
    if merge.about.is_some() {
        readable(&dir.join("profile-learned.json"))?;
    }
    let (mut changed, mut rows, mut learned) = (0, 0, 0);
    let mut failed: Vec<String> = Vec::new();
    if let Some(bot) = &merge.bot {
        for (path, text) in &merge.files {
            match merge_file(&files, &journal, bot, path, text) {
                Ok(true) => changed += 1,
                Ok(false) => {}
                Err(()) => failed.push(path.clone()),
            }
        }
        rows = adopt::adopt_journal(&journal, bot, &merge.journal)?;
    }
    if let Some(About {
        learned: facts,
        removed,
    }) = &merge.about
    {
        match adopt::adopt_learned(&dir, facts, removed, &config_save::about_me_in(&dir))? {
            None => failed.push("about-me".to_owned()),
            Some((_, 0)) => {}
            Some((text, added)) => {
                if let Err(refused) = config_save::save_about_me(&dir, &text)? {
                    return Ok(Merged::Refused(refused.0));
                }
                learned = added;
                reads.app.workspace.publish_provider_refresh(&root);
            }
        }
    }
    Ok(Merged::Body(json!({
        "v": 1, "files": changed, "journal": rows, "about": learned, "teams": 0, "failed": failed,
    })))
}

/// One incoming note merged into this server's, journaled as an import; whether it changed anything. Err: Node's own `failed`.
fn merge_file(
    files: &MemoryFiles,
    journal: &MemoryJournal,
    bot: &str,
    path: &str,
    text: &str,
) -> Result<bool, ()> {
    parse_memory_path(path).map_err(|_| ())?;
    let current = if path == MEMORY_INDEX {
        memory::index_text(files, bot).map_err(|_| ())?
    } else {
        files.read_doc(bot, path).map_err(|_| ())?.text
    };
    let next = memory::merge_memory_text(&current, text);
    if next == current {
        return Ok(false);
    }
    let by = By {
        actor: "import",
        via: "move",
        thread_id: None,
    };
    journal.write(bot, path, &next, &by, None).map_err(|_| ())?;
    Ok(true)
}

pub(super) async fn memory_post(reads: &Reads, caller: &Caller, body: Body) -> Response {
    if !caller.owner {
        return say(
            StatusCode::FORBIDDEN,
            "Only My Cloud's owner can move memory into it.",
        );
    }
    let sent = match read_body(body, memory::BODY_MAX).await {
        Ok(sent) => sent,
        Err(refusal) => return *refusal,
    };
    let Some(merge) = memory::merge_asked(&sent) else {
        return say(
            StatusCode::BAD_REQUEST,
            "send { v: 1, bot, files, journal } or { v: 1, about, teams }",
        );
    };
    let Some(permit) = reads.slots.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let writes = reads.app.workspace.writes.get().cloned();
    let slot = match &writes {
        Some(writes) => match writes.slot() {
            Some(slot) => Some(slot),
            None => {
                return say(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "workspace write in progress",
                );
            }
        },
        None => None,
    };
    let lease = match &writes {
        Some(writes) => writes.writable.lease.clone(),
        None => reads.lease.clone(),
    }
    .lock_owned()
    .await;
    let reads = reads.clone();
    let done = tokio::task::spawn_blocking(move || {
        let _held = (permit, slot);
        merged(&reads, &lease, &merge)
    })
    .await;
    match done {
        Ok(Ok(Merged::Body(body))) => answer(StatusCode::OK, body),
        Ok(Ok(Merged::NoBot)) => say(StatusCode::CONFLICT, "This bot is not on My Cloud yet."),
        Ok(Ok(Merged::Unserved)) => unserved(),
        Ok(Ok(Merged::Refused(why))) => say(StatusCode::SERVICE_UNAVAILABLE, &why),
        Ok(Err(cause)) => io_failed("memory", &cause),
        Err(_) => io_failed("memory", &io::Error::other("the merge did not finish")),
    }
}
