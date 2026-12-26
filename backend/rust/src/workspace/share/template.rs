use super::super::{Workspace, writable::ConversationWrites};
use super::{
    ShareWrites, error,
    folder::{DIR, SelectionError, read, selected_dir},
    import_source::{self, Source},
    projection, template_files,
};
use crate::workspace::attachments;
use crate::workspace::bot_profile::history;
use crate::{
    botmrr::{self, InstallTemplate, ManifestKind},
    protocol,
};
use axum::Json;
use axum::body::Bytes;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use base64::{Engine, engine::general_purpose::STANDARD};
use omb_backend::registry::{
    CreatedBot, DraftPicture, ModelChoice, RoomDraft, RoomResponder, TeamBatch, add_personal_bots,
    add_team, chiefs_in_charge_of, delete_bot, patch_bot_fields,
};
use omb_backend::workspace_lease::WorkspaceLease;
use rustix::fs::{AtFlags, Dir, FileType, Mode, openat, statat};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    fs::{File, OpenOptions},
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

const MAX_WORKSPACE_BOTS: usize = 100;
const CONFIG_LIMIT: u64 = 512 * 1024;

struct LocalFolder {
    dir: File,
    kind: ManifestKind,
    content: String,
}

fn package_error(error: io::Error) -> botmrr::PreviewError {
    if error.kind() == io::ErrorKind::FileTooLarge {
        botmrr::PreviewError::TooLarge
    } else {
        botmrr::PreviewError::Invalid
    }
}

fn read_manifest(dir: &File, name: &str) -> io::Result<Option<String>> {
    match read(dir, name, botmrr::MANIFEST_LIMIT) {
        Ok(bytes) => String::from_utf8(bytes).map(Some).map_err(io::Error::other),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn package_dir(mut dir: File) -> io::Result<LocalFolder> {
    for inside_wrapper in [false, true] {
        let bot = read_manifest(&dir, "bot.md")?;
        let team = read_manifest(&dir, "team.md")?;
        match (bot, team) {
            (Some(content), None) => {
                return Ok(LocalFolder {
                    dir,
                    kind: ManifestKind::Bot,
                    content,
                });
            }
            (None, Some(content)) => {
                return Ok(LocalFolder {
                    dir,
                    kind: ManifestKind::Team,
                    content,
                });
            }
            (Some(_), Some(_)) => return Err(io::ErrorKind::InvalidData.into()),
            (None, None) => (),
        }
        if let Some(content) = read_manifest(&dir, "botmrr.md")? {
            return Ok(LocalFolder {
                dir,
                kind: ManifestKind::LegacyMarkdown,
                content,
            });
        }
        let mut folders = 0;
        let mut nested = None;
        let mut json: Option<String> = None;
        for (count, entry) in Dir::read_from(&dir)?.enumerate() {
            if count == 4_096 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let entry = entry?;
            let name = entry.file_name();
            if name.to_bytes().starts_with(b".")
                || matches!(name.to_bytes(), b"skills" | b"avatars")
            {
                continue;
            }
            let kind = match entry.file_type() {
                FileType::Unknown => {
                    FileType::from_raw_mode(statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW)?.st_mode)
                }
                kind => kind,
            };
            if kind == FileType::RegularFile
                && let Ok(name) = name.to_str()
                && botmrr::manifest_kind(name) == Some(ManifestKind::LegacyJson)
                && json.as_deref().is_none_or(|current| name < current)
            {
                json = Some(name.to_owned());
            }
            if kind == FileType::Directory && !inside_wrapper {
                folders += 1;
                if folders == 1 {
                    nested = Some(name.to_owned());
                }
            }
        }
        if let Some(name) = json {
            let content = read_manifest(&dir, &name)?.ok_or(io::ErrorKind::InvalidData)?;
            return Ok(LocalFolder {
                dir,
                kind: ManifestKind::LegacyJson,
                content,
            });
        }
        if folders != 1 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let name = nested.ok_or(io::ErrorKind::InvalidData)?;
        dir = File::from(openat(&dir, name.as_c_str(), DIR, Mode::empty())?);
    }
    Err(io::ErrorKind::InvalidData.into())
}

impl LocalFolder {
    fn open(path: &Path) -> Result<Self, Box<Response>> {
        let (dir, _) = selected_dir(path).map_err(|cause| {
            Box::new(match cause {
                SelectionError::Relative => {
                    error(StatusCode::BAD_REQUEST, "Choose a folder on this computer.")
                }
                SelectionError::NotDirectory => {
                    error(StatusCode::BAD_REQUEST, "Choose a folder, not a file.")
                }
                SelectionError::Missing | SelectionError::Unavailable => {
                    error(StatusCode::NOT_FOUND, "That folder can't be opened.")
                }
            })
        })?;
        package_dir(dir).map_err(|cause| Box::new(protocol::template_refusal(package_error(cause))))
    }

    fn preview(&self) -> Result<Value, botmrr::PreviewError> {
        botmrr::preview_manifest(self.kind, &self.content, |path, limit| {
            self.asset(path, limit)
                .map(Cow::Owned)
                .map_err(package_error)
        })
    }

    fn asset(&self, path: &str, limit: usize) -> io::Result<String> {
        let mut parts = path.split('/').peekable();
        let mut directory = None;
        while let Some(part) = parts.next() {
            if part.is_empty() || part.starts_with('.') {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let dir = directory.as_ref().unwrap_or(&self.dir);
            if parts.peek().is_some() {
                directory = Some(File::from(openat(dir, part, DIR, Mode::empty())?));
                continue;
            }
            let mime = match part.rsplit_once('.').map(|(_, extension)| extension) {
                Some("png") => Some("png"),
                Some("jpg" | "jpeg") => Some("jpeg"),
                Some("webp") => Some("webp"),
                _ => None,
            };
            if let Some(mime) = mime.filter(|_| path.starts_with("avatars/")) {
                let mut data = format!("data:image/{mime};base64,");
                let size = limit
                    .checked_sub(data.len())
                    .ok_or(io::ErrorKind::FileTooLarge)?;
                let bytes = read(dir, part, (size / 4) * 3)?;
                STANDARD.encode_string(bytes, &mut data);
                return Ok(data);
            }
            return String::from_utf8(read(dir, part, limit)?).map_err(io::Error::other);
        }
        Err(io::ErrorKind::InvalidData.into())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Config {
    default_model_selection: ConfiguredModel,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ConfiguredModel {
    instance_id: String,
    model: String,
}

pub(super) fn read_config<T: serde::de::DeserializeOwned>(directory: &Path) -> io::Result<T> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(directory.join("config.json"))?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "fixture configuration must be a regular file",
        ));
    }
    let mut content = Vec::new();
    file.take(CONFIG_LIMIT + 1).read_to_end(&mut content)?;
    if content.len() as u64 > CONFIG_LIMIT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "fixture configuration is too large",
        ));
    }
    Ok(serde_json::from_slice(&content)?)
}

