//! What a bot changes of itself from its own turn: a conversation's name or archive, and its main conversation.

use super::{CloudWrites, cloud_merge, publish_task_change, settings, thread_metadata};
use crate::workspace::Workspace;
use crate::workspace::projection::MainProjection;
use omb_backend::registry::{BotReadChange, BotThreadMetadata};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Value, json};
use std::io;

fn missing() -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, "no such task")
}

/// `store.patchTask` for a title or an archive, saved and told to the apps as the person's own edit is; the saved title.
pub(in crate::workspace) fn edit_thread(
    workspace: &Workspace,
    writes: &CloudWrites,
    lease: &WorkspaceLease,
    (id, thread): (&str, &str),
    edit: &BotThreadMetadata,
    archives: bool,
) -> io::Result<Value> {
    let mut state = workspace.state.lock().expect("workspace lock");
    let bot = state.snapshot["bots"]
        .as_array_mut()
        .expect("projected bots")
        .iter_mut()
        .find(|bot| bot["id"] == id)
        .ok_or_else(missing)?;
    if !bot["tasks"]
        .as_array()
        .expect("projected tasks")
        .iter()
        .any(|task| task["threadId"] == thread)
    {
        return Err(missing());
    }
    let saved = match writes.writable.stored() {
        Some(mut stored) => {
            thread_metadata::save_stored(&mut stored, lease, bot, id, thread, edit)?
        }
        None => thread_metadata::save_listed(lease, bot, (id, thread), edit, (archives, false))?,
    };
    if !archives {
        writes.followers.retitle(id, thread, &saved["title"]);
    }
    let whole = settings(bot);
    publish_task_change(workspace, &mut state, &whole, thread);
    Ok(saved["title"].clone())
}

/// `store.patchTask(id, thread, {unread: false})`.
pub(in crate::workspace) fn mark_read(
    workspace: &Workspace,
    writes: &CloudWrites,
    lease: &WorkspaceLease,
    (id, thread): (&str, &str),
) -> io::Result<()> {
    let mut state = workspace.state.lock().expect("workspace lock");
    let bot = state.snapshot["bots"]
        .as_array_mut()
        .expect("projected bots")
        .iter_mut()
        .find(|bot| bot["id"] == id)
        .ok_or_else(missing)?;
    if writes
        .writable
        .change_read(lease, bot, thread, BotReadChange::Read(None))?
    {
        let whole = settings(bot);
        publish_task_change(workspace, &mut state, &whole, thread);
    }
    Ok(())
}

/// `store.patchBot(id, mainThreadChoicePatch(...))`: the bot's main conversation, or none of its choosing.
pub(in crate::workspace) fn choose_main(
    workspace: &Workspace,
    writes: &CloudWrites,
    lease: &WorkspaceLease,
    id: &str,
    choice: Option<&str>,
) -> io::Result<()> {
    let active = {
        let state = workspace.state.lock().expect("workspace lock");
        state.snapshot["bots"]
            .as_array()
            .and_then(|bots| bots.iter().find(|bot| bot["id"] == id))
            .and_then(|bot| bot["threadId"].as_str().map(str::to_owned))
            .ok_or_else(missing)?
    };
    let patch = [
        ("mainThreadChoice", choice.map(|thread| json!(thread))),
        ("mainThreadKept", None::<Value>),
    ];
    if writes.writable.stored().is_some() {
        return cloud_merge::bot_fields(workspace, writes, lease, id, &active, &patch);
    }
    omb_backend::registry::patch_bot_fields(lease, id, &active, &patch)?;
    let plan = MainProjection::read(lease, id, &active, |_, _| Some(()))
        .ok_or_else(|| io::Error::other("cannot re-project the main thread"))?;
    let mut state = workspace.state.lock().expect("workspace lock");
    let bot = state.snapshot["bots"]
        .as_array_mut()
        .expect("projected bots")
        .iter_mut()
        .find(|bot| bot["id"] == id)
        .ok_or_else(missing)?;
    plan.apply(bot);
    let shown = settings(bot);
    workspace.publish(&mut state, shown);
    Ok(())
}
