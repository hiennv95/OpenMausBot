use super::super::projection::StoredBots;
use super::{CloudWrites, settings};
use crate::workspace::Workspace;
use crate::workspace::projection::{
    counts_as_unread, group_snapshot_page, mirror_active_task, wired_new_task,
};
use crate::workspace::{SNAPSHOT_TAIL, history};
use omb_backend::cloud_send::made::Made;
use omb_backend::cloud_send::sends::Merge;
use omb_backend::registry::{
    Part, adopt_room_audience_floor, adopt_room_turn_timeout, adopt_task_settings,
    append_carried_room_task, append_carried_task, create_room, note_bot_thread_activity,
    note_room_thread_activity, read_leased_part, register_department,
};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::json;
use std::io;

/// A conversation the send made: its entry in the bot's list first, so its rows never exist without one.
fn add_task(
    workspace: &Workspace,
    writes: &CloudWrites,
    lease: &mut WorkspaceLease,
    merge: &Merge,
    task: &serde_json::Value,
) -> io::Result<()> {
    let mut persisted = task.clone();
    if persisted["pinned"] != true {
        persisted
            .as_object_mut()
            .expect("a task record")
            .shift_remove("pinned");
    }
    append_carried_task(lease, &merge.bot, &persisted)?;
    writes.writable.messages().merge_rows(
        lease,
        &merge.thread,
        &merge.added,
        &[],
        merge.leaf.as_deref(),
    )?;
    let mut state = workspace.state.lock().expect("workspace lock");
    let shown = state.snapshot["bots"]
        .as_array_mut()
        .expect("projected bots")
        .iter_mut()
        .find(|bot| bot["id"] == merge.bot.as_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such bot"))?;
    match writes.writable.stored() {
        Some(mut stored) => {
            let next = stored.with_task(&merge.bot, task)?;
            stored.commit(next, false, shown);
        }
        None => {
            let record = task.as_object().expect("a task record");
            let wired = wired_new_task(record, &shown["modelSelection"]);
            shown["tasks"]
                .as_array_mut()
                .expect("projected tasks")
                .push(wired);
            shown["unread"] = json!(
                shown["tasks"]
                    .as_array()
                    .expect("projected tasks")
                    .iter()
                    .any(counts_as_unread)
            );
        }
    }
    let published = settings(shown);
    let (bots, groups) = (
        state.snapshot["bots"].clone(),
        state.snapshot["groups"].clone(),
    );
    writes.refresh_roster(
        bots.as_array().expect("bots"),
        groups.as_array().expect("groups"),
    );
    workspace.publish(&mut state, published);
    Ok(())
}

/// A room as Node holds it in memory right after `createGroup`: the stored record, its transient `busyBotId` and its tasks.
fn remembered(
    made: &Made,
    task: &serde_json::Map<String, serde_json::Value>,
    floor: bool,
) -> serde_json::Map<String, serde_json::Value> {
    let mut room = serde_json::Map::new();
    for (key, value) in made
        .room
        .iter()
        .filter(|(key, _)| floor || *key != "audienceFloor")
    {
        room.insert(key.clone(), value.clone());
        if key == "createdAt" {
            room.insert("busyBotId".into(), serde_json::Value::Null);
        }
        if key == "section" || (key == "createdAt" && !made.room.contains_key("section")) {
            room.insert("tasks".into(), json!([task]));
        }
    }
    room
}

/// A room the send makes: its department, then the room with its first task, then what open apps are told in the order Node tells it.
fn make_room(
    workspace: &Workspace,
    writes: &CloudWrites,
    lease: &mut WorkspaceLease,
    made: &Made,
) -> io::Result<()> {
    let department = match &made.department {
        Some(name) => register_department(lease, name)?.then_some(name.as_str()),
        None => None,
    };
    add_room(workspace, writes, lease, made, department, true).map(drop)
}

/// `Store.createGroup` for a room whose new `department` is registered already; the room as the apps show it. `again`: the
/// apps are told of it a second time, as Node's callers that change it right after do.
pub(in crate::workspace) fn add_room(
    workspace: &Workspace,
    writes: &CloudWrites,
    lease: &WorkspaceLease,
    made: &Made,
    department: Option<&str>,
    again: bool,
) -> io::Result<serde_json::Value> {
    create_room(lease, &made.room, &made.task)?;
    let wire = |task: &serde_json::Map<String, serde_json::Value>, floor: bool| match writes
        .writable
        .stored()
    {
        Some(stored) => stored.wire_room(&remembered(made, task, floor), Default::default()),
        None => {
            let bots = read_leased_part(lease, Part::Bots)
                .map_err(|cause| io::Error::other(format!("{cause:?}")))?;
            StoredBots::wire_room_among(
                bots.as_array().map_or(&[], Vec::as_slice),
                &remembered(made, task, floor),
                Default::default(),
            )
        }
    };
    let first = wire(&made.untitled, false)?;
    let shown = wire(&made.task, true)?;
    let mut state = workspace.state.lock().expect("workspace lock");
    state.snapshot["groups"]
        .as_array_mut()
        .expect("projected rooms")
        .insert(0, shown.clone());
    let (bots, groups) = (
        state.snapshot["bots"].clone(),
        state.snapshot["groups"].clone(),
    );
    writes.refresh_roster(
        bots.as_array().expect("bots"),
        groups.as_array().expect("groups"),
    );
    if let Some(name) = department {
        state.snapshot["sections"]
            .as_array_mut()
            .expect("projected sections")
            .push(json!(name));
        let sections = state.snapshot["sections"].clone();
        workspace.publish_frame(&mut state, "sections", json!({ "sections": sections }));
    }
    workspace.publish_frame(&mut state, "group", json!({ "group": first }));
    if again {
        workspace.publish_frame(&mut state, "group", json!({ "group": settings(&shown) }));
    }
    Ok(shown)
}

/// A conversation the send adds to a room both sides have: its entry at the end of the room's list first, so its rows never exist
/// without one, then its rows, then one `group` frame, as Node's `patchGroup` sends it before the rows are in.
fn add_room_task(
    workspace: &Workspace,
    writes: &CloudWrites,
    lease: &mut WorkspaceLease,
    merge: &Merge,
    task: &serde_json::Value,
) -> io::Result<()> {
    let mut persisted = task.clone();
    if persisted["pinned"] != true {
        persisted
            .as_object_mut()
            .expect("a task record")
            .shift_remove("pinned");
    }
    append_carried_room_task(lease, &merge.bot, &persisted)?;
    writes.writable.messages().merge_rows(
        lease,
        &merge.thread,
        &merge.added,
        &[],
        merge.leaf.as_deref(),
    )?;
    let mut state = workspace.state.lock().expect("workspace lock");
    let room = state.snapshot["groups"]
        .as_array_mut()
        .expect("projected rooms")
        .iter_mut()
        .find(|room| room["id"] == merge.bot.as_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such room"))?;
    let mut shown = task.clone();
    shown["working"] = json!(false);
    shown["busyBotId"] = serde_json::Value::Null;
    room["tasks"]
        .as_array_mut()
        .expect("projected room tasks")
        .push(shown);
    let announced = settings(room);
    let (bots, groups) = (
        state.snapshot["bots"].clone(),
        state.snapshot["groups"].clone(),
    );
    writes.refresh_roster(
        bots.as_array().expect("bots"),
        groups.as_array().expect("groups"),
    );
    workspace.publish_frame(&mut state, "group", json!({ "group": announced }));
    Ok(())
}

/// A conversation's entry in what open apps are told, changed the way its stored record was.
fn retask(
    writes: &CloudWrites,
    bot: &mut serde_json::Value,
    id: &str,
    thread: &str,
    change: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>) -> bool,
) -> io::Result<()> {
    match writes.writable.stored() {
        Some(mut stored) => {
            let next = stored.reproject(id, thread, change)?.expect("a change");
            stored.commit(next, false, bot);
        }
        None => {
            let task = bot["tasks"]
                .as_array_mut()
                .expect("projected tasks")
                .iter_mut()
                .find(|task| task["threadId"] == thread)
                .and_then(|task| task.as_object_mut())
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such task"))?;
            change(task);
            bot["unread"] = json!(
                bot["tasks"]
                    .as_array()
                    .expect("projected tasks")
                    .iter()
                    .any(counts_as_unread)
            );
        }
    }
    Ok(())
}

/// Rows a send adds to a room's conversation: the room's entry takes their newest times first, so a stop between the two
/// leaves nothing for sending again to miss, then open apps are told of the room.
fn add_to_room(
    workspace: &Workspace,
    writes: &CloudWrites,
    lease: &mut WorkspaceLease,
    merge: &Merge,
) -> io::Result<()> {
    let (updated, ordered) = {
        let state = workspace.state.lock().expect("workspace lock");
        let task = state.snapshot["groups"]
            .as_array()
            .expect("projected rooms")
            .iter()
            .find(|room| room["id"] == merge.bot.as_str())
            .and_then(|room| room["tasks"].as_array())
            .and_then(|tasks| {
                tasks
                    .iter()
                    .find(|task| task["threadId"] == merge.thread.as_str())
            })
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such room task"))?;
        let newest = |key: &str, at: Option<u64>| match (task[key].as_u64(), at) {
            (previous, Some(at)) => Some(previous.map_or(at, |previous| previous.max(at))),
            (previous, None) => previous,
        };
        (
            newest("updatedAt", Some(merge.newest)),
            newest("lastThreadOrderAt", merge.order),
        )
    };
    note_room_thread_activity(lease, &merge.bot, &merge.thread, (updated, ordered))?;
    writes.writable.messages().merge_rows(
        lease,
        &merge.thread,
        &merge.added,
        &merge.relinked,
        merge.leaf.as_deref(),
    )?;
    let page = writes
        .history
        .page(&merge.thread, SNAPSHOT_TAIL, history::Anchor::Latest)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such thread"))?;
    let mut state = workspace.state.lock().expect("workspace lock");
    let room = state.snapshot["groups"]
        .as_array_mut()
        .expect("projected rooms")
        .iter_mut()
        .find(|room| room["id"] == merge.bot.as_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such room"))?;
    let task = room["tasks"]
        .as_array_mut()
        .expect("projected room tasks")
        .iter_mut()
        .find(|task| task["threadId"] == merge.thread.as_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such room task"))?;
    for (key, at) in [("updatedAt", updated), ("lastThreadOrderAt", ordered)] {
        if let Some(at) = at {
            task[key] = json!(at);
        }
    }
    if room["threadId"] == merge.thread.as_str() {
        group_snapshot_page(room, page);
    }
    let shown = settings(room);
    workspace.publish_frame(&mut state, "group", json!({ "group": shown }));
    Ok(())
}

/// Rows a send adds to conversations this server has, or conversations it makes, each whole or not at all, then what open apps are told.
pub(in crate::workspace) fn apply(
    workspace: &Workspace,
    writes: &CloudWrites,
    lease: &mut WorkspaceLease,
    merges: &[Merge],
) -> io::Result<()> {
    for merge in merges {
        if let Some(made) = &merge.made {
            make_room(workspace, writes, lease, made)?;
            if merge.added.is_empty() {
                continue;
            }
        }
        if merge.room {
            match &merge.task {
                Some(task) => add_room_task(workspace, writes, lease, merge, task)?,
                None => add_to_room(workspace, writes, lease, merge)?,
            }
            continue;
        }
        if let Some(task) = &merge.task {
            add_task(workspace, writes, lease, merge, task)?;
            continue;
        }
        note_bot_thread_activity(
            lease,
            &merge.bot,
            &merge.thread,
            (merge.newest, merge.order),
            merge.outside,
        )?;
        writes.writable.messages().merge_rows(
            lease,
            &merge.thread,
            &merge.added,
            &merge.relinked,
            merge.leaf.as_deref(),
        )?;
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
            if merge.outside {
                task.insert("outside".into(), json!(true));
            }
            true
        };
        retask(writes, bot, &merge.bot, &merge.thread, note)?;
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

/// Rows the owner's own session marks as theirs: each replaced where it is stored, then open apps are told of each in turn.
pub(in crate::workspace) fn stamp(
    workspace: &Workspace,
    writes: &CloudWrites,
    lease: &WorkspaceLease,
    rows: &[(String, serde_json::Value)],
) -> io::Result<()> {
    writes.writable.messages().replace_rows(lease, rows)?;
    let mut state = workspace.state.lock().expect("workspace lock");
    for (thread, row) in rows {
        for owners in ["bots", "groups"] {
            if let Some(shown) = state.snapshot[owners]
                .as_array_mut()
                .expect("projected owners")
                .iter_mut()
                .filter(|owner| owner["threadId"] == thread.as_str())
                .filter_map(|owner| owner["messages"].as_array_mut())
                .flatten()
                .find(|shown| shown["id"] == row["id"])
            {
                *shown = row.clone();
            }
        }
        workspace.publish_frame(
            &mut state,
            "message.patch",
            json!({"threadId": thread, "message": row}),
        );
    }
    Ok(())
}

/// Settings a conversation lacks, taken from the sender's: each saved, then open apps are told of it.
pub(in crate::workspace) fn adopt(
    workspace: &Workspace,
    writes: &CloudWrites,
    lease: &WorkspaceLease,
    adoptions: &[omb_backend::cloud_send::settings::Adoption],
) -> io::Result<()> {
    for one in adoptions {
        if one.room {
            let announce = |change: &dyn Fn(&mut serde_json::Value)| -> io::Result<()> {
                let mut state = workspace.state.lock().expect("workspace lock");
                let room = state.snapshot["groups"]
                    .as_array_mut()
                    .expect("projected rooms")
                    .iter_mut()
                    .find(|room| room["id"] == one.bot.as_str())
                    .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such room"))?;
                change(room);
                let shown = settings(room);
                workspace.publish_frame(&mut state, "group", json!({ "group": shown }));
                Ok(())
            };
            if let Some(minutes) = one.turn_timeout {
                adopt_room_turn_timeout(lease, &one.bot, &one.thread, minutes)?;
                announce(&|room| {
                    if let Some(task) = room["tasks"].as_array_mut().and_then(|tasks| {
                        tasks
                            .iter_mut()
                            .find(|task| task["threadId"] == one.thread.as_str())
                    }) {
                        task["turnTimeoutMinutes"] = json!(minutes);
                    }
                })?;
            }
            if let Some(floor) = &one.audience_floor {
                adopt_room_audience_floor(lease, &one.bot, floor)?;
                announce(&|room| room["audienceFloor"] = floor.clone())?;
            }
            continue;
        }
        adopt_task_settings(
            lease,
            &one.bot,
            &one.thread,
            one.project.as_deref(),
            one.model.as_ref(),
            one.approval.as_deref(),
            one.snooze.as_ref(),
        )?;
        let mut state = workspace.state.lock().expect("workspace lock");
        let bot = state.snapshot["bots"]
            .as_array_mut()
            .expect("projected bots")
            .iter_mut()
            .find(|bot| bot["id"] == one.bot.as_str())
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such bot"))?;
        let routine = |task: &serde_json::Map<String, serde_json::Value>| {
            task.get("routineRunId")
                .is_some_and(|id| id != &serde_json::Value::Null && id != "")
        };
        retask(writes, bot, &one.bot, &one.thread, |task| {
            if let Some(project) = &one.project {
                task.insert("projectId".into(), json!(project));
            }
            if let Some(model) = &one.model {
                task.insert("modelSelection".into(), model.clone());
            }
            if let Some(mode) = &one.approval {
                task.insert("approvalMode".into(), json!(mode));
                task.insert("autoApprove".into(), json!(mode == "auto"));
            }
            if let Some(at) = &one.snooze {
                task.insert("snoozedUntil".into(), at.clone());
            }
            if routine(task) {
                task.insert("unread".into(), json!(false));
            }
            true
        })?;
        let shown = settings(bot);
        workspace.publish(&mut state, shown);
    }
    Ok(())
}

/// The fields of a moved bot's own record set or taken away: saved in one step, then open apps are told of the bot.
pub(in crate::workspace) fn bot_fields(
    workspace: &Workspace,
    writes: &CloudWrites,
    lease: &WorkspaceLease,
    bot: &str,
    thread: &str,
    patch: &[(&'static str, Option<serde_json::Value>)],
) -> io::Result<()> {
    let mut state = workspace.state.lock().expect("workspace lock");
    let shown = state.snapshot["bots"]
        .as_array_mut()
        .expect("projected bots")
        .iter_mut()
        .find(|shown| shown["id"] == bot)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such bot"))?;
    match writes.writable.stored() {
        Some(mut stored) => {
            let next = stored.with_fields(bot, patch)?;
            omb_backend::registry::patch_bot_fields(lease, bot, thread, patch)?;
            stored.commit(next, false, shown);
        }
        None => {
            omb_backend::registry::patch_bot_fields(lease, bot, thread, patch)?;
            let fields = shown.as_object_mut().expect("a projected bot");
            for (key, value) in patch.iter().filter(|(key, _)| *key != "assignedSkills") {
                match value {
                    Some(value) => {
                        fields.insert((*key).to_owned(), value.clone());
                    }
                    None => {
                        fields.shift_remove(*key);
                    }
                }
            }
        }
    }
    let published = settings(shown);
    let (bots, groups) = (
        state.snapshot["bots"].clone(),
        state.snapshot["groups"].clone(),
    );
    writes.refresh_roster(
        bots.as_array().expect("bots"),
        groups.as_array().expect("groups"),
    );
    workspace.publish(&mut state, published);
    Ok(())
}