fn default_model(directory: &Path) -> io::Result<ConfiguredModel> {
    let Config {
        default_model_selection: selection,
    } = read_config(directory)?;
    if selection.instance_id != "claude" || selection.model.trim().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "fixture requires a configured Claude model",
        ));
    }
    Ok(selection)
}

async fn preview(
    desktop: &crate::desktop::Desktop,
    owner: Result<(), crate::desktop::Refusal>,
    request: Request,
) -> Response {
    let paired = import_source::paired_device(request.headers());
    protocol::preview_template_from(desktop, request, move |body| {
        let result = match import_source::classify(body, paired)? {
            Source::Path(path) => {
                owner.map_err(|refusal| Box::new(protocol::refusal_response(refusal)))?;
                LocalFolder::open(&path)?.preview()
            }
            Source::Files(files) => botmrr::preview(&files),
        };
        result.map_err(|error| Box::new(protocol::template_refusal(error)))
    })
    .await
}

pub(super) async fn preview_only(
    State(desktop): State<std::sync::Arc<crate::desktop::Desktop>>,
    request: Request,
) -> Response {
    if !protocol::is_template_preview(&request) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let owner = desktop.authorize_fixture_write(request.headers());
    preview(&desktop, owner, request).await
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Answer {
    Share,
    Teams,
}

pub(super) struct InstallOptions {
    pub answer: Answer,
    pub visibility: Option<Value>,
    pub project_room: Option<String>,
}

impl InstallOptions {
    fn share() -> Self {
        Self {
            answer: Answer::Share,
            visibility: None,
            project_room: None,
        }
    }
}

fn install_failed() -> Response {
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Template installation failed",
    )
}

