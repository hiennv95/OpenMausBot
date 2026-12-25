//! The agents tools over a bot's own threads: `start_thread`, `list_threads`, `close_thread`, `rename_thread`, `set_main_thread`,
//! `chat_folders` and `list_room_targets`, in pinned Node's words (`drivers/agents-list-threads-tool.ts` and its
//! siblings, `drivers/agents-call.ts`).

use serde_json::{Map, Value, json};

use super::agents_call::{Answer, api, encode, js_string, recently_settled_text, truthy};
use super::json::Json;
use crate::js_data::trim;

pub(super) type Env<'a> = &'a dyn Fn(&str) -> Option<String>;

pub(super) const TOOLS: [&str; 7] = [
    "start_thread",
    "list_threads",
    "close_thread",
    "rename_thread",
    "set_main_thread",
    "chat_folders",
    "list_room_targets",
];

pub(super) async fn call(name: &str, arguments: &Json, env: Env<'_>) -> Result<Answer, String> {
    match name {
        "start_thread" => start(arguments, env).await,
        "list_threads" => list(arguments, env).await,
        "close_thread" => close(arguments, env).await,
        "rename_thread" => rename(arguments, env).await,
        "set_main_thread" => main_thread(arguments, env).await,
        "chat_folders" => folders(arguments, env).await,
        _ => room_targets(env).await,
    }
}

pub(super) fn refused(words: impl Into<String>) -> Result<Answer, String> {
    Ok((words.into(), true))
}

pub(super) fn from(env: Env<'_>) -> Map<String, Value> {
    let mut from = Map::new();
    for (key, name) in [
        ("fromBotId", "OMB_BOT_ID"),
        ("fromThreadId", "OMB_THREAD_ID"),
    ] {
        from.insert(key.to_owned(), json!(env(name).unwrap_or_default()));
    }
    from
}

fn from_query(env: Env<'_>) -> String {
    format!(
        "fromBotId={}&fromThreadId={}",
        encode(&env("OMB_BOT_ID").unwrap_or_default()),
        encode(&env("OMB_THREAD_ID").unwrap_or_default())
    )
}

pub(super) async fn post(
    env: Env<'_>,
    path: &str,
    body: Map<String, Value>,
) -> Result<Value, String> {
    api(env, "POST", path, Some(Value::Object(body).to_string())).await
}

/// An argument that is neither null nor missing.
fn present<'a>(arguments: &'a Json, key: &str) -> Option<&'a Json> {
    arguments
        .get(key)
        .filter(|value| !matches!(value, Json::Null))
}

/// `String(args[key] ?? "").trim()`.
pub(super) fn said(arguments: &Json, key: &str) -> String {
    present(arguments, key)
        .map(|value| trim(&value.js_string()).to_owned())
        .unwrap_or_default()
}

fn number(value: Option<&Value>, otherwise: f64) -> f64 {
    value.and_then(Value::as_f64).unwrap_or(otherwise)
}

fn thread_line(thread: &Value) -> String {
    let text = |key: &str| {
        thread
            .get(key)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
    };
    let place = if thread.get("own") == Some(&json!(true)) {
        "yours".to_owned()
    } else {
        format!(
            "on @{}{}",
            js_string(thread.get("botName")),
            text("openedBy").map_or_else(String::new, |by| format!(", opened by @{by}"))
        )
    };
    let state = js_string(thread.get("state"));
    let state = if state == "waiting-on-you" {
        "waiting on the person".to_owned()
    } else {
        state
    };
    let marked = |key: &str, words: &'static str| {
        if thread.get(key) == Some(&json!(true)) {
            words
        } else {
            ""
        }
    };
    format!(
        "- #{} ({place}, {state}{}{}{}) [thread id: {}]{}",
        js_string(thread.get("title")),
        text("waiting").map_or_else(String::new, |why| format!(": {why}")),
        marked("archived", ", archived: no longer in the person's sidebar"),
        marked("unread", ", unread for the person"),
        js_string(thread.get("threadId")),
        text("delegationId").map_or_else(String::new, |id| format!(" [delegation id: {id}]"))
    )
}

fn list_text(answer: &Value) -> String {
    let threads: Vec<&Value> = answer
        .get("threads")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|row| row.is_object())
        .collect();
    let count = threads.len() as f64;
    let total = number(answer.get("total"), count);
    let page = number(answer.get("page"), 1.0);
    let size = number(answer.get("pageSize"), count);
    let settled = recently_settled_text(answer);
    if threads.is_empty() && total > 0.0 {
        return format!("No threads on page {page}: there are {total}, {size} to a page.{settled}");
    }
    if threads.is_empty() {
        return if settled.is_empty() {
            "No threads yet: you have none of your own beyond this one, and you have not opened any on a teammate.".to_owned()
        } else {
            settled.trim_start().to_owned()
        };
    }
    let first = (page - 1.0) * size + 1.0;
    let last = first + count - 1.0;
    let more = if last < total {
        format!(
            "\n\nShowing {first}-{last} of {total}. For older ones call list_threads with page {}.",
            page + 1.0
        )
    } else {
        String::new()
    };
    format!(
        "Threads, newest first:\n{}{more}{settled}",
        threads
            .into_iter()
            .map(thread_line)
            .collect::<Vec<_>>()
            .join("\n")
    )
}

