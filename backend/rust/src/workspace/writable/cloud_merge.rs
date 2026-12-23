use super::{CloudWrites, settings};
use crate::workspace::Workspace;
use crate::workspace::projection::{counts_as_unread, mirror_active_task};
use crate::workspace::{SNAPSHOT_TAIL, history};
use omb_backend::cloud_send::sends::Merge;
use omb_backend::registry::note_bot_thread_activity;
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::json;
use std::io;

/// Rows a send adds to conversations this server has, each conversation whole or not at all, then what open apps are told.
pub(in crate::workspace) fn apply(
    workspace: &Workspace,
    writes: &CloudWrites,
    lease: &WorkspaceLease,
    merges: &[Merge],
) -> io::Result<()> {
    for merge in merges {
        writes.writable.messages().merge_rows(
            lease,
            &merge.thread,
            &merge.added,
            &merge.relinked,
            merge.leaf.as_deref(),
        )?;
        note_bot_thread_activity(lease, &merge.bot, &merge.thread, merge.newest, merge.order)?;
        let page = writes
            .history
            .page(&merge.thread, SNAPSHOT_TAIL, history::Anchor::Latest)?
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such thread"))?;
        let mut state = workspace.state.lock().expect("workspace lock");
        let bot = state.snapshot["bots"]
            .as_array_mut()
            .expect("projected bots")
            .iter_mut()
            .find(|bot| bot["id"] == merge.bot.as_str())
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such bot"))?;
        let note = |task: &mut serde_json::Map<String, serde_json::Value>| {
            for (key, at) in [
                ("updatedAt", Some(merge.newest)),
                ("lastThreadOrderAt", merge.order),
            ] {
                if let Some(at) = at
                    && task
                        .get(key)
                        .and_then(|previous| previous.as_u64())
                        .is_none_or(|previous| previous < at)
                {
                    task.insert(key.into(), json!(at));
                }
            }
            true
        };
        match writes.writable.stored() {
            Some(mut stored) => {
                let next = stored
                    .reproject(&merge.bot, &merge.thread, note)?
                    .expect("a change");
                stored.commit(next, false, bot);
            }
            None => {
                let task = bot["tasks"]
                    .as_array_mut()
                    .expect("projected tasks")
                    .iter_mut()
                    .find(|task| task["threadId"] == merge.thread.as_str())
                    .and_then(|task| task.as_object_mut())
                    .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such task"))?;
                note(task);
                bot["unread"] = json!(
                    bot["tasks"]
                        .as_array()
                        .expect("projected tasks")
                        .iter()
                        .any(counts_as_unread)
                );
            }
        }
        if bot["threadId"] == merge.thread.as_str() {
            bot["messages"] = json!(page.messages);
            bot["hasMore"] = json!(page.has_more);
            bot["activeLeafId"] = json!(page.active_leaf_id);
            mirror_active_task(bot);
        }
        let shown = settings(bot);
        workspace.publish(&mut state, shown);
    }
    Ok(())
}
