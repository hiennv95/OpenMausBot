use super::{ShareWrites, error, template::read_config};
use crate::{
    botmrr::export::{Bot, Draft},
    protocol,
};
use axum::{
    Json,
    body::Bytes,
    extract::{FromRequest, Path, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use omb_backend::template_privacy::TemplatePrivacy;
use serde::Deserialize;
use serde_json::json;
use std::{
    io,
    path::{Path as FsPath, PathBuf},
    process::Command,
    sync::OnceLock,
};
use tokio::sync::{Semaphore, SemaphorePermit};

mod disk;

static RESPONSES: Semaphore = Semaphore::const_new(2);

struct DraftBody {
    bytes: Vec<u8>,
    _slot: SemaphorePermit<'static>,
}

impl AsRef<[u8]> for DraftBody {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Target {
    bot_id: Option<String>,
    department: Option<String>,
}

#[derive(Deserialize)]
struct Config {
    profile: Option<Profile>,
}

#[derive(Deserialize)]
struct Profile {
    name: Option<String>,
}

fn has_routine(root: &FsPath, bot_id: &str) -> bool {
    let path = root.join("routines.json");
    match path.symlink_metadata() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return false,
        Ok(details) if details.is_file() => {}
        _ => return true,
    }
    let Ok(text) = std::fs::read_to_string(&path) else {
        return true;
    };
    let Ok(file) = serde_json::from_str::<serde_json::Value>(&text) else {
        return true;
    };
    let Some(routines) = file.get("routines").and_then(serde_json::Value::as_array) else {
        return true;
    };
    routines.iter().any(|routine| routine["botId"] == bot_id)
}

fn absent(root: &FsPath, name: &str) -> bool {
    root.join(name)
        .symlink_metadata()
        .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
}

fn account_name() -> Option<&'static str> {
    static NAME: OnceLock<Option<String>> = OnceLock::new();
    NAME.get_or_init(|| {
        let output = Command::new("/usr/bin/id")
            .arg("-un")
            .env_clear()
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        Some(String::from_utf8(output.stdout).ok()?.trim().to_owned())
    })
    .as_deref()
}

pub(super) async fn create(State(writes): State<ShareWrites>, request: Request) -> Response {
    if let Err(refusal) = writes
        .app
        .desktop
        .authorize_fixture_write(request.headers())
    {
        return protocol::refusal_response(refusal);
    }
    let Ok(Json(target)) = Json::<Target>::from_request(request, &()).await else {
        return error(
            StatusCode::BAD_REQUEST,
            "Choose a bot or department to share.",
        );
    };
    let Some(bot_id) = target.bot_id else {
        if target
            .department
            .is_some_and(|department| !department.trim().is_empty())
        {
            return error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "This fixture only exports a single installed bot.",
            );
        }
        return error(StatusCode::BAD_REQUEST, "Choose a department to share.");
    };
    let Ok(slot) = writes.pending.clone().try_acquire_owned() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "workspace write in progress",
        );
    };
    let lease = writes.lease.lock_owned().await;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let bot = {
            let state = writes.app.workspace.state.lock().expect("workspace lock");
            let bots = state.snapshot["bots"].as_array().expect("projected bots");
            let Some(bot) = bots.iter().find(|bot| bot["id"] == bot_id) else {
                return error(StatusCode::NOT_FOUND, "That bot no longer exists.");
            };
            Bot::deserialize(bot)
        };
        let Ok(bot) = bot else {
            return error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "This fixture only exports a single installed bot.",
            );
        };
        let root = lease.directory();
        if has_routine(root, &bot_id)
            || !absent(root, &format!("skill-state/{bot_id}"))
            || !absent(root, &format!("workspaces/{bot_id}/skills"))
        {
            return error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "This fixture does not export skills or routines.",
            );
        }
        let Ok(config) = read_config::<Config>(root) else {
            return error(
                StatusCode::SERVICE_UNAVAILABLE,
                "The fixture has no readable configuration.",
            );
        };
        let Some(account) = account_name() else {
            return error(
                StatusCode::SERVICE_UNAVAILABLE,
                "The fixture cannot determine the local account.",
            );
        };
        let profile = config
            .profile
            .as_ref()
            .and_then(|profile| profile.name.as_deref());
        let privacy = TemplatePrivacy::new(
            [Some(account), profile].into_iter().flatten(),
            profile.unwrap_or_default(),
            &[],
        );
        let Ok(drafts) = disk::Drafts::open(&lease, true) else {
            return error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Template storage is unavailable.",
            );
        };
        let id = match drafts.existing_id(&bot_id) {
            Ok(id) => id.unwrap_or_else(Draft::new_id),
            Err(cause) if cause.kind() == io::ErrorKind::AlreadyExists => {
                return error(
                    StatusCode::CONFLICT,
                    "This fixture cannot replace an upstream template.",
                );
            }
            Err(_) => {
                return error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Template storage is unavailable.",
                );
            }
        };
        let draft = match bot.export(id, privacy) {
            Ok(draft) => draft,
            Err(refusal) => return protocol::template_refusal(refusal),
        };
        if drafts.save(&bot_id, &draft).is_err() {
            return error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Template storage is unavailable.",
            );
        }
        (StatusCode::CREATED, Json(draft.card)).into_response()
    })
    .await
    .unwrap_or_else(|_| error(StatusCode::INTERNAL_SERVER_ERROR, "Template export failed."))
}