/// `start_thread`'s `model_selection`, as the route takes it; an effort only where one is given.
fn model_choice(value: &Json) -> Option<Value> {
    let text = |key: &str| {
        value
            .get(key)
            .and_then(Json::as_str)
            .map(trim)
            .filter(|text| !text.is_empty())
    };
    let mut choice = json!({"instanceId": text("instanceId")?, "model": text("model")?});
    if value.get("effort").is_some() {
        choice["effort"] = json!(text("effort")?);
    }
    Some(choice)
}

/// What the model reads of a thread opened on a teammate; one on itself is refused by the route.
fn opened_text(answer: &Value, title: &str) -> String {
    let receipt = &answer["receipts"][0];
    let id = receipt["requestId"]
        .as_str()
        .filter(|id| !trim(id).is_empty())
        .unwrap_or("unknown");
    let name = receipt["botName"].as_str().unwrap_or("that bot");
    let thread = receipt["threadId"].as_str().unwrap_or("");
    format!(
        "Opened thread #{title} on @{name} [thread id: {thread}]. It starts when this turn ends, like any handoff. Its result will be delivered to this conversation automatically (assignment id: {id}). Acknowledge it, mention it to the person as #{title}, and finish your turn; do not check or wait for it in this turn."
    )
}

async fn start(arguments: &Json, env: Env<'_>) -> Result<Answer, String> {
    let (title, message) = (said(arguments, "title"), said(arguments, "message"));
    if title.is_empty() || message.is_empty() {
        return refused(
            "start_thread needs title (one short line) and message (the complete first message).",
        );
    }
    let mut body = from(env);
    body.insert("title".into(), json!(title));
    body.insert("message".into(), json!(message));
    for (key, field) in [("bot_id", "toBotId"), ("folder", "folder")] {
        let text = arguments.get(key).and_then(Json::as_str).map(trim);
        if let Some(text) = text.filter(|text| !text.is_empty()) {
            body.insert(field.into(), json!(text));
        }
    }
    if let Some(choice) = arguments.get("model_selection") {
        let Some(choice) = model_choice(choice) else {
            return refused(
                "start_thread model_selection needs instanceId and model, as list_models gives them, and effort only from that engine's efforts.",
            );
        };
        body.insert("modelSelection".into(), choice);
    }
    let yes = |key: &str| matches!(arguments.get(key), Some(Json::Bool(true)));
    if yes("report_back") {
        body.insert("reportBack".into(), json!(true));
    }
    if yes("helper") {
        if !yes("report_back") {
            return refused(
                "start_thread helper needs report_back true: a helper's result comes back here. Add report_back, or leave helper out.",
            );
        }
        body.insert("helper".into(), json!(true));
    }
    let answer = post(env, "/api/internal/threads", body).await?;
    Ok((opened_text(&answer, &title), false))
}

async fn list(arguments: &Json, env: Env<'_>) -> Result<Answer, String> {
    let mut path = format!("/api/internal/threads?{}", from_query(env));
    if let Some(page) = arguments.get("page") {
        path.push_str(&format!("&page={}", encode(&page.js_string())));
    }
    Ok((list_text(&api(env, "GET", &path, None).await?), false))
}

/// `closedThreadText`.
fn closed_text(answer: &Value) -> String {
    let yes = |key: &str| answer.get(key) == Some(&json!(true));
    let title = js_string(answer.get("title"));
    if yes("room") {
        return if yes("alreadyClosed") {
            format!("#{title} is already closed, so nothing changed.")
        } else {
            format!("#{title} closes when this reply ends. Any new message there opens it again.")
        };
    }
    let thread = if truthy(answer.get("botName")) {
        format!("#{title} on @{}", js_string(answer.get("botName")))
    } else {
        format!("#{title}")
    };
    let pinned = if yes("pinned") {
        " The person pinned it, so it was not archived."
    } else {
        ""
    };
    if yes("alreadyClosed") {
        let by = answer
            .get("closedBy")
            .and_then(Value::as_str)
            .filter(|by| !by.is_empty())
            .map_or_else(String::new, |by| format!(" by @{by}"));
        if yes("archivedNow") {
            return format!(
                "{thread} was already closed{by}; it is now archived, out of the person's sidebar."
            );
        }
        let now = if yes("archived") {
            "It is archived: it is no longer in the person's sidebar.".to_owned()
        } else {
            format!("It stays in the person's sidebar, idle.{pinned}")
        };
        return format!("{thread} was already closed{by}, so nothing changed. {now}");
    }
    if yes("archivedNow") {
        return format!(
            "Closed and archived {thread}: it is out of the person's sidebar, in its Archived list, with a note that you closed it."
        );
    }
    let now = if yes("archived") {
        "It was archived already, so it stays out of the person's sidebar, with a note that you closed it.".to_owned()
    } else {
        format!("It stays in the person's sidebar, idle, with a note that you closed it.{pinned}")
    };
    format!("Closed {thread}. {now}")
}

