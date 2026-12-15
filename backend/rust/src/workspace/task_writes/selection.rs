use super::settings;
use crate::workspace::projection::{MainProjection, is_open};
use axum::http::StatusCode;
use omb_backend::registry::set_bot_main_thread;
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Value, json};

pub(super) fn choose_main(
    lease: &WorkspaceLease,
    bot: &mut Value,
    id: &str,
    choice: Option<&str>,
) -> Result<Value, (StatusCode, &'static str)> {
    if choice.is_some_and(|id| {
        !bot["tasks"]
            .as_array()
            .expect("projected tasks")
            .iter()
            .any(|task| task["threadId"] == id && is_open(task))
    }) {
        return Err(INVALID_MAIN);
    }
    let active = bot["threadId"].as_str().expect("selected thread");
    let Some(plan) = MainProjection::read(lease, id, active, |record, _| {
        record.remove("mainThreadKept");
        if let Some(thread) = choice {
            record.insert("mainThreadChoice".into(), json!(thread));
        } else {
            record.remove("mainThreadChoice");
        }
        Some(())
    }) else {
        return Err(MAIN_SAVE_FAILED);
    };
    if let Err(cause) = set_bot_main_thread(lease, id, choice) {
        eprintln!("fixture main conversation save failed: {cause}");
        return Err(MAIN_SAVE_FAILED);
    }
    plan.apply(bot);
    Ok(settings(bot))
}

pub(super) const INVALID_MAIN: (StatusCode, &str) = (
    StatusCode::BAD_REQUEST,
    "mainThreadChoice must be one of this bot's conversations",
);

const MAIN_SAVE_FAILED: (StatusCode, &str) = (
    StatusCode::INTERNAL_SERVER_ERROR,
    "couldn't change the main conversation",
);