async fn draft(
    writes: &ShareWrites,
    id: &str,
    headers: &HeaderMap,
) -> Result<(Draft, SemaphorePermit<'static>), StatusCode> {
    writes
        .app
        .desktop
        .authorize_fixture_write(headers)
        .map_err(|_| StatusCode::FORBIDDEN)?;
    let slot = RESPONSES
        .try_acquire()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let lease = writes.lease.clone().lock_owned().await;
    let workspace = writes.app.workspace.clone();
    let id = id.to_owned();
    let draft = tokio::task::spawn_blocking(move || {
        disk::Drafts::open(&lease, false)?.read(&id, |bot_id| {
            let state = workspace.state.lock().expect("workspace lock");
            state.snapshot["bots"]
                .as_array()
                .expect("projected bots")
                .iter()
                .any(|bot| bot["id"] == bot_id)
        })
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => StatusCode::NOT_FOUND,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    })?;
    Ok((draft, slot))
}

pub(super) async fn details(
    State(writes): State<ShareWrites>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    match draft(&writes, &id, &headers).await {
        Ok((draft, slot)) => {
            let data = json!({ "card": draft.card, "details": draft.details });
            (
                [
                    (header::CONTENT_TYPE, "application/json"),
                    (header::CACHE_CONTROL, "no-store"),
                ],
                Bytes::from_owner(DraftBody {
                    bytes: data.to_string().into_bytes(),
                    _slot: slot,
                }),
            )
                .into_response()
        }
        Err(status) => draft_error(status),
    }
}

pub(super) async fn download(
    State(writes): State<ShareWrites>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    match draft(&writes, &id, &headers).await {
        Ok((draft, slot)) => {
            let name = format!("attachment; filename=\"{}.zip\"", draft.slug);
            let bytes = draft.zip();
            (
                [
                    (header::CONTENT_TYPE, "application/zip".to_owned()),
                    (header::CONTENT_LENGTH, bytes.len().to_string()),
                    (header::CONTENT_DISPOSITION, name),
                    (header::CACHE_CONTROL, "no-store".to_owned()),
                ],
                Bytes::from_owner(DraftBody { bytes, _slot: slot }),
            )
                .into_response()
        }
        Err(status) => draft_error(status),
    }
}

#[derive(Deserialize)]
struct SaveTarget {
    path: PathBuf,
}

pub(super) async fn save(
    State(writes): State<ShareWrites>,
    Path(id): Path<String>,
    request: Request,
) -> Response {
    if let Err(refusal) = writes
        .app
        .desktop
        .authorize_fixture_write(request.headers())
    {
        return protocol::refusal_response(refusal);
    }
    let headers = request.headers().clone();
    let Ok(Json(SaveTarget { path })) = Json::<SaveTarget>::from_request(request, &()).await else {
        return error(
            StatusCode::BAD_REQUEST,
            "Choose a folder to save the template in.",
        );
    };
    let (draft, slot) = match draft(&writes, &id, &headers).await {
        Ok(value) => value,
        Err(status) => return draft_error(status),
    };
    match tokio::task::spawn_blocking(move || {
        let _slot = slot;
        disk::save_to(&draft, &path)
    })
    .await
    {
        Ok(Ok(path)) => Json(json!({ "path": path })).into_response(),
        Ok(Err(disk::SaveError::Selection(super::folder::SelectionError::Relative))) => error(
            StatusCode::BAD_REQUEST,
            "Choose a folder to save the template in.",
        ),
        Ok(Err(disk::SaveError::Selection(super::folder::SelectionError::Missing))) => {
            error(StatusCode::NOT_FOUND, "That folder can't be opened.")
        }
        Ok(Err(disk::SaveError::Selection(super::folder::SelectionError::NotDirectory))) => {
            error(StatusCode::BAD_REQUEST, "Choose a folder, not a file.")
        }
        Ok(Err(disk::SaveError::Occupied)) => error(
            StatusCode::BAD_REQUEST,
            "The template's folder or manifest is already occupied.",
        ),
        _ => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "The template couldn't be saved.",
        ),
    }
}

fn draft_error(status: StatusCode) -> Response {
    error(
        status,
        match status {
            StatusCode::NOT_FOUND => "This template was deleted.",
            StatusCode::SERVICE_UNAVAILABLE => "Too many template responses.",
            _ => "Desktop ownership is required.",
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pending_download_keeps_its_slot_until_last_body_reference_drops() {
        let initial = RESPONSES.available_permits();
        let slot = RESPONSES.try_acquire().unwrap();
        let body = Bytes::from_owner(DraftBody {
            bytes: vec![42],
            _slot: slot,
        });
        let pending = body.clone();
        drop(body);
        assert_eq!(RESPONSES.available_permits(), initial - 1);
        assert_eq!(pending.as_ref(), &[42]);
        drop(pending);
        assert_eq!(RESPONSES.available_permits(), initial);
    }
}