async fn close(arguments: &Json, env: Env<'_>) -> Result<Answer, String> {
    let mut thread = said(arguments, "thread_id");
    if thread.is_empty() {
        thread = env("OMB_THREAD_ID").unwrap_or_default();
    }
    let mut body = from(env);
    if let Some(archive) = arguments.get("archive") {
        body.insert(
            "archive".into(),
            serde_json::to_value(archive).unwrap_or_default(),
        );
    }
    let path = format!("/api/internal/threads/{}/close", encode(&thread));
    Ok((closed_text(&post(env, &path, body).await?), false))
}

async fn rename(arguments: &Json, env: Env<'_>) -> Result<Answer, String> {
    let title = said(arguments, "title");
    if title.is_empty() {
        return refused(
            "rename_thread needs title: one short line saying what this thread is about.",
        );
    }
    let mut body = from(env);
    body.insert("title".into(), json!(title));
    let answer = post(env, "/api/internal/thread-title", body).await?;
    Ok((
        format!(
            "Renamed this thread to #{} (it was #{}).",
            js_string(answer.get("title")),
            js_string(answer.get("previous"))
        ),
        false,
    ))
}

async fn main_thread(arguments: &Json, env: Env<'_>) -> Result<Answer, String> {
    let thread = match present(arguments, "thread_id") {
        None => "",
        Some(Json::String(id)) => trim(id),
        Some(_) => {
            return refused(
                "set_main_thread needs thread_id as a string from list_threads or start_thread; leave it out for this thread.",
            );
        }
    };
    let clear = match present(arguments, "clear") {
        None => false,
        Some(Json::Bool(clear)) => *clear,
        Some(_) => return refused("set_main_thread needs clear as true or false."),
    };
    if clear && !thread.is_empty() {
        return refused("set_main_thread takes thread_id or clear, not both.");
    }
    let mut body = from(env);
    if clear {
        body.insert("clear".into(), json!(true));
    } else if !thread.is_empty() {
        body.insert("mainThreadId".into(), json!(thread));
    }
    let answer = post(env, "/api/internal/main-thread", body).await?;
    Ok((
        if truthy(answer.get("cleared")) {
            "Cleared your main thread choice: the app picks your main thread on its own again."
                .to_owned()
        } else {
            format!(
                "#{} is now your main thread.",
                js_string(answer.get("title"))
            )
        },
        false,
    ))
}

fn folder_label(folder: &Value) -> String {
    let name = js_string(folder.get("name"));
    if truthy(folder.get("emoji")) {
        format!("{} {name}", js_string(folder.get("emoji")))
    } else {
        name
    }
}