/// Security invariant: a bot that comes from a package never starts with more than the `ask`
/// permission, whatever the package says.
fn keeps_ask(record: &Value) -> bool {
    let asks = |value: &Value| {
        value["approvalMode"]
            .as_str()
            .is_none_or(|mode| mode == "ask")
            && value["autoApprove"] != true
            && value["alwaysAllow"].as_array().is_none_or(Vec::is_empty)
    };
    asks(record)
        && record["tasks"]
            .as_array()
            .is_none_or(|tasks| tasks.iter().all(asks))
}

fn apply_visibility(
    lease: &WorkspaceLease,
    records: &[Value],
    visibility: &Value,
) -> io::Result<()> {
    for record in records {
        let bot = record["id"]
            .as_str()
            .ok_or_else(|| io::Error::other("a created bot has no id"))?;
        let thread = record["tasks"][0]["threadId"]
            .as_str()
            .ok_or_else(|| io::Error::other("a created bot has no conversation"))?;
        patch_bot_fields(
            lease,
            bot,
            thread,
            &[("visibility", Some(visibility.clone()))],
        )?;
    }
    Ok(())
}

pub(super) async fn install(State(writes): State<ShareWrites>, request: Request) -> Response {
    let owner = writes
        .app
        .desktop
        .authorize_fixture_write(request.headers());
    if protocol::is_template_preview(&request) {
        return preview(&writes.app.desktop, owner, request).await;
    }
    if let Err(refusal) = owner {
        return protocol::refusal_response(refusal);
    }
    let paired = import_source::paired_device(request.headers());
    let (body, permit) = match protocol::template_body(request).await {
        Ok(content) => content,
        Err(response) => return *response,
    };
    let (body, paired) = match super::github_link::inline(&body, paired).await {
        Ok(Some(files)) => (Bytes::from(files), false),
        Ok(None) => (body, paired),
        Err(response) => return *response,
    };
    let Ok(slot) = writes.pending.clone().try_acquire_owned() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "workspace write in progress",
        );
    };
    let mut lease = writes.lease.lock_owned().await;
    let workspace = writes.app.workspace;
    let conversations = writes.conversations;
    tokio::task::spawn_blocking(move || {
        let _permits = (permit, slot);
        let source = match import_source::classify(&body, paired) {
            Ok(source) => source,
            Err(response) => return *response,
        };
        let parsed = match source {
            Source::Path(path) => {
                let folder = match LocalFolder::open(&path) {
                    Ok(folder) => folder,
                    Err(response) => return *response,
                };
                InstallTemplate::parse(folder.kind, &folder.content, &mut |name, limit| {
                    folder
                        .asset(name, limit)
                        .map_err(|error| match error.kind() {
                            io::ErrorKind::FileTooLarge => botmrr::PreviewError::TooLarge,
                            _ => botmrr::PreviewError::Invalid,
                        })
                })
            }
            Source::Files(files) => InstallTemplate::uploaded(&files),
        };
        let template = match parsed {
            Ok(template) => template,
            Err(refusal) => return protocol::template_refusal(refusal),
        };
        drop(body);
        install_template(
            &workspace,
            conversations.as_ref(),
            &mut lease,
            &template,
            &InstallOptions::share(),
        )
    })
    .await
    .unwrap_or_else(|_| install_failed())
}

/// Images stored for bots that are not added yet; removed again unless they are kept.
struct StoredPictures {
    dir: std::path::PathBuf,
    names: Vec<String>,
}

impl StoredPictures {
    fn new(dir: std::path::PathBuf) -> Self {
        Self {
            dir,
            names: Vec::new(),
        }
    }

    fn keep(&mut self) {
        self.names.clear();
    }
}

impl Drop for StoredPictures {
    fn drop(&mut self) {
        if self.names.is_empty() {
            return;
        }
        let Ok(dir) = attachments::ensure_dir(&self.dir) else {
            return;
        };
        for name in &self.names {
            attachments::remove_upload(&dir, Path::new(name));
        }
    }
}

fn project_new_bot(mut record: Value) -> io::Result<Value> {
    let picture = record
        .as_object_mut()
        .map(|fields| ["avatarUrl", "avatarCrop"].map(|key| (key, fields.shift_remove(key))));
    let mut bot = projection::project_empty_bot(record)?;
    for (key, value) in picture.into_iter().flatten() {
        if let Some(value) = value {
            bot[key] = value;
        }
    }
    Ok(bot)
}

