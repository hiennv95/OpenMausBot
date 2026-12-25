//! Files a bot links from its workspace: where pinned Node looks for them (`messageFileRootsForThread`,
//! server/index.ts), the delivered copy it falls back to (`deliveredCopy`, server/bot-attachment.ts) and the owner's
//! explicit open outside the workspace (server/outside-file-guard.ts, `openOutsideWorkspaceMessageFile`).

use super::{Attempt, Failure, Opened, in_secret_folder, open_canonical, outside, reference};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

fn owns(owner: &Value, thread: &str) -> bool {
    owner["threadId"] == thread
        || owner["tasks"]
            .as_array()
            .is_some_and(|tasks| tasks.iter().any(|task| task["threadId"] == thread))
}

fn task<'a>(owner: &'a Value, thread: &str) -> Option<&'a Value> {
    owner["tasks"]
        .as_array()?
        .iter()
        .find(|task| task["threadId"] == thread)
}

fn listed<'a>(snapshot: &'a Map<String, Value>, kind: &str) -> &'a [Value] {
    snapshot
        .get(kind)
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
}

/// The bot that owns `thread` directly.
pub(super) fn thread_bot(snapshot: &Map<String, Value>, thread: &str) -> Option<String> {
    listed(snapshot, "bots")
        .iter()
        .find(|bot| owns(bot, thread))
        .and_then(|bot| bot["id"].as_str().map(str::to_owned))
}

/// `messageFileRootsForThread(sender, thread)`: the conversation's folder (pinned, else configured), the sender's
/// workspace, then the attachment store.
pub(super) fn roots_for(
    snapshot: &Map<String, Value>,
    data: &Path,
    sender: &str,
    thread: &str,
) -> Vec<PathBuf> {
    fn string(value: Option<&Value>) -> Option<Option<&str>> {
        value.map(Value::as_str)
    }
    let (pinned, configured): (Option<Option<&str>>, Option<&str>) = if let Some(bot) =
        listed(snapshot, "bots")
            .iter()
            .find(|bot| owns(bot, thread))
    {
        (
            string(task(bot, thread).and_then(|task| task.get("cwd"))),
            bot["cwd"].as_str(),
        )
    } else if let Some(group) = listed(snapshot, "groups")
        .iter()
        .find(|group| owns(group, thread))
    {
        let pinned = match task(group, thread) {
            Some(task) => string(task.get("pinnedCwd")),
            None if group["threadId"] == thread => string(group.get("pinnedCwd")),
            None => None,
        };
        (pinned, group["cwd"].as_str())
    } else {
        (None, None)
    };
    let conversation = match pinned {
        None => configured,
        Some(pinned) => pinned,
    };
    let mut roots: Vec<PathBuf> = Vec::new();
    for root in conversation.map(PathBuf::from).into_iter().chain([
        data.join("workspaces").join(sender),
        data.join("attachments"),
    ]) {
        if !roots.contains(&root) {
            roots.push(root);
        }
    }
    roots
}

/// The roots of a bot link in `message`, or the words that refuse it.
pub(super) fn roots(
    snapshot: &Map<String, Value>,
    data: &Path,
    thread: &str,
    message: &Value,
) -> Result<Vec<PathBuf>, &'static str> {
    let sender = thread_bot(snapshot, thread)
        .or_else(|| message["from"]["botId"].as_str().map(str::to_owned))
        .filter(|sender| !sender.is_empty())
        .ok_or("the file's bot author could not be verified")?;
    let mut roots = roots_for(snapshot, data, &sender, thread);
    if let Some(run) = message["automation"]["executionThreadId"]
        .as_str()
        .filter(|run| !run.is_empty())
        && thread_bot(snapshot, run).as_deref() == Some(sender.as_str())
    {
        for root in roots_for(snapshot, data, &sender, run) {
            if !roots.contains(&root) {
                roots.push(root);
            }
        }
    }
    Ok(roots)
}

/// `sourceFileLink`.
fn source_file_link(path: &str) -> String {
    if path.len() >= 5 && path[..5].eq_ignore_ascii_case("file:") {
        return path.to_owned();
    }
    path.replace('%', "%25")
        .replace('?', "%3F")
        .replace('#', "%23")
}

