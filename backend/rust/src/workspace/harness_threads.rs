use std::sync::Weak;

use omb_backend::harness_mcp::{Answered, Calling, ThreadCall, ThreadSource};
use serde_json::{Value, json};

use super::Workspace;

const NOT_ROOMS: &str = "not ported to the Rust backend: a thread tool in a room (this backend runs no bot turns in rooms)";

pub(crate) struct WorkspaceThreads {
    pub workspace: Weak<Workspace>,
}

impl ThreadSource for WorkspaceThreads {
    /// `ownsThread`, and in a room the refusal this backend gives instead of a room's own rules.
    fn refusal(&self, calling: &Calling, _call: &ThreadCall) -> Option<(u16, Value)> {
        let Some(workspace) = self.workspace.upgrade() else {
            return Some((503, json!({"error": "The workspace is closing"})));
        };
        let state = workspace.state.lock().expect("workspace lock");
        let holds = |owner: &Value| {
            owner["threadId"] == calling.thread_id.as_str()
                || owner["tasks"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|task| task["threadId"] == calling.thread_id.as_str())
        };
        let list = |key: &str| state.snapshot[key].as_array().into_iter().flatten();
        if list("bots").any(|bot| bot["id"] == calling.bot_id.as_str() && holds(bot)) {
            return None;
        }
        if list("groups").any(|room| {
            holds(room)
                && room["memberIds"]
                    .as_array()
                    .is_some_and(|ids| ids.iter().any(|id| id == calling.bot_id.as_str()))
        }) {
            return Some((501, json!({"error": NOT_ROOMS})));
        }
        Some((
            403,
            json!({"error": "source conversation does not belong to sender"}),
        ))
    }

    fn answer(&self, calling: Calling, call: ThreadCall, body: Value) -> Answered<'_> {
        Box::pin(async move {
            let Some(workspace) = self.workspace.upgrade() else {
                return (503, json!({"error": "The workspace is closing"}));
            };
            workspace
                .coordinator
                .clone()
                .thread_call(calling, call, body)
                .await
        })
    }
}