fn folders_text(answer: &Value) -> String {
    let folders = answer
        .get("folders")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    if folders.is_empty() {
        return "You have no folders yet. Create one with action create.".to_owned();
    }
    folders
        .iter()
        .map(|folder| {
            let threads: Vec<String> = folder
                .get("threads")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|one| {
                    format!(
                        "#{} ({})",
                        js_string(one.get("title")),
                        js_string(one.get("threadId"))
                    )
                })
                .collect();
            format!(
                "{} (id {}): {}",
                folder_label(folder),
                js_string(folder.get("id")),
                if threads.is_empty() {
                    "no threads".to_owned()
                } else {
                    threads.join(", ")
                }
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

async fn folders(arguments: &Json, env: Env<'_>) -> Result<Answer, String> {
    match arguments.get("action").and_then(Json::as_str) {
        Some("list") => {
            let path = format!("/api/internal/folders?{}", from_query(env));
            Ok((folders_text(&api(env, "GET", &path, None).await?), false))
        }
        Some("create") => new_folder(arguments, env).await,
        Some("move") => move_to_folder(arguments, env).await,
        _ => refused("chat_folders needs action: list, create or move."),
    }
}

async fn new_folder(arguments: &Json, env: Env<'_>) -> Result<Answer, String> {
    let Some(name) = arguments
        .get("name")
        .and_then(Json::as_str)
        .filter(|name| !trim(name).is_empty())
    else {
        return refused(
            "chat_folders create needs name: the folder's name, at most 80 characters.",
        );
    };
    let emoji = match present(arguments, "emoji") {
        None => "",
        Some(Json::String(emoji)) => emoji,
        Some(_) => {
            return refused("chat_folders create takes emoji as one emoji, or leave it out.");
        }
    };
    let mut body = from(env);
    body.insert("name".into(), json!(name));
    if !emoji.is_empty() {
        body.insert("emoji".into(), json!(emoji));
    }
    let answer = post(env, "/api/internal/folders", body).await?;
    let folder = &answer["folder"];
    let (label, id) = (folder_label(folder), js_string(folder.get("id")));
    Ok((
        if truthy(answer.get("existed")) {
            format!("You already have the folder {label} (id {id}); nothing new was made.")
        } else {
            format!("Created the folder {label} (id {id}).")
        },
        false,
    ))
}

async fn move_to_folder(arguments: &Json, env: Env<'_>) -> Result<Answer, String> {
    let thread = match present(arguments, "thread_id") {
        None => "",
        Some(Json::String(id)) => trim(id),
        Some(_) => {
            return refused(
                "chat_folders move needs thread_id as a string from list_threads; leave it out for this thread.",
            );
        }
    };
    let Some(folder) = arguments.get("folder").and_then(Json::as_str) else {
        return refused(
            "chat_folders move needs folder: a folder name or id, or \"\" to take the thread out of its folder.",
        );
    };
    let mut body = from(env);
    body.insert("folder".into(), json!(folder));
    if !thread.is_empty() {
        body.insert("moveThreadId".into(), json!(thread));
    }
    let answer = post(env, "/api/internal/folders/move", body).await?;
    let title = js_string(answer.get("title"));
    Ok((
        match answer.get("folder").filter(|folder| folder.is_object()) {
            Some(folder) => format!("Moved #{title} into {}.", folder_label(folder)),
            None => format!("Took #{title} out of its folder."),
        },
        false,
    ))
}

async fn room_targets(env: Env<'_>) -> Result<Answer, String> {
    let answer = api(env, "GET", "/api/internal/room-targets", None).await?;
    Ok((answer.to_string(), truthy(answer.get("error"))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_of_threads_names_the_owner_the_state_and_the_next_page() {
        let answer = json!({"threads": [
            {"threadId": "t1", "botName": "A", "title": "One", "state": "waiting-on-you", "unread": true, "own": true, "archived": true},
            {"threadId": "t2", "botName": "B", "title": "Two", "state": "queued", "unread": false, "own": false, "openedBy": "C", "waiting": "why", "delegationId": "d"},
        ], "total": 5, "page": 2, "pageSize": 2, "recentlySettled": []});
        assert_eq!(
            list_text(&answer),
            "Threads, newest first:\n- #One (yours, waiting on the person, archived: no longer in the person's sidebar, unread for the person) [thread id: t1]\n- #Two (on @B, opened by @C, queued: why) [thread id: t2] [delegation id: d]\n\nShowing 3-4 of 5. For older ones call list_threads with page 3."
        );
        assert_eq!(
            list_text(&json!({"threads": [], "total": 5, "page": 9, "pageSize": 100})),
            "No threads on page 9: there are 5, 100 to a page."
        );
        assert!(list_text(&json!({"threads": [], "total": 0})).starts_with("No threads yet"));
    }

    #[test]
    fn a_close_says_what_the_sidebar_still_shows() {
        let said = |extra: Value| {
            let mut answer = json!({"closed": true, "title": "T", "botName": "B"});
            for (key, value) in extra.as_object().unwrap() {
                answer[key] = value.clone();
            }
            closed_text(&answer)
        };
        assert_eq!(
            said(json!({"archived": false, "pinned": true})),
            "Closed #T on @B. It stays in the person's sidebar, idle, with a note that you closed it. The person pinned it, so it was not archived."
        );
        assert_eq!(
            said(
                json!({"archived": true, "archivedNow": true, "alreadyClosed": true, "closedBy": "C"})
            ),
            "#T on @B was already closed by @C; it is now archived, out of the person's sidebar."
        );
        assert_eq!(
            said(json!({"room": true})),
            "#T closes when this reply ends. Any new message there opens it again."
        );
    }

    #[test]
    fn a_folder_line_names_its_threads() {
        assert_eq!(
            folders_text(&json!({"folders": [
                {"id": "f", "name": "Work", "emoji": "📁", "threads": [{"threadId": "t", "title": "One"}]},
                {"id": "g", "name": "Home", "threads": []},
            ]})),
            "📁 Work (id f): #One (t)\nHome (id g): no threads"
        );
    }
}
