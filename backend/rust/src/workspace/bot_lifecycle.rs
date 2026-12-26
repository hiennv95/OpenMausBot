use super::{
    claude_dispatch::Dispatch,
    writable::{ConversationWrites, error},
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::delete,
};
use serde_json::{Value, json};

#[derive(Clone)]
struct DeleteState {
    writes: ConversationWrites,
    dispatch: Option<Dispatch>,
}

pub(super) fn router(writes: ConversationWrites, dispatch: Option<Dispatch>) -> Router {
    Router::new()
        .route("/api/bots/{id}", delete(remove))
        .with_state(DeleteState { writes, dispatch })
}

async fn remove(
    State(state): State<DeleteState>,
    headers: HeaderMap,
    Path(bot): Path<String>,
) -> Response {
    if let Err(refusal) = state.writes.app.desktop.authorize_write(&headers) {
        return crate::protocol::refusal_response(refusal);
    }
    let record = {
        let snapshot = state
            .writes
            .app
            .workspace
            .state
            .lock()
            .expect("workspace lock");
        snapshot.snapshot["bots"]
            .as_array()
            .expect("projected bots")
            .iter()
            .find(|record| record["id"] == bot)
            .cloned()
    };
    let Some(record) = record else {
        return error(StatusCode::NOT_FOUND, "no such bot");
    };
    let name = record["name"].as_str().unwrap_or("");
    if record["defaultBot"].as_bool() == Some(true) || record["defaultBot"].is_object() {
        return (StatusCode::CONFLICT, Json(json!({"error": format!("{name} can't be deleted or archived. To take it off the sidebar, choose Hide in its menu, or turn off \"Show {name} in the sidebar\" in Settings → General.")}))).into_response();
    }
    if record["home"].is_object() {
        return (StatusCode::CONFLICT, Json(json!({"error": format!("{name} lives on {}: its turns run there, not here.", record["home"]["placeName"].as_str().unwrap_or(""))}))).into_response();
    }
    let Some(slot) = state.writes.slot() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let task_threads: Vec<String> = std::iter::once(&record["threadId"])
        .chain(
            record["tasks"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|task| &task["threadId"]),
        )
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    if let Some(dispatch) = &state.dispatch
        && !dispatch.stop_bot(&state.writes, &bot, &task_threads).await
    {
        dispatch.deleted(&bot);
        return error(StatusCode::SERVICE_UNAVAILABLE, "Could not stop Claude");
    }
    let dispatch = state.dispatch.clone();
    let deleted = bot.clone();
    let result = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let mut held = state.writes.writable.lease.blocking_lock();
        let directory = held.directory().to_owned();
        let threads: std::collections::HashSet<String> = std::iter::once(&record["threadId"])
            .chain(
                record["tasks"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|task| &task["threadId"]),
            )
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        omb_backend::registry::delete_bot(&mut held, &bot)?;
        state.writes.writable.messages().delete_bot_data(
            &held,
            &bot,
            &threads.iter().cloned().collect::<Vec<_>>(),
        )?;
        for thread in &threads {
            for file in [
                format!("messages-{thread}.json"),
                format!("messages-{thread}.json.imported"),
                format!("events/{thread}.ndjson"),
                format!("native/{thread}.ndjson"),
            ] {
                let _ = std::fs::remove_file(directory.join(file));
            }
        }
        state
            .writes
            .app
            .workspace
            .coordinator
            .forget_files(&directory, &bot);
        #[cfg(all(unix, feature = "data"))]
        if let Some(close) = state.writes.app.workspace.before_bot_files_removed.get() {
            close(&bot);
        }
        for folder in ["workspaces", "skill-state", "bots"] {
            let _ = std::fs::remove_dir_all(directory.join(folder).join(&bot));
        }
        let _ = std::fs::remove_file(
            directory
                .join("memory-journal")
                .join(format!("{bot}.ndjson")),
        );
        let widgets = match super::home_widgets::remove_for_bot(&held, &bot) {
            Ok(widgets) => widgets,
            Err(cause) => {
                eprintln!("home widgets could not forget a deleted bot: {cause}");
                Vec::new()
            }
        };
        let mut snapshot = state
            .writes
            .app
            .workspace
            .state
            .lock()
            .expect("workspace lock");
        snapshot.snapshot["bots"]
            .as_array_mut()
            .expect("projected bots")
            .retain(|record| record["id"] != bot);
        let changed: Vec<_> = snapshot.snapshot["groups"]
            .as_array_mut()
            .expect("projected groups")
            .iter_mut()
            .filter_map(|group| {
                omb_backend::registry::prune_bot_from_group(group, &bot).then(|| group.clone())
            })
            .collect();
        state.writes.refresh_roster(
            snapshot.snapshot["bots"]
                .as_array()
                .expect("projected bots"),
            snapshot.snapshot["groups"]
                .as_array()
                .expect("projected groups"),
        );
        state.writes.app.workspace.publish_frame(
            &mut snapshot,
            "bot.deleted",
            json!({"botId": bot}),
        );
        for id in widgets {
            state.writes.app.workspace.publish_frame(
                &mut snapshot,
                "home-widget.deleted",
                json!({"id": id}),
            );
        }
        for group in changed {
            state.writes.app.workspace.publish_frame(
                &mut snapshot,
                "group",
                json!({"group": group}),
            );
        }
        drop(snapshot);
        #[cfg(unix)]
        if let Err(cause) = super::bot_pause::forget(&held, &state.writes.app.workspace, &bot) {
            eprintln!("bot pause state could not forget a deleted bot: {cause}");
        }
        Ok::<_, std::io::Error>(())
    })
    .await;
    if let Some(dispatch) = dispatch {
        dispatch.deleted(&deleted);
    }
    match result {
        Ok(Ok(())) => Json(json!({"ok": true})).into_response(),
        _ => error(StatusCode::INTERNAL_SERVER_ERROR, "Could not delete bot"),
    }
}
