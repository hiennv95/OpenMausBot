//! `PUT /api/cloud-send/kind` for a `library-skill:` or `imported-skill:` key. Pinned Node: server/cloud-send-kinds.ts.

use super::{Reads, answer, io_failed, say, unserved};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use omb_backend::cloud_send::{imported, library_skill};
use omb_backend::skills::library::{Install, Library};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io;

const BAD: &str = "send the library skill as this computer holds it";
const STALE: &str = "My Cloud's copy of this library skill changed while it was being replaced.";

enum Done {
    Saved,
    Invalid,
    NoRecord,
    Failed(String),
    Stale,
    Held,
    Unkept,
}

fn said(message: &str) -> Response {
    say(
        StatusCode::BAD_REQUEST,
        &message.chars().take(300).collect::<String>(),
    )
}

pub(super) async fn put(reads: &Reads, id: String, sent: &Value) -> Response {
    let record = sent["record"].clone();
    let absent = sent["absent"] == true;
    let lease = reads.lease.clone().lock_owned().await;
    let done = tokio::task::spawn_blocking(move || -> io::Result<Done> {
        lease.ensure_current()?;
        let library = Library::new(lease.directory().to_owned());
        let held = library.index().get(&id).cloned();
        if absent && (held.is_some() || library.skill_dir(&id).exists()) {
            return Ok(Done::Held);
        }
        if !record.is_object() {
            return Ok(Done::NoRecord);
        }
        let Some((name, arriving)) = library_skill::parse(&record).filter(|(name, _)| *name == id)
        else {
            return Ok(Done::Invalid);
        };
        let sha256 = format!("{:x}", Sha256::digest(arriving.text.as_bytes()));
        let outcome = match &held {
            None => library
                .install(Install {
                    name,
                    description: Some(arriving.description),
                    instructions: arriving.text,
                    source: arriving.source,
                    license: arriving.license,
                    compatibility: arriving.compatibility,
                    tags: arriving.tags,
                    warnings: arriving.warnings.unwrap_or_default(),
                    approved: arriving.approved,
                    ..Install::default()
                })
                .map(|_| true),
            Some(held) if held["sha256"] == sha256.as_str() => library
                .set_review_state(&name, arriving.approved)
                .map(|_| true),
            Some(held) => library
                .update(
                    &name,
                    &arriving.text,
                    held["sha256"].as_str().unwrap_or_default(),
                    Some(&arriving.source),
                )
                .map(|done| done.is_some()),
        };
        match outcome {
            Err(message) => return Ok(Done::Failed(message)),
            Ok(false) => return Ok(Done::Stale),
            Ok(true) => {}
        }
        let state = if arriving_state(&held, &sha256, arriving.approved) {
            library.set_review_state(&id, arriving.approved).err()
        } else {
            None
        };
        Ok(state.map_or(Done::Saved, Done::Failed))
    })
    .await;
    match done {
        Ok(Ok(Done::Saved)) => answer(StatusCode::OK, json!({"v": 1, "ok": true})),
        Ok(Ok(Done::Invalid)) => say(StatusCode::BAD_REQUEST, BAD),
        Ok(Ok(Done::NoRecord)) => say(StatusCode::BAD_REQUEST, "send the item's record"),
        Ok(Ok(Done::Failed(message))) => said(&message),
        Ok(Ok(Done::Stale)) => say(StatusCode::CONFLICT, STALE),
        Ok(Ok(Done::Unkept)) => unserved(),
        Ok(Ok(Done::Held)) => held(),
        Ok(Err(cause)) => io_failed("skills", &cause),
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

pub(super) async fn put_imported(reads: &Reads, id: String, sent: &Value) -> Response {
    let record = sent["record"].clone();
    let absent = sent["absent"] == true;
    let lease = reads.lease.clone().lock_owned().await;
    let done = tokio::task::spawn_blocking(move || -> io::Result<Done> {
        lease.ensure_current()?;
        let dir = lease.directory();
        if absent && imported::held(dir, &id) {
            return Ok(Done::Held);
        }
        if !record.is_object() {
            return Ok(Done::NoRecord);
        }
        let Some(skill) = imported::parse(&record).filter(|skill| skill.name == id) else {
            return Ok(Done::Invalid);
        };
        Ok(if imported::store(dir, skill)? {
            Done::Saved
        } else {
            Done::Unkept
        })
    })
    .await;
    match done {
        Ok(Ok(Done::Saved)) => answer(StatusCode::OK, json!({"v": 1, "ok": true})),
        Ok(Ok(Done::Invalid)) => say(
            StatusCode::BAD_REQUEST,
            "send the skill's files as this computer holds them",
        ),
        Ok(Ok(Done::NoRecord)) => say(StatusCode::BAD_REQUEST, "send the item's record"),
        Ok(Ok(Done::Held)) => held(),
        Ok(Ok(_)) => unserved(),
        Ok(Err(cause)) => io_failed("skills", &cause),
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

fn held() -> Response {
    answer(
        StatusCode::CONFLICT,
        json!({"error": "My Cloud has its own of this already.", "held": true}),
    )
}

/// A held skill whose text changed and whose review state differs from what arrives gets that state after the update.
fn arriving_state(held: &Option<Value>, sha256: &str, approved: bool) -> bool {
    held.as_ref().is_some_and(|held| {
        held["sha256"] != sha256 && (held["reviewState"] == "approved") != approved
    })
}