/// Installs a parsed template as new bots. `/api/share/import` and `/api/teams/import` both end here.
pub(super) fn install_template(
    workspace: &Workspace,
    conversations: Option<&ConversationWrites>,
    lease: &mut WorkspaceLease,
    template: &InstallTemplate,
    options: &InstallOptions,
) -> Response {
    let mut drafts = template.drafts();
    let (leader, mut rooms) = match template.rooms() {
        Ok(rooms) => rooms,
        Err(refusal) => return protocol::template_refusal(refusal),
    };
    let project_room = options
        .project_room
        .as_ref()
        .filter(|_| template.department().is_some());
    if let Some(name) = project_room {
        rooms.push(RoomDraft {
            name: name.clone(),
            member_indexes: (0..drafts.len()).collect(),
            bulletin: String::new(),
            responder: RoomResponder::Mentions,
        });
    }
    {
        let state = workspace.state.lock().expect("workspace lock");
        let bots = state.snapshot["bots"].as_array().expect("projected bots");
        if bots.len() + drafts.len() > MAX_WORKSPACE_BOTS {
            return (
                StatusCode::CONFLICT,
                Json(json!({ "error": format!("This adds {} bots, and this workspace is limited to {MAX_WORKSPACE_BOTS} bots.", drafts.len()) })),
            ).into_response();
        }
    }
    let Ok(model) = default_model(lease.directory()) else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "The fixture has no configured default model",
        );
    };
    let routines_backup = match template_files::read_routines_file(lease.directory()) {
        Ok(backup) => backup,
        Err(cause) => {
            eprintln!("template installation failed: {cause}");
            return install_failed();
        }
    };
    let directory = lease.directory().to_owned();
    let agent_keys = template.agent_keys();
    let room_keys = template.room_keys();
    let package_id = template.package_id().unwrap_or_default().to_owned();
    let notes: usize = (0..agent_keys.len())
        .filter_map(|index| template.agent_memory(index))
        .map(|memory| memory.len())
        .sum();
    let selection = ModelChoice {
        instance_id: &model.instance_id,
        model: &model.model,
    };
    let attachments = directory.join("attachments");
    let mut pictures = StoredPictures::new(attachments.clone());
    let mut shown: Vec<Option<(String, &str)>> = Vec::with_capacity(drafts.len());
    for picture in template.pictures() {
        shown.push(match picture {
            None => None,
            Some(picture) => {
                match attachments::store_picture(&attachments, picture.mime, &picture.bytes) {
                    Ok(name) => {
                        let url = format!("/api/attachments/{name}");
                        pictures.names.push(name);
                        Some((url, picture.crop))
                    }
                    Err((status, message)) => {
                        return (status, axum::Json(json!({ "error": message }))).into_response();
                    }
                }
            }
        });
    }
    for (draft, picture) in drafts.iter_mut().zip(&shown) {
        draft.picture = picture
            .as_ref()
            .map(|(url, crop)| DraftPicture { url, crop });
    }
    let mut written: Vec<std::path::PathBuf> = Vec::new();
    let now_ms = match template_files::now_ms() {
        Ok(now) => now,
        Err(cause) => {
            eprintln!("template installation failed: {cause}");
            return install_failed();
        }
    };
    let mut project = |section, bots: Vec<CreatedBot>, rooms: Vec<Value>| {
        let records: Vec<Value> = bots.iter().map(|bot| bot.record.clone()).collect();
        if !records.iter().all(keeps_ask) {
            return Err(io::Error::other("an installed bot must ask before acting"));
        }
        let bots = bots
            .into_iter()
            .map(|bot| project_new_bot(bot.record))
            .collect::<io::Result<Vec<_>>>()?;
        let rooms = rooms
            .into_iter()
            .map(|room| projection::project_group(room, &bots))
            .collect::<io::Result<Vec<_>>>()?;
        let mut targets: Vec<template_files::SkillTarget<'_>> = Vec::new();
        let mut seeds: Vec<template_files::SeedTarget<'_>> = Vec::new();
        for (index, _) in agent_keys.iter().enumerate() {
            let Some(bot) = bots.get(index) else {
                continue;
            };
            let Some(bot_id) = bot["id"].as_str() else {
                continue;
            };
            if let Some(memory) = template.agent_memory(index) {
                seeds.push(template_files::SeedTarget { bot_id, memory });
            }
            for name in template.agent_skill_names(index) {
                if let Some(skill) = template.skills().iter().find(|skill| skill.name == name) {
                    targets.push(template_files::SkillTarget { bot_id, skill });
                }
            }
        }
        let by_key: std::collections::HashMap<&str, &str> = agent_keys
            .iter()
            .enumerate()
            .filter_map(|(index, key)| Some((*key, bots.get(index)?["id"].as_str()?)))
            .collect();
        let group_of: std::collections::HashMap<&str, &str> = room_keys
            .iter()
            .enumerate()
            .filter_map(|(index, key)| Some((*key, rooms.get(index)?["id"].as_str()?)))
            .collect();
        let plans: Vec<template_files::RoutineTarget<'_>> = template
            .routine_plans()
            .iter()
            .filter_map(|plan| {
                let target = template_files::RoutineTarget {
                    plan,
                    bot_id: by_key.get(plan.agent.as_str()).copied()?,
                    group_id: plan
                        .room
                        .as_deref()
                        .and_then(|room| group_of.get(room).copied()),
                };
                (target.plan.room.is_none() == target.group_id.is_none()).then_some(target)
            })
            .collect();
        let rows = template_files::write_package_files(
            &directory,
            now_ms,
            &template_files::imported_at(now_ms),
            &package_id,
            (&targets, &seeds),
            &plans,
            &mut written,
        )?;
        Ok((section, bots, rooms, rows, records))
    };
    let brief = template.brief();
    let saved = match template.department() {
        None => add_personal_bots(&mut *lease, &drafts, &selection, |bots| {
            project(String::new(), bots, Vec::new())
        }),
        Some(department) => add_team(
            &mut *lease,
            TeamBatch {
                department,
                brief,
                bots: &drafts,
                rooms: &rooms,
                leader,
            },
            &selection,
            project,
        ),
    };
    let (section, mut bots, rooms, routines, records) = match saved {
        Ok(saved) => saved,
        Err(cause) => {
            template_files::remove_package_files(&directory, &written, &routines_backup);
            eprintln!("template installation failed: {cause}");
            return install_failed();
        }
    };
    if let Some(visibility) = &options.visibility
        && let Err(cause) = apply_visibility(lease, &records, visibility)
    {
        for record in &records {
            if let Some(id) = record["id"].as_str()
                && let Err(cause) = delete_bot(lease, id)
            {
                eprintln!("template installation: could not take {id} back: {cause}");
            }
        }
        template_files::remove_package_files(&directory, &written, &routines_backup);
        eprintln!("template installation failed: {cause}");
        return install_failed();
    }
    pictures.keep();
    for bot in &bots {
        let folder = lease
            .directory()
            .join("bots")
            .join(bot["id"].as_str().expect("projected bot id"));
        if history::mirror(&folder, bot["soul"].as_str().unwrap_or_default()).is_err() {
            eprintln!("could not write bot soul mirror");
        }
    }
    let chiefs = if section.is_empty() {
        Vec::new()
    } else {
        chiefs_in_charge_of(&*lease, &section).unwrap_or_else(|cause| {
            eprintln!("template installation: could not read the Chiefs again: {cause}");
            Vec::new()
        })
    };
    let mut state = workspace.state.lock().expect("workspace lock");
    for bot in &bots {
        state.snapshot["bots"]
            .as_array_mut()
            .expect("projected bots")
            .insert(0, bot.clone());
        let id = bot["id"].as_str().expect("projected bot id");
        state.snapshot["computerControl"][id] = json!({ "held": false, "helpReason": null });
    }
    for room in &rooms {
        let mut snapshot_room = room.clone();
        projection::group_snapshot_page(&mut snapshot_room, Default::default());
        state.snapshot["groups"]
            .as_array_mut()
            .expect("projected groups")
            .insert(0, snapshot_room);
    }
    if !section.is_empty() {
        state.snapshot["sections"]
            .as_array_mut()
            .expect("projected sections")
            .push(json!(section));
        let sections = state.snapshot["sections"].clone();
        workspace.publish_frame(&mut state, "sections", json!({ "sections": sections }));
    }
    for bot in &bots {
        workspace.publish(&mut state, bot.clone());
    }
    for (id, managed) in chiefs {
        let chief = state.snapshot["bots"]
            .as_array_mut()
            .expect("projected bots")
            .iter_mut()
            .find(|bot| bot["id"] == id.as_str());
        if let Some(chief) = chief {
            chief["managedSections"] = managed;
            let chief = chief.clone();
            workspace.publish(&mut state, chief);
        }
    }
    for room in &rooms {
        workspace.publish_frame(&mut state, "group", json!({ "group": room }));
    }
    if let Some(conversations) = conversations {
        if let Some(mut stored) = conversations.writable.stored() {
            for record in records {
                let mut record = record.as_object().expect("stored bot").clone();
                for task in record["tasks"].as_array_mut().expect("tasks") {
                    task["activity"] = json!("idle");
                    task["busy"] = json!(false);
                }
                stored.prepend(record);
            }
        }
        conversations.refresh_roster(
            state.snapshot["bots"].as_array().expect("projected bots"),
            state.snapshot["groups"]
                .as_array()
                .expect("projected groups"),
        );
    }
    drop(state);
    if let Some(visibility) = &options.visibility {
        for bot in &mut bots {
            bot["visibility"] = visibility.clone();
        }
    }
    let skipped = template_files::skip_list(template.skipped());
    let answer = match options.answer {
        Answer::Share => json!({
            "name": template.name(), "section": section, "bots": bots, "groups": rooms, "routines": routines,
            "offeredSkills": template.offered_skills(), "connections": [],
            "skipped": skipped, "brief": brief.is_some(),
            "appsToConnect": template.apps_to_connect(),
        }),
        Answer::Teams => {
            let shown: Vec<Value> = rooms
                .iter()
                .map(|room| {
                    let mut room = room.clone();
                    room["messages"] = json!([]);
                    room
                })
                .collect();
            let mut answer = serde_json::Map::new();
            answer.insert("name".into(), json!(template.name()));
            answer.insert("section".into(), json!(section));
            answer.insert("bots".into(), json!(bots));
            if project_room.is_some()
                && let Some(group) = shown.last()
            {
                answer.insert("group".into(), group.clone());
            }
            answer.insert("groups".into(), json!(shown));
            answer.insert("routines".into(), json!(routines));
            answer.insert("offeredSkills".into(), json!(template.offered_skills()));
            answer.insert("connections".into(), json!([]));
            answer.insert("skipped".into(), json!(skipped));
            answer.insert("brief".into(), json!(brief.is_some()));
            answer.insert("notes".into(), json!(notes));
            answer.insert("presets".into(), json!([]));
            Value::Object(answer)
        }
    };
    (StatusCode::CREATED, Json(answer)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn folder_with(files: &[(&str, &str)]) -> (tempfile::TempDir, LocalFolder) {
        let dir = tempfile::tempdir().unwrap();
        for (name, content) in files {
            let path = dir.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        let opened = File::open(dir.path()).unwrap();
        let folder = package_dir(opened).unwrap();
        (dir, folder)
    }

    #[test]
    fn a_bot_from_a_package_keeps_ask_permission() {
        let asking = json!({
            "id": "b1", "approvalMode": "ask", "autoApprove": false,
            "tasks": [{ "threadId": "t1", "approvalMode": "ask", "autoApprove": false, "alwaysAllow": [] }],
        });
        assert!(keeps_ask(&asking));
        let bare = json!({ "id": "b1", "tasks": [{ "threadId": "t1" }] });
        assert!(keeps_ask(&bare));

        for loosened in [
            json!({ "approvalMode": "auto", "tasks": [] }),
            json!({ "autoApprove": true, "tasks": [] }),
            json!({ "approvalMode": "ask", "tasks": [{ "approvalMode": "bypass" }] }),
            json!({ "tasks": [{ "autoApprove": true }] }),
            json!({ "tasks": [{ "alwaysAllow": ["Bash"] }] }),
            json!({ "approvalMode": "ask", "alwaysAllow": ["Bash"] }),
        ] {
            assert!(!keeps_ask(&loosened), "{loosened}");
        }
    }

    #[test]
    fn pictures_of_bots_that_were_not_added_are_removed() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("attachments");
        let store = |keep: bool| {
            let name = attachments::store_picture(&dir, "image/png", b"\x89PNG\r\n\x1a\n").unwrap();
            let mut pictures = StoredPictures::new(dir.clone());
            pictures.names.push(name.clone());
            if keep {
                pictures.keep();
            }
            drop(pictures);
            dir.join(name)
        };
        assert!(store(true).is_file());
        assert!(!store(false).exists());
    }

    #[test]
    fn package_dir_finds_each_manifest_kind() {
        let (_dir, folder) = folder_with(&[("bot.md", "bot")]);
        assert_eq!(folder.kind, ManifestKind::Bot);
        assert_eq!(folder.content, "bot");

        let (_dir, folder) = folder_with(&[("team.md", "team")]);
        assert_eq!(folder.kind, ManifestKind::Team);

        let (_dir, folder) = folder_with(&[("botmrr.md", "old")]);
        assert_eq!(folder.kind, ManifestKind::LegacyMarkdown);

        let (_dir, folder) = folder_with(&[("crew.openmaus.json", "{}")]);
        assert_eq!(folder.kind, ManifestKind::LegacyJson);

        let (_dir, folder) = folder_with(&[("pkg/team.md", "nested")]);
        assert_eq!(folder.kind, ManifestKind::Team);
        assert_eq!(folder.content, "nested");
    }

    #[test]
    fn package_dir_rejects_ambiguous_and_empty_folders() {
        let dir = tempfile::tempdir().unwrap();
        let opened = File::open(dir.path()).unwrap();
        assert!(package_dir(opened).is_err());

        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("bot.md"), "bot").unwrap();
        fs::write(dir.path().join("team.md"), "team").unwrap();
        let opened = File::open(dir.path()).unwrap();
        assert!(package_dir(opened).is_err());

        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("a")).unwrap();
        fs::create_dir(dir.path().join("b")).unwrap();
        let opened = File::open(dir.path()).unwrap();
        assert!(package_dir(opened).is_err());
    }

    #[test]
    fn local_folder_open_maps_selection_errors() {
        let relative = LocalFolder::open(Path::new("relative/path")).err().unwrap();
        assert_eq!(relative.status(), StatusCode::BAD_REQUEST);

        let missing = LocalFolder::open(Path::new("/nonexistent/omb-folder"))
            .err()
            .unwrap();
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file.txt");
        fs::write(&file, "x").unwrap();
        let not_dir = LocalFolder::open(&file).err().unwrap();
        assert_eq!(not_dir.status(), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn config_and_default_model_guards() {
        let dir = tempfile::tempdir().unwrap();
        assert!(default_model(dir.path()).is_err());

        fs::write(
            dir.path().join("config.json"),
            "{\"defaultModelSelection\":{\"instanceId\":\"other\",\"model\":\"m\"}}",
        )
        .unwrap();
        assert!(default_model(dir.path()).is_err());

        fs::write(
            dir.path().join("config.json"),
            "{\"defaultModelSelection\":{\"instanceId\":\"claude\",\"model\":\"  \"}}",
        )
        .unwrap();
        assert!(default_model(dir.path()).is_err());

        fs::write(
            dir.path().join("config.json"),
            "{\"defaultModelSelection\":{\"instanceId\":\"claude\",\"model\":\"sonnet\"}}",
        )
        .unwrap();
        let model = default_model(dir.path()).unwrap();
        assert_eq!(model.model, "sonnet");

        fs::write(dir.path().join("config.json"), vec![b'x'; 600 * 1024]).unwrap();
        assert!(read_config::<Config>(dir.path()).is_err());
    }

    #[test]
    fn asset_reads_avatars_as_data_uris_and_rejects_escapes() {
        let (_dir, folder) = folder_with(&[
            ("bot.md", "bot"),
            ("avatars/helper.png", "PNGDATA"),
            ("skills/deep-research/SKILL.md", "skill"),
        ]);
        let avatar = folder.asset("avatars/helper.png", 10_000).unwrap();
        assert!(avatar.starts_with("data:image/png;base64,"));
        let skill = folder
            .asset("skills/deep-research/SKILL.md", 10_000)
            .unwrap();
        assert_eq!(skill, "skill");
        assert!(folder.asset("../escape.md", 100).is_err());
        assert!(folder.asset("skills/../escape.md", 100).is_err());
        assert!(folder.asset("missing.md", 100).is_err());
        assert!(folder.asset("avatars/helper.gif", 100).is_err());
    }
}
