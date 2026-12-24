use std::sync::Weak;

use omb_backend::harness_mcp::coordinate::Call;
use omb_backend::harness_mcp::files::Staged;
use omb_backend::harness_mcp::{Answered, AttachSource, Calling, HandoffSource, StagedAnswer};
use serde_json::json;

use super::Workspace;
use super::snapshot_cache::Snapshot;

const NOT_ROOMS: &str = "not ported to the Rust backend: coordinate_bots in a room (this backend runs no bot turns in rooms, and its work record has no room destination)";

pub(crate) struct WorkspaceHandoffs {
    pub workspace: Weak<Workspace>,
}

impl WorkspaceHandoffs {
    fn read<T>(&self, read: impl FnOnce(&Snapshot) -> T) -> Option<T> {
        let workspace = self.workspace.upgrade()?;
        let state = workspace.state.lock().expect("workspace lock");
        Some(read(&state.snapshot))
    }
}

impl AttachSource for WorkspaceHandoffs {
    fn attach<'a>(
        &'a self,
        calling: Calling,
        path: String,
        name: Option<String>,
        active: &'a (dyn Fn() -> bool + Send + Sync),
    ) -> Answered<'a> {
        Box::pin(async move {
            let Some(workspace) = self.workspace.upgrade() else {
                return (
                    409,
                    json!({"error": "The workspace is closing, so nothing was attached"}),
                );
            };
            workspace
                .coordinator
                .clone()
                .attach(calling, path, name, active)
                .await
        })
    }
}

impl HandoffSource for WorkspaceHandoffs {
    fn stage_files(&self, calling: &Calling, call: &Call) -> StagedAnswer<'_> {
        let (calling, call) = (calling.clone(), call.clone());
        Box::pin(async move {
            let Some(workspace) = self.workspace.upgrade() else {
                return Err((
                    409,
                    json!({"error": "The workspace is closing, so nothing was sent"}),
                ));
            };
            workspace
                .coordinator
                .clone()
                .stage_files(&calling, &call)
                .await
        })
    }

    fn settle_files(
        &self,
        calling: &Calling,
        staged: Staged,
        result: (u16, serde_json::Value),
    ) -> Answered<'_> {
        let calling = calling.clone();
        Box::pin(async move {
            let Some(workspace) = self.workspace.upgrade() else {
                return result;
            };
            workspace
                .coordinator
                .clone()
                .settle_files(&calling, staged, result)
                .await
        })
    }

    fn source_problem(&self, calling: &Calling) -> Option<String> {
        self.read(|snapshot| {
            let groups = snapshot["groups"].as_array().into_iter().flatten();
            if groups
                .clone()
                .any(|group| group["threadId"] == calling.thread_id.as_str())
            {
                return Some(NOT_ROOMS.to_owned());
            }
            let bots = snapshot["bots"].as_array().into_iter().flatten();
            let bot = bots
                .clone()
                .find(|bot| bot["id"] == calling.bot_id.as_str() && bot["hidden"] != true);
            let Some(bot) = bot else {
                return Some("The addressed agent no longer exists".to_owned());
            };
            let has = bot["tasks"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|task| task["threadId"] == calling.thread_id.as_str());
            (!has).then(|| "Destination bot task no longer exists".to_owned())
        })
        .unwrap_or_else(|| Some("The workspace is closing, so nothing was sent".to_owned()))
    }

    fn room_problem(&self, _calling: &Calling, group_id: Option<&str>) -> Option<(u16, String)> {
        let id = group_id?;
        let found = self.read(|snapshot| {
            snapshot["groups"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|group| group["id"] == id)
        });
        Some(if found == Some(true) {
            (409, NOT_ROOMS.to_owned())
        } else {
            (404, "No such room; use list_room_targets.".to_owned())
        })
    }

    fn coordinate(&self, calling: Calling, call: Call, targets: Vec<String>) -> Answered<'_> {
        Box::pin(async move {
            let Some(workspace) = self.workspace.upgrade() else {
                return (
                    409,
                    json!({"error": "The workspace is closing, so nothing was sent"}),
                );
            };
            workspace
                .coordinator
                .clone()
                .coordinate(calling, call, targets)
                .await
        })
    }

    fn assignment_status<'a>(
        &'a self,
        calling: Calling,
        id: String,
        wait_ms: u64,
        active: &'a (dyn Fn() -> bool + Send + Sync),
    ) -> Answered<'a> {
        Box::pin(async move {
            let Some(workspace) = self.workspace.upgrade() else {
                return (503, json!({"error": "The workspace is closing"}));
            };
            workspace
                .coordinator
                .clone()
                .assignment_status(calling, id, wait_ms, active)
                .await
        })
    }
}
