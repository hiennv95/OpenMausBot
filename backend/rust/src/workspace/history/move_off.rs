//! Switching a bot's app events, waits and calls in their stores, with no runner here: what pinned Node leaves in each
//! file when it switches one off or back on (server/app-triggers.ts, waits.ts, calendar-calls.ts, move-freeze.ts).
//! A form of a store that is not written the same way here is "cannot", and nothing of it is changed.

use super::{MessageWriter, message_row, sql, update_message};
use crate::workspace::{Workspace, folder, now_ms};
use omb_backend::calendar_calls::{Calls, FILE as CALLS_FILE};
use omb_backend::routines::store::ROUTINES_FILE;
use omb_backend::workspace_lease::WorkspaceLease;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::io;

const TRIGGERS: &str = "app-triggers.json";
const TRIGGER_EVENTS: &str = "app-triggers-events.json";
const WAITS: &str = "waits.json";
const WAIT_EVENTS: &str = "waits-events.json";
const MAX: usize = 4 * 1024 * 1024;

fn read(lease: &WorkspaceLease, name: &str) -> io::Result<Option<Vec<u8>>> {
    match folder::read(&lease.open_root()?, name, MAX) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// A versioned store with no event side file: `None` where it is one this server does not rewrite, `Some(None)` where
/// there is none.
fn store(lease: &WorkspaceLease, name: &str, side: &str) -> io::Result<Option<Option<Value>>> {
    if read(lease, side)?.is_some() {
        return Ok(None);
    }
    let Some(bytes) = read(lease, name)? else {
        return Ok(Some(None));
    };
    let file = omb_backend::json_input::from_slice::<Value>(&bytes).ok();
    Ok(file.filter(|file| file["version"] == 1).map(Some))
}

fn rows_hold(rows: &[Value], texts: &[&str], numbers: &[&str]) -> bool {
    rows.iter().all(|row| {
        texts.iter().all(|key| row[*key].is_string())
            && numbers.iter().all(|key| row[*key].is_number())
    })
}

/// Every app event automation, or `None` where the store is one this server does not rewrite.
pub(super) fn app_events(lease: &WorkspaceLease) -> io::Result<Option<Vec<Value>>> {
    let Some(file) = store(lease, TRIGGERS, TRIGGER_EVENTS)? else {
        return Ok(None);
    };
    let Some(file) = file else {
        return Ok(Some(Vec::new()));
    };
    Ok(file["triggers"]
        .as_array()
        .filter(|rows| {
            rows_hold(rows, &["id", "botId", "name"], &[])
                && rows
                    .iter()
                    .all(|row| row["enabled"].is_boolean() && row["remote"].is_object())
        })
        .cloned())
}

/// Whether this app event can be switched here: the service holds no copy of it to be told, and no run of it waits.
pub(super) fn app_event_switches(
    lease: &WorkspaceLease,
    trigger: &Value,
    on: bool,
) -> io::Result<bool> {
    if !trigger["remote"]["triggerId"].is_null() {
        return Ok(false);
    }
    if on {
        return Ok(true);
    }
    let Some(bytes) = read(lease, ROUTINES_FILE)? else {
        return Ok(true);
    };
    let Ok(file) = omb_backend::json_input::from_slice::<Value>(&bytes) else {
        return Ok(false);
    };
    let id = trigger["id"].as_str().unwrap_or_default();
    Ok(!file["runs"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|run| run["status"] == "queued" && run.to_string().contains(id)))
}

/// `appEvents.update(id, { enabled })`; one that is gone is done. False: nothing was written.
pub(super) fn switch_app_event(lease: &WorkspaceLease, id: &str, on: bool) -> io::Result<bool> {
    let Some(rows) = app_events(lease)? else {
        return Ok(false);
    };
    let Some(at) = rows.iter().position(|row| row["id"] == id) else {
        return Ok(true);
    };
    if !app_event_switches(lease, &rows[at], on)? {
        return Ok(false);
    }
    let Some(Some(mut file)) = store(lease, TRIGGERS, TRIGGER_EVENTS)? else {
        return Ok(false);
    };
    file["triggers"][at]["enabled"] = json!(on);
    file["triggers"][at]["updatedAt"] = json!(now_ms()?);
    folder::write_private_atomic(
        &lease.open_root()?,
        TRIGGERS,
        ".app-triggers.json.",
        omb_backend::webhooks::js_json::pretty(&file).as_bytes(),
    )?;
    Ok(true)
}

/// Every stored wait, or `None` where the store is one this server does not rewrite.
pub(super) fn waits(lease: &WorkspaceLease) -> io::Result<Option<Vec<Value>>> {
    let Some(file) = store(lease, WAITS, WAIT_EVENTS)? else {
        return Ok(None);
    };
    let Some(file) = file else {
        return Ok(Some(Vec::new()));
    };
    Ok(file["waits"]
        .as_array()
        .filter(|rows| {
            rows_hold(
                rows,
                &["id", "botId", "threadId", "label"],
                &["createdAt", "expiresAt", "nextCheckAt", "errors"],
            ) && rows.iter().all(|row| row["condition"]["kind"].is_string())
        })
        .cloned())
}

/// Whether a wait that is cancelled here has nothing to write that this server cannot: its card needs the conversation.
pub(super) fn waits_cancel(workspace: &Workspace, waits: &[&Value]) -> bool {
    workspace.writes.get().is_some() || waits.iter().all(|wait| wait["cardMessageId"].is_null())
}

/// `waits.cancel` of each wait `gone` picks: out of the store, and its card says so. False: nothing was written.
pub(super) fn cancel_waits(
    workspace: &Workspace,
    lease: &WorkspaceLease,
    gone: &dyn Fn(&Value) -> bool,
) -> io::Result<bool> {
    let Some(rows) = waits(lease)? else {
        return Ok(false);
    };
    let (cancelled, kept): (Vec<Value>, Vec<Value>) = rows.into_iter().partition(|row| gone(row));
    if cancelled.is_empty() {
        return Ok(true);
    }
    if !waits_cancel(workspace, &cancelled.iter().collect::<Vec<_>>()) {
        return Ok(false);
    }
    folder::write_private_atomic(
        &lease.open_root()?,
        WAITS,
        ".waits.json.",
        &serde_json::to_vec(&json!({"version": 1, "waits": kept}))?,
    )?;
    for wait in cancelled {
        if let (Some(writes), Some(thread), Some(message)) = (
            workspace.writes.get(),
            wait["threadId"].as_str(),
            wait["cardMessageId"].as_str(),
        ) {
            settle_card(workspace, &writes.writable.messages, lease, thread, message)?;
        }
    }
    Ok(true)
}

fn settle_card(
    workspace: &Workspace,
    messages: &MessageWriter,
    lease: &WorkspaceLease,
    thread: &str,
    id: &str,
) -> io::Result<()> {
    let settled = messages.write(lease, |tx| {
        let there = sql(tx
            .query_row(
                "SELECT 1 FROM messages WHERE thread_id = ?1 AND id = ?2",
                params![thread, id],
                |_| Ok(()),
            )
            .optional())?;
        if there.is_none() {
            return Ok(None);
        }
        let mut row = message_row(tx, thread, id)?;
        if !row["card"]["waitRequest"].is_object()
            || !row["card"]["waitRequest"]["settled"].is_null()
        {
            return Ok(None);
        }
        row["card"]["undone"] = json!(true);
        row["card"]["waitRequest"]["settled"] = json!("cancelled");
        update_message(tx, thread, &row)?;
        Ok(Some(row))
    })?;
    let Some(row) = settled else {
        return Ok(());
    };
    let mut state = workspace.state.lock().expect("workspace lock");
    for bot in state.snapshot["bots"]
        .as_array_mut()
        .into_iter()
        .flatten()
        .filter(|bot| bot["threadId"] == thread)
    {
        for shown in bot["messages"].as_array_mut().into_iter().flatten() {
            if shown["id"] == id {
                *shown = row.clone();
            }
        }
    }
    workspace.publish_frame(
        &mut state,
        "message.patch",
        json!({"threadId": thread, "message": row}),
    );
    Ok(())
}

/// `switchAutomationsOff`: every automation here that is on, or those of `only` (which names no wait), switched off.
/// The keys switched, in Node's order; `None` where one of them cannot be switched here, and then nothing is changed.
pub(super) fn switch_off(
    workspace: &Workspace,
    lease: &WorkspaceLease,
    only: Option<&std::collections::HashSet<String>>,
) -> io::Result<Option<Vec<String>>> {
    use crate::workspace::history::cloud_send::automations::{self, Switched};
    lease.ensure_current()?;
    let wanted = |key: &str| only.is_none_or(|only| only.contains(key));
    let Some(held) = automations::read(&lease.open_root()?)? else {
        return Ok(None);
    };
    let (mut routines, mut webhooks) = (Vec::new(), Vec::new());
    for one in automations::switches(&held, None) {
        let Some(key) = one["key"].as_str() else {
            return Ok(None);
        };
        if one["on"] == true && wanted(key) {
            if key.starts_with("routine:") {
                routines.push(key.to_owned());
            } else {
                webhooks.push(key.to_owned());
            }
        }
    }
    let now = now_ms()? as f64;
    let text = read(lease, CALLS_FILE)?.map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
    let (mut calls, _) = Calls::load(text.as_deref(), now, &jiff::tz::TimeZone::system());
    let due: Vec<String> = calls
        .list()
        .as_array()
        .into_iter()
        .flatten()
        .filter(|call| !call["nextRunAt"].is_null())
        .filter_map(|call| call["id"].as_str())
        .filter(|id| wanted(&format!("call:{id}")))
        .map(str::to_owned)
        .collect();
    let Some(events) = app_events(lease)? else {
        return Ok(None);
    };
    let mut triggers = Vec::new();
    for trigger in &events {
        let id = trigger["id"].as_str().unwrap_or_default();
        if trigger["enabled"] == true && wanted(&format!("app-event:{id}")) {
            if !app_event_switches(lease, trigger, false)? {
                return Ok(None);
            }
            triggers.push(id.to_owned());
        }
    }
    let waiting = match only {
        Some(_) => Vec::new(),
        None => match waits(lease)? {
            Some(rows) if waits_cancel(workspace, &rows.iter().collect::<Vec<_>>()) => rows,
            _ => return Ok(None),
        },
    };

    let mut off = Vec::new();
    for key in routines {
        if matches!(automations::switch(lease, &key, false)?, Switched::Done) {
            off.push(key);
        }
    }
    if !due.is_empty() {
        for id in &due {
            calls.switch_off(id, now);
        }
        folder::write_private_atomic(
            &lease.open_root()?,
            CALLS_FILE,
            ".calendar-calls.json.",
            calls.file_text().as_bytes(),
        )?;
        off.extend(due.iter().map(|id| format!("call:{id}")));
    }
    for key in webhooks {
        if matches!(automations::switch(lease, &key, false)?, Switched::Done) {
            off.push(key);
        }
    }
    for id in triggers {
        if switch_app_event(lease, &id, false)? {
            off.push(format!("app-event:{id}"));
        }
    }
    if !waiting.is_empty() && cancel_waits(workspace, lease, &|_| true)? {
        off.extend(
            waiting
                .iter()
                .filter_map(|wait| wait["id"].as_str())
                .map(|id| format!("wait:{id}")),
        );
    }
    Ok(Some(off))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_app_event_is_switched_only_where_the_service_holds_nothing_and_no_run_waits() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(TRIGGERS);
        let row = |id: &str, remote: Value| json!({"id": id, "botId": "b", "name": "n", "enabled": true, "remote": remote});
        std::fs::write(
            &file,
            json!({"version": 1, "triggers": [
                row("free", json!({"state": "pending"})),
                row("held", json!({"state": "active", "triggerId": "t"})),
            ]})
            .to_string(),
        )
        .unwrap();
        let lease = WorkspaceLease::acquire(dir.path()).unwrap();
        let before = std::fs::read(&file).unwrap();
        assert!(!switch_app_event(&lease, "held", false).unwrap());
        assert_eq!(std::fs::read(&file).unwrap(), before);
        assert!(switch_app_event(&lease, "free", false).unwrap());
        assert_eq!(
            app_events(&lease).unwrap().unwrap()[0]["enabled"],
            json!(false)
        );
        std::fs::write(
            dir.path().join(ROUTINES_FILE),
            r#"{"runs":[{"status":"queued","webhookId":"app:free"}]}"#,
        )
        .unwrap();
        assert!(!switch_app_event(&lease, "free", false).unwrap());
        std::fs::write(dir.path().join(TRIGGER_EVENTS), "{}").unwrap();
        assert!(app_events(&lease).unwrap().is_none());
    }
}
