//! Files a bot gives to its chat (`attach_file`) and files that travel between bots with a hand-off (pinned Node
//! server/bot-attachment.ts and server/host/handoff-files.ts).
pub(crate) mod inbox;
pub(crate) mod ledger;
pub(crate) mod source;
pub(crate) mod store;

use serde_json::Value;
use std::path::{Path, PathBuf};

/// Where a turn of `bot` in `thread` may send from (pinned Node's `messageFileRootsForThread` without the attachment store, and
/// what `turnFile` adds): the conversation's folder, else the bot's working folder, the bot's own workspace, its inbox and the
/// stored files its conversation already shows.
pub(crate) fn places<'a>(
    snapshot: &serde_json::Map<String, Value>,
    data: &'a Path,
    attachments: &'a Path,
    (bot, thread): (&'a str, &'a str),
    rows: &[Value],
    turn_started: Option<u64>,
) -> source::Places<'a> {
    let bots = snapshot["bots"].as_array().map_or(&[][..], Vec::as_slice);
    let found = bots.iter().find(|one| one["id"] == bot);
    let task = found
        .and_then(|bot| bot["tasks"].as_array())
        .and_then(|tasks| tasks.iter().find(|task| task["threadId"] == thread));
    let configured = found.and_then(|bot| bot["cwd"].as_str());
    let conversation: Option<&str> = match task.and_then(|task| task.get("cwd")) {
        None => configured,
        Some(pinned) => pinned.as_str(),
    };
    let mut roots: Vec<PathBuf> = Vec::new();
    for root in conversation
        .into_iter()
        .map(PathBuf::from)
        .chain([data.join("workspaces").join(bot)])
    {
        if root != attachments && !roots.contains(&root) {
            roots.push(root);
        }
    }
    let mut attached = Vec::new();
    let mut texts = Vec::new();
    for row in rows {
        for file in row["attachments"].as_array().into_iter().flatten() {
            let path = file["path"].as_str().unwrap_or("");
            if file["kind"] != "audio"
                && !path.is_empty()
                && !attached
                    .iter()
                    .any(|(known, _): &(String, String)| known == path)
            {
                let name = file["name"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| path.rsplit('/').next().unwrap_or(path).to_owned());
                attached.push((path.to_owned(), name));
            }
        }
        let plain = row["role"] == "user"
            && ["from", "roomRequest", "threadPost", "via"]
                .iter()
                .all(|key| row.get(*key).is_none_or(Value::is_null))
            && row["text"].as_str().is_some_and(|text| !text.is_empty());
        if plain {
            texts.push(row["text"].as_str().unwrap_or("").to_owned());
        }
    }
    source::Places {
        roots,
        data_dir: data,
        attachments,
        task_workspaces: data.join("task-workspaces"),
        bot,
        thread,
        attached,
        texts,
        turn_started,
    }
}

/// The folder `attach_file`'s 404 sends the bot to: the first folder it may read from.
pub(crate) fn working_folder(places: &source::Places) -> Option<String> {
    places
        .roots
        .first()
        .map(|root| root.to_string_lossy().into_owned())
}

/// `attachNotFound` of pinned Node's server/bot-attachment.ts.
pub(crate) fn not_found_words(requested: &str, folder: Option<&str>) -> String {
    let place = folder.map_or_else(
        || "your working folder".to_owned(),
        |folder| format!("{folder} (your working folder)"),
    );
    format!("No file was found at {requested}. Save it under {place} and pass its exact path.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_roots_are_the_conversations_folder_or_the_bots_then_its_workspace() {
        let snapshot = json!({"bots": [{"id": "b", "cwd": "/proj", "tasks": [
            {"threadId": "t1"}, {"threadId": "t2", "cwd": "/own/t2"}, {"threadId": "t3", "cwd": null}]}]});
        let snapshot = snapshot.as_object().unwrap();
        let (data, store) = (Path::new("/d"), Path::new("/d/attachments"));
        let roots =
            |thread: &'static str| places(snapshot, data, store, ("b", thread), &[], None).roots;
        assert_eq!(
            roots("t1"),
            [PathBuf::from("/proj"), PathBuf::from("/d/workspaces/b")]
        );
        assert_eq!(
            roots("t2"),
            [PathBuf::from("/own/t2"), PathBuf::from("/d/workspaces/b")]
        );
        assert_eq!(roots("t3"), [PathBuf::from("/d/workspaces/b")]);
        assert_eq!(
            roots("missing"),
            [PathBuf::from("/proj"), PathBuf::from("/d/workspaces/b")]
        );
    }

    #[test]
    fn a_404_names_the_first_folder_or_says_the_working_folder() {
        assert_eq!(
            not_found_words("x.txt", Some("/w")),
            "No file was found at x.txt. Save it under /w (your working folder) and pass its exact path."
        );
        assert_eq!(
            not_found_words("x.txt", None),
            "No file was found at x.txt. Save it under your working folder and pass its exact path."
        );
    }
}
