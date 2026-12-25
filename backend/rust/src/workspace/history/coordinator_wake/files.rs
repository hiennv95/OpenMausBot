//! A bot's `attach_file`, and the files a `coordinate_bots` call carries (pinned Node server/index.ts `/api/internal/attach-file`,
//! server/bot-attachment.ts `attachForTurn` and server/host/handoff-files.ts).
use super::{Coordinator, held};
use crate::workspace::attachments::{ensure_dir, remove_upload};
use crate::workspace::bot_files::ledger::{Node, Place};
use crate::workspace::bot_files::source::Refused;
use crate::workspace::bot_files::{self, store};
use crate::workspace::claude_dispatch::{pictures_reach, publish_row};
use crate::workspace::history::Reads;
use crate::workspace::turn_target::TurnTarget;
use omb_backend::harness_mcp::Calling;
use omb_backend::harness_mcp::coordinate::Call;
use omb_backend::harness_mcp::files::{
    ATTACHED_PER_TURN, BYTES_PER_MESSAGE, Receipt, Staged, WITH_ANSWER, refused_file, said,
    too_big_together,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn error(status: u16, words: impl Into<String>) -> (u16, Value) {
    (status, json!({"error": words.into()}))
}

fn now() -> u64 {
    crate::workspace::now_ms().unwrap_or(0)
}

fn status_of(refused: &Refused, requested: &str, folder: Option<&str>) -> (u16, Value) {
    if refused.status == 404 {
        return error(404, bot_files::not_found_words(requested, folder));
    }
    (refused.status, json!({"error": refused.message}))
}

impl Coordinator {
    /// What the call's turn is, as `attach_file` and `files` read it: its folder and whether it carries a hand-off.
    fn turn_of(&self, calling: &Calling) -> Option<(u64, bool)> {
        let roots = held(&self.roots);
        let root = roots
            .get(&calling.thread_id)
            .filter(|root| root.generation == calling.generation)?;
        Some((root.started, root.coordinated))
    }

    /// The turn that a call of this generation came from, while it runs.
    pub(in crate::workspace) fn turn_id(&self, thread: &str, generation: &str) -> Option<String> {
        held(&self.roots)
            .get(thread)
            .filter(|root| root.generation == generation)
            .map(|root| root.turn.clone())
    }

    fn still_live(&self, calling: &Calling, active: &dyn Fn() -> bool, reads: &Reads) -> bool {
        let here = held(&self.roots)
            .get(&calling.thread_id)
            .is_some_and(|root| root.generation == calling.generation);
        let state = reads.app.workspace.state.lock().expect("workspace lock");
        let belongs = state.snapshot["bots"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|bot| {
                bot["id"] == calling.bot_id.as_str()
                    && bot["hidden"] != true
                    && bot["tasks"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|task| task["threadId"] == calling.thread_id.as_str())
            });
        here && active() && belongs
    }

    /// `saveTurnFile`: the file opened from the places the turn may send from and copied into the store. Blocking; no lease held.
    fn save_for(
        &self,
        reads: &Reads,
        data: &Path,
        calling: &Calling,
        path: &str,
        name: Option<&str>,
        by_content: bool,
    ) -> Result<store::Saved, (Refused, Option<String>)> {
        let started = self.turn_of(calling).map(|(started, _)| started);
        let rows = reads
            .history
            .rows_naming_files(&calling.thread_id)
            .unwrap_or_default();
        let attachments = data.join("attachments");
        let snapshot = reads
            .app
            .workspace
            .state
            .lock()
            .expect("workspace lock")
            .snapshot
            .clone();
        let places = bot_files::places(
            &snapshot,
            data,
            &attachments,
            (&calling.bot_id, &calling.thread_id),
            &rows,
            started,
        );
        let folder = bot_files::working_folder(&places);
        let requested = path.trim();
        if requested.is_empty() {
            return Err((Refused::new(400, "path is required"), folder));
        }
        let opened = bot_files::source::open(requested, &places)
            .map_err(|refused| (refused, folder.clone()))?;
        let shown = reads
            .lease
            .blocking_lock()
            .configured_directory()
            .to_owned();
        store::save((data, &shown), opened, name, by_content).map_err(|refused| (refused, folder))
    }

    /// A stored copy nothing came to use: gone, unless a hand-off still carries it or a message names it.
    fn drop_fresh(&self, reads: &Reads, data: &Path, paths: &[String]) {
        let named = self.files.named(data);
        for path in paths {
            let name = Path::new(path)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("");
            if named.contains(path) || reads.history.references_attachment(name).unwrap_or(true) {
                continue;
            }
            discard(data, path);
        }
    }

    /// A deleted bot: the copies hand-offs placed in its folders, and what the ledger says of them.
    pub(in crate::workspace) fn forget_files(&self, dir: &Path, bot: &str) {
        self.files
            .forget(&Place { dir, now: now() }, Some(bot), None);
    }

    /// `POST /api/internal/attach-file`: the file is copied into the store, shown in the turn's conversation and, in a hand-off's
    /// turn, kept to go back with its result.
    pub(in crate::workspace) async fn attach(
        self: &Arc<Self>,
        calling: Calling,
        path: String,
        name: Option<String>,
        active: &(dyn Fn() -> bool + Send + Sync),
    ) -> (u16, Value) {
        let (Some(reads), Some(turns)) = (self.reads(), held(&self.turns).clone()) else {
            return error(409, "The workspace is closing, so nothing was attached");
        };
        let belongs = {
            let state = reads.app.workspace.state.lock().expect("workspace lock");
            state.snapshot["bots"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|bot| {
                    bot["id"] == calling.bot_id.as_str()
                        && bot["hidden"] != true
                        && bot["tasks"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .any(|task| task["threadId"] == calling.thread_id.as_str())
                })
        };
        if !belongs {
            return error(403, "source conversation does not belong to sender");
        }
        const ENDED: &str =
            "This turn ended before the file could be attached, so nothing was posted.";
        let used = {
            let mut roots = held(&self.roots);
            match roots
                .get_mut(&calling.thread_id)
                .filter(|root| root.generation == calling.generation)
            {
                Some(root) if root.attached >= ATTACHED_PER_TURN => {
                    return error(
                        429,
                        format!(
                            "You already attached {ATTACHED_PER_TURN} files this turn. Put the rest in one document or archive summary instead."
                        ),
                    );
                }
                Some(root) => {
                    root.attached += 1;
                    root.coordinated
                }
                None => return error(409, ENDED),
            }
        };
        let data = reads.lease.lock().await.directory().to_owned();
        let release = |this: &Self| {
            if let Some(root) = held(&this.roots)
                .get_mut(&calling.thread_id)
                .filter(|root| root.generation == calling.generation)
            {
                root.attached = root.attached.saturating_sub(1);
            }
        };
        let saved = {
            let (this, reads, data, calling, path, name) = (
                self.clone(),
                reads.clone(),
                data.clone(),
                calling.clone(),
                path.clone(),
                name.clone(),
            );
            tokio::task::spawn_blocking(move || {
                this.save_for(&reads, &data, &calling, &path, name.as_deref(), used)
            })
            .await
        };
        let saved = match saved {
            Ok(Ok(saved)) => saved,
            Ok(Err((refused, folder))) => {
                release(self);
                return status_of(&refused, &path, folder.as_deref());
            }
            Err(_) => {
                release(self);
                return error(500, "could not attach that file");
            }
        };
        let stored = saved.attachment["path"].as_str().unwrap_or("").to_owned();
        let undo = |this: &Arc<Self>, reads: &Reads| {
            release(this);
            match saved.fresh {
                None => discard(&data, &stored),
                Some(true) => this.drop_fresh(reads, &data, std::slice::from_ref(&stored)),
                Some(false) => {}
            }
        };
        let lease = reads.lease.clone().lock_owned().await;
        if !self.still_live(&calling, active, &reads) {
            drop(lease);
            undo(self, &reads);
            return error(409, ENDED);
        }
        let turn = held(&self.roots)
            .get(&calling.thread_id)
            .map(|root| (root.turn.clone(), root.node.clone()));
        let Some((turn, node)) = turn else {
            drop(lease);
            undo(self, &reads);
            return error(409, ENDED);
        };
        let target = TurnTarget {
            bot_id: calling.bot_id.clone(),
            thread: calling.thread_id.clone(),
        };
        let body = json!({"kind": "text", "text": "", "attachments": [saved.attachment.clone()], "sentInTurn": turn});
        let appended =
            turns
                .writes
                .writable
                .messages
                .append_activity(&lease, &calling.thread_id, body);
        match appended {
            Ok(row) => publish_row(
                &turns.writes,
                &target,
                &mut reads.app.workspace.state.lock().expect("workspace lock"),
                "message",
                &row,
                &row,
            ),
            Err(cause) => {
                drop(lease);
                eprintln!("coordinator: an attached file was not written: {cause}");
                undo(self, &reads);
                return error(500, "could not attach that file");
            }
        }
        if used {
            let this = self.clone();
            let (reads, attachment, bytes, data) = (
                reads.clone(),
                saved.attachment.clone(),
                saved.bytes,
                data.clone(),
            );
            let _ = tokio::task::spawn_blocking(move || {
                let row = this.with_runtime(&reads, &lease, &turns.dispatch, |runtime| {
                    runtime.store().get(&node)
                });
                if let Ok(Some(row)) = row {
                    let name = super::Records::name(
                        &reads,
                        row["assignee"]["botId"].as_str().unwrap_or(""),
                    );
                    this.files.attached(
                        &Place {
                            dir: &data,
                            now: now(),
                        },
                        &Node::of(&row),
                        name.as_deref(),
                        &attachment,
                        bytes,
                    );
                }
            })
            .await;
        }
        let label = if saved.attachment["kind"] == "file" {
            saved.attachment["name"].as_str().unwrap_or("").to_owned()
        } else {
            let asked = name
                .as_deref()
                .map(|name| name.trim().to_owned())
                .filter(|name| !name.is_empty());
            asked
                .or_else(|| {
                    path.rsplit(['/', '\\'])
                        .next()
                        .map(str::to_owned)
                        .filter(|last| !last.is_empty())
                })
                .unwrap_or_else(|| "image".to_owned())
        };
        (
            200,
            json!({"ok": true, "name": label, "bytes": saved.bytes}),
        )
    }

    /// Before a hand-off is admitted: the files it names are copied into the store, or the call is refused whole.
    pub(in crate::workspace) async fn stage_files(
        self: &Arc<Self>,
        calling: &Calling,
        call: &Call,
    ) -> Result<Staged, (u16, Value)> {
        let (Some(reads), Some(_)) = (self.reads(), held(&self.turns).clone()) else {
            return Err(error(409, "The workspace is closing, so nothing was sent"));
        };
        if call.answers.is_some() {
            return Err(error(400, WITH_ANSWER));
        }
        let mut wanted: Vec<String> = Vec::new();
        for path in &call.files {
            if !wanted.contains(path) {
                wanted.push(path.clone());
            }
        }
        let recipients = call.bot_ids.len() as u64;
        let (data, pictures) = {
            let lease = reads.lease.lock().await;
            let pictures = call.bot_ids.iter().all(|id| {
                super::handoff::bot_of(&reads, id)
                    .is_none_or(|bot| pictures_reach(&lease, &bot).unwrap_or(false))
            });
            (lease.directory().to_owned(), pictures)
        };
        let place = || Place {
            dir: &data,
            now: now(),
        };
        let asked = wanted.len() as u64 * recipients;
        if let Some(full) = self.files.reserve_day(&place(), &calling.bot_id, asked, 0) {
            return Err(error(429, full));
        }
        let (this, calling_owned, data_owned) = (self.clone(), calling.clone(), data.clone());
        let reads_owned = reads.clone();
        let staged = tokio::task::spawn_blocking(move || {
            let mut files: Vec<Value> = Vec::new();
            let mut fresh: Vec<String> = Vec::new();
            for path in &wanted {
                match this.save_for(&reads_owned, &data_owned, &calling_owned, path, None, true) {
                    Ok(saved) => {
                        if saved.fresh == Some(true) {
                            fresh.push(saved.attachment["path"].as_str().unwrap_or("").to_owned());
                        }
                        let attachment = &saved.attachment;
                        let shown = attachment["name"]
                            .as_str()
                            .filter(|name| !name.is_empty())
                            .map_or_else(
                                || path.rsplit('/').next().unwrap_or(path).to_owned(),
                                str::to_owned,
                            );
                        files.push(omb_backend::harness_mcp::files::passed(
                            attachment["kind"].as_str().unwrap_or(""),
                            attachment["path"].as_str().unwrap_or(""),
                            &shown,
                            attachment["mime"].as_str().unwrap_or(""),
                            saved.bytes,
                        ));
                    }
                    Err((refused, _)) => {
                        return Err((
                            error(
                                refused.status,
                                refused_file(path, refused.status, &refused.message),
                            ),
                            fresh,
                        ));
                    }
                }
            }
            let total: u64 = files
                .iter()
                .map(|file| file["bytes"].as_u64().unwrap_or(0))
                .sum();
            if !pictures && files.iter().any(|file| file["kind"] == "image") {
                return Err((
                    error(
                        409,
                        "not ported to the Rust backend: coordinate_bots with pictures to a bot on Claude (its turn cannot take native image input here). Send the picture inside a document or archive.",
                    ),
                    fresh,
                ));
            }
            if total > BYTES_PER_MESSAGE {
                return Err((error(413, too_big_together(total)), fresh));
            }
            Ok((files, fresh))
        })
        .await
        .unwrap_or_else(|_| Err((error(500, "files could not be read"), Vec::new())));
        let (files, fresh) = match staged {
            Ok(done) => done,
            Err((refusal, fresh)) => {
                self.files.release_day(&place(), &calling.bot_id, asked, 0);
                self.drop_fresh(&reads, &data, &fresh);
                return Err(refusal);
            }
        };
        let bytes: u64 = files
            .iter()
            .map(|file| file["bytes"].as_u64().unwrap_or(0))
            .sum();
        if let Some(over) = self
            .files
            .reserve_day(&place(), &calling.bot_id, 0, bytes * recipients)
        {
            self.files.release_day(&place(), &calling.bot_id, asked, 0);
            self.drop_fresh(&reads, &data, &fresh);
            return Err(error(429, over));
        }
        Ok(Staged {
            files,
            fresh,
            asked,
            recipients,
        })
    }

    /// After the send: only a teammate that got the files costs the sender's day, and the answer says who did.
    pub(in crate::workspace) async fn settle_files(
        self: &Arc<Self>,
        calling: &Calling,
        staged: Staged,
        result: (u16, Value),
    ) -> (u16, Value) {
        let Some(reads) = self.reads() else {
            return result;
        };
        let data = reads.lease.lock().await.directory().to_owned();
        let place = Place {
            dir: &data,
            now: now(),
        };
        let (status, mut body) = result;
        let list: Vec<Value> = body["receipts"].as_array().cloned().unwrap_or_default();
        let receipts: Vec<Receipt> = list
            .iter()
            .map(|receipt| Receipt {
                bot_id: receipt["botId"].as_str().unwrap_or(""),
                bot_name: receipt["botName"].as_str().unwrap_or(""),
                outcome: receipt["outcome"].as_str().unwrap_or(""),
                request_id: receipt["requestId"].as_str().unwrap_or(""),
                detail: receipt["detail"].as_str().unwrap_or(""),
            })
            .collect();
        let paths: Vec<&str> = staged
            .files
            .iter()
            .map(|file| file["path"].as_str().unwrap_or(""))
            .collect();
        let carried = |id: &str| {
            self.files
                .sent_paths(&data, id)
                .is_some_and(|sent| sent.iter().map(String::as_str).eq(paths.iter().copied()))
        };
        let count = staged.files.len() as u64;
        let bytes: u64 = staged
            .files
            .iter()
            .map(|file| file["bytes"].as_u64().unwrap_or(0))
            .sum();
        let names = staged
            .files
            .iter()
            .map(|file| file["name"].as_str().unwrap_or(""))
            .collect::<Vec<_>>()
            .join(", ");
        let recorded_before = self.files.save_now(&place);
        let (words, got) = said(&names, &receipts, &carried, recorded_before);
        let unused = staged.recipients.saturating_sub(got as u64);
        if unused > 0 {
            self.files
                .release_day(&place, &calling.bot_id, count * unused, bytes * unused);
        }
        let recorded = self.files.save_now(&place);
        let words = if recorded == recorded_before {
            words
        } else {
            said(&names, &receipts, &carried, recorded).0
        };
        if got == 0 {
            self.drop_fresh(&reads, &data, &staged.fresh);
        }
        if !words.is_empty()
            && let Some(object) = body.as_object_mut()
        {
            object.insert("files".to_owned(), json!(words));
        }
        (status, body)
    }
}

/// `deleteAttachment`: a stored file this module made, removed by its name in the store.
pub(super) fn discard(data: &Path, path: &str) {
    let store: PathBuf = data.join("attachments");
    let path = crate::workspace::bot_files::ledger::real(path);
    if path.parent() != Some(store.as_path()) {
        return;
    }
    if let Ok(directory) = ensure_dir(&store) {
        remove_upload(&directory, &path);
    }
}