/// `deliveredCopy`: the one attachment the reply's author sent back to the last non-bot message that the link names
/// by its source, else by its file name.
pub(super) fn delivered_copy<'a>(
    messages: &'a [Value],
    reply: &'a Value,
    name: &str,
    href: &str,
) -> Option<&'a Value> {
    let by_id: HashMap<&str, &Value> = messages
        .iter()
        .filter_map(|message| Some((message["id"].as_str()?, message)))
        .collect();
    let author = reply.get("from").and_then(|from| from.get("botId"));
    let wanted = reference::identity(href, true);
    let mut in_scope: Vec<&Value> = Vec::new();
    let mut current = Some(reply);
    let mut steps = 0;
    while let Some(message) = current.filter(|message| message["role"] == "bot") {
        steps += 1;
        if steps > messages.len() + 1 {
            break;
        }
        if message.get("from").and_then(|from| from.get("botId")) == author {
            in_scope.extend(
                message["attachments"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|attachment| attachment["kind"] != "audio"),
            );
        }
        current = message["parentId"]
            .as_str()
            .and_then(|parent| by_id.get(parent).copied());
    }
    if let Some(wanted) = wanted {
        let by_source: Vec<&Value> = in_scope
            .iter()
            .copied()
            .filter(|attachment| {
                attachment["source"]
                    .as_str()
                    .filter(|source| !source.is_empty())
                    .and_then(|source| reference::identity(&source_file_link(source), true))
                    .is_some_and(|identity| identity == wanted)
            })
            .collect();
        match by_source.as_slice() {
            [one] => return Some(one),
            [] => {}
            _ => return None,
        }
    }
    let by_name: Vec<&Value> = in_scope
        .into_iter()
        .filter(|attachment| attachment["name"] == name)
        .collect();
    match by_name.as_slice() {
        [one] => Some(one),
        _ => None,
    }
}

const SECRET_NAME_PREFIXES: [&str; 5] =
    ["id_rsa", "id_ed25519", "id_ecdsa", "id_dsa", "credentials"];
const SECRET_EXTENSIONS: [&str; 13] = [
    ".pem",
    ".key",
    ".p12",
    ".pfx",
    ".p8",
    ".kdbx",
    ".kdb",
    ".ppk",
    ".jks",
    ".keystore",
    ".asc",
    ".gpg",
    ".env",
];
const MAC_BROWSERS: [&str; 12] = [
    "Google/Chrome",
    "Google/Chrome Beta",
    "Google/Chrome Canary",
    "Chromium",
    "BraveSoftware",
    "Microsoft Edge",
    "Firefox",
    "Arc",
    "Vivaldi",
    "com.operasoftware.Opera",
    "Orion",
    "Zen",
];

fn home() -> Option<String> {
    let home = std::env::var("HOME").ok().filter(|home| !home.is_empty())?;
    Some(
        std::fs::canonicalize(&home)
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or(home),
    )
}

/// `outsideFileRefused` for this computer: a hidden part anywhere on the path, a key-like name or a secret store.
pub(super) fn outside_refused(path: &str) -> bool {
    let parts: Vec<&str> = path
        .split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .collect();
    if parts.iter().any(|part| part.starts_with('.')) {
        return true;
    }
    let name = parts.last().copied().unwrap_or_default().to_lowercase();
    if SECRET_NAME_PREFIXES
        .iter()
        .any(|prefix| name.starts_with(prefix))
        || SECRET_EXTENSIONS
            .iter()
            .any(|extension| name.ends_with(extension))
    {
        return true;
    }
    let folds = cfg!(target_os = "macos");
    let lowered = |path: &str| {
        let slashed = path.replace('\\', "/");
        let slashed = slashed.trim_end_matches('/');
        if folds {
            slashed.to_lowercase()
        } else {
            slashed.to_owned()
        }
    };
    let stores: Vec<String> = match (cfg!(target_os = "macos"), home()) {
        (true, Some(home)) => [
            format!("{home}/Library/Keychains"),
            "/Library/Keychains".to_owned(),
            format!("{home}/Library/Cookies"),
        ]
        .into_iter()
        .chain(
            MAC_BROWSERS
                .iter()
                .map(|browser| format!("{home}/Library/Application Support/{browser}")),
        )
        .collect(),
        (true, None) => vec!["/Library/Keychains".to_owned()],
        _ => Vec::new(),
    };
    let target = lowered(path);
    stores.iter().any(|store| {
        let root = lowered(store);
        target == root || target.starts_with(&format!("{root}/"))
    })
}

/// The data folders an owner's outside open never reaches: the workspace and `OMB_USER_DATA`.
pub(super) fn refused_roots(data: &Path) -> Vec<PathBuf> {
    let mut roots = vec![data.to_path_buf()];
    if let Some(user_data) = std::env::var_os("OMB_USER_DATA").filter(|value| !value.is_empty()) {
        roots.push(PathBuf::from(user_data));
    }
    roots
        .iter()
        .filter_map(|root| std::fs::canonicalize(root).ok())
        .collect()
}

/// `resolveAbsoluteLocalHref`.
fn absolute_local(href: &str) -> Result<PathBuf, Failure> {
    let requested = reference::path(href, false, false)?;
    if !requested.starts_with('/') || requested.starts_with("//") {
        return Err(outside());
    }
    Ok(reference::resolve(Path::new("/"), Path::new(&requested)))
}

fn refused_place(path: &Path, refused: &[PathBuf]) -> bool {
    outside_refused(&path.to_string_lossy()) || refused.iter().any(|root| path.starts_with(root))
}

/// `canOpenOutsideWorkspaceMessageFile`.
pub(super) fn can_open_outside(href: &str, refused: &[PathBuf]) -> bool {
    let Ok(candidate) = absolute_local(href) else {
        return false;
    };
    let Ok(canonical) = std::fs::canonicalize(&candidate) else {
        return false;
    };
    std::fs::metadata(&canonical).is_ok_and(|metadata| metadata.is_file())
        && !in_secret_folder(&canonical)
        && !outside_refused(&candidate.to_string_lossy())
        && !refused_place(&canonical, refused)
}

/// `openOutsideWorkspaceMessageFile`.
pub(super) fn open_outside(href: &str, refused: &[PathBuf], max: u64) -> Result<Opened, Failure> {
    let candidate = absolute_local(href)?;
    let unavailable = || Failure::new(404, "the linked file is unavailable");
    let before = std::fs::canonicalize(&candidate).map_err(|_| unavailable())?;
    if outside_refused(&candidate.to_string_lossy()) || refused_place(&before, refused) {
        return Err(outside());
    }
    match open_canonical(&candidate, &before, max, &|after| {
        !refused_place(after, refused)
    }) {
        Ok(opened) => Ok(opened),
        Err(Attempt::Failed(failure)) => Err(failure),
        Err(Attempt::Skipped) => Err(unavailable()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_reply_without_an_author_finds_the_copy_its_parent_delivered() {
        let messages = vec![
            json!({"id": "u", "role": "user", "kind": "text", "text": "hi"}),
            json!({"id": "sent", "parentId": "u", "role": "bot", "kind": "text", "text": "sent it",
                "attachments": [{"kind": "file", "path": "n.txt", "name": "delivered.txt", "bytes": 100, "mime": "text/plain"}]}),
            json!({"id": "reply", "parentId": "sent", "role": "bot", "kind": "text", "text": "[again](out/delivered.txt)"}),
        ];
        let name = reference::file_name("out/delivered.txt").expect("a name");
        assert_eq!(name, "delivered.txt");
        let copy = delivered_copy(&messages, &messages[2], &name, "out/delivered.txt");
        assert_eq!(copy.map(|copy| copy["path"].clone()), Some(json!("n.txt")));
    }

    #[test]
    fn the_roots_follow_the_conversation_then_the_sender() {
        let snapshot = json!({
            "bots": [{"id": "b", "threadId": "t0", "cwd": "/proj", "tasks": [{"threadId": "t1", "cwd": "/own"}, {"threadId": "t2", "cwd": null}]}],
            "groups": [{"id": "g", "threadId": "r0", "cwd": "/room", "pinnedCwd": "/pin", "tasks": [{"threadId": "r1"}]}],
        });
        let snapshot = snapshot.as_object().unwrap();
        let data = Path::new("/d");
        let roots = |thread| roots_for(snapshot, data, "s", thread);
        let tail = [
            PathBuf::from("/d/workspaces/s"),
            PathBuf::from("/d/attachments"),
        ];
        assert_eq!(roots("t0"), [&[PathBuf::from("/proj")][..], &tail].concat());
        assert_eq!(roots("t1"), [&[PathBuf::from("/own")][..], &tail].concat());
        assert_eq!(roots("t2"), tail);
        assert_eq!(roots("r0"), [&[PathBuf::from("/pin")][..], &tail].concat());
        assert_eq!(roots("r1"), [&[PathBuf::from("/room")][..], &tail].concat());
        assert_eq!(roots("none"), tail);
    }

    #[test]
    fn a_copy_is_found_by_source_then_by_one_name() {
        let messages = vec![
            json!({"id": "u", "role": "user"}),
            json!({"id": "a", "role": "bot", "parentId": "u", "from": {"botId": "b"},
                "attachments": [{"kind": "file", "path": "/s/1", "name": "r.md", "source": "/w/out/r.md"}]}),
            json!({"id": "c", "role": "bot", "parentId": "a", "from": {"botId": "b"}, "text": "[r](out/r.md)"}),
        ];
        let reply = &messages[2];
        assert_eq!(
            delivered_copy(&messages, reply, "r.md", "/w/out/r.md").unwrap()["path"],
            "/s/1"
        );
        assert_eq!(
            delivered_copy(&messages, reply, "r.md", "out/r.md").unwrap()["path"],
            "/s/1"
        );
        assert!(delivered_copy(&messages, reply, "x.md", "out/x.md").is_none());
    }

    #[test]
    fn hidden_key_like_and_store_paths_are_refused() {
        assert!(outside_refused("/Users/a/.ssh/config"));
        assert!(outside_refused("/Users/a/id_rsa.pub"));
        assert!(outside_refused("/Users/a/notes.PEM"));
        assert!(outside_refused("/Users/a/Credentials.txt"));
        assert!(!outside_refused("/Users/a/Documents/report.pdf"));
    }
}
