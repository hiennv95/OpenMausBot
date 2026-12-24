//! The record of files that travelled with hand-offs, `handoff-files.json` in the data folder, in the format pinned Node writes
//! (server/host/handoff-files.ts): the other server opens it as it stands. It is kept as JSON values so a field Rust does not
//! know keeps its place when the file is written again.
use omb_backend::harness_mcp::files::{
    BYTES_PER_ASSIGNMENT, BYTES_PER_DAY, FILES_PER_ASSIGNMENT, FILES_PER_DAY, IMAGE_BYTES_SHOWN,
    IMAGES_SHOWN, KEPT_BATCHES, KEPT_MS, day_full, escape_attribute, note, peer_name, sized,
};
use serde_json::{Map, Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use super::inbox;

const FILE: &str = "handoff-files.json";

/// What of an assignment this record needs.
pub(crate) struct Node {
    pub id: String,
    pub bot_id: String,
    pub thread_id: String,
    pub parent_id: Option<String>,
    pub completed: bool,
    pub mode: String,
    pub reply: String,
}

impl Node {
    pub(crate) fn of(row: &Map<String, Value>) -> Self {
        let text = |value: &Value| value.as_str().unwrap_or("").to_owned();
        Self {
            id: text(&row["id"]),
            bot_id: text(&row["assignee"]["botId"]),
            thread_id: text(&row["assignee"]["destination"]["threadId"]),
            parent_id: row
                .get("parentId")
                .and_then(Value::as_str)
                .map(str::to_owned),
            completed: row.get("status").and_then(Value::as_str) == Some("completed"),
            mode: row
                .get("mode")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            reply: row
                .get("reply")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
        }
    }
}

/// What the turn about to start is told of files, and how to take back "told once" for a turn that did not run to its end.
pub(crate) struct Told {
    pub text: String,
    told: Vec<(String, Option<Value>)>,
}

#[derive(Default)]
pub(crate) struct Ledger {
    state: Mutex<Option<Value>>,
}

fn lock(state: &Mutex<Option<Value>>) -> MutexGuard<'_, Option<Value>> {
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn load(dir: &Path) -> Value {
    let read: Option<Value> = std::fs::read(dir.join(FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    let batches = read
        .as_ref()
        .and_then(|value| value["batches"].as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .filter(|batch| batch["files"].is_array())
        .collect::<Vec<_>>();
    let days = read
        .as_ref()
        .and_then(|value| value["days"].as_object().cloned())
        .unwrap_or_default();
    json!({"batches": batches, "days": days})
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

fn base(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn files_of(batch: &Value) -> &[Value] {
    batch["files"].as_array().map_or(&[], Vec::as_slice)
}

fn bytes_of(files: &[Value]) -> u64 {
    files
        .iter()
        .map(|file| file["bytes"].as_u64().unwrap_or(0))
        .sum()
}

fn day_of(now: u64) -> String {
    jiff::Timestamp::from_millisecond(i64::try_from(now).unwrap_or(0))
        .map_or_else(|_| String::new(), |time| time.to_string()[..10].to_owned())
}

/// The state of a place's inbox and attachment folders the copies are made in.
pub(crate) struct Place<'a> {
    pub dir: &'a Path,
    pub now: u64,
}

impl Ledger {
    fn with<T>(&self, dir: &Path, act: impl FnOnce(&mut Value) -> T) -> T {
        let mut state = lock(&self.state);
        act(state.get_or_insert_with(|| load(dir)))
    }

    fn batch_index(ledger: &Value, assignment: &str, way: &str) -> Option<usize> {
        ledger["batches"].as_array()?.iter().position(|batch| {
            text(batch, "assignmentId") == assignment && text(batch, "way") == way
        })
    }

    fn remove_copies(batches: &[Value]) {
        for batch in batches {
            if let Some(placed) = batch["placed"].as_object() {
                for path in placed.keys() {
                    inbox::remove_copy(Path::new(path));
                }
            }
        }
    }

    /// Writes the record and reports whether it landed: a caller that tells the person what happened must not promise a notice the
    /// record will not carry across a restart.
    fn save(ledger: &mut Value, place: &Place) -> bool {
        let oldest = place.now.saturating_sub(KEPT_MS);
        let today = day_of(place.now);
        let all = ledger["batches"].as_array().cloned().unwrap_or_default();
        let live: Vec<Value> = all
            .iter()
            .filter(|batch| batch["at"].as_u64().is_some_and(|at| at >= oldest))
            .cloned()
            .collect();
        let kept: Vec<Value> = live[live.len().saturating_sub(KEPT_BATCHES)..].to_vec();
        if kept.len() != all.len() {
            let dropped: Vec<Value> = all
                .iter()
                .filter(|batch| !kept.contains(batch))
                .cloned()
                .collect();
            Self::remove_copies(&dropped);
        }
        ledger["batches"] = Value::Array(kept);
        if let Some(days) = ledger["days"].as_object_mut() {
            days.retain(|_, day| text(day, "day") == today);
        }
        let file = place.dir.join(FILE);
        let temporary = place
            .dir
            .join(format!("{FILE}.{}.tmp", uuid::Uuid::new_v4()));
        let written = (|| {
            let mut out = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)?;
            out.set_permissions(std::fs::Permissions::from_mode(0o600))?;
            out.write_all(ledger.to_string().as_bytes())?;
            out.sync_all()?;
            std::fs::rename(&temporary, &file)
        })();
        if let Err(cause) = &written {
            let _ = std::fs::remove_file(&temporary);
            eprintln!("handoff files: could not save the record: {cause}");
        }
        written.is_ok()
    }

    pub(crate) fn save_now(&self, place: &Place) -> bool {
        self.with(place.dir, |ledger| Self::save(ledger, place))
    }

    fn today(ledger: &Value, bot: &str, now: u64) -> (String, u64, u64) {
        let day = day_of(now);
        let known = &ledger["days"][bot];
        if text(known, "day") == day {
            (
                day,
                known["files"].as_u64().unwrap_or(0),
                known["bytes"].as_u64().unwrap_or(0),
            )
        } else {
            (day, 0, 0)
        }
    }

    /// Takes `files` files and `bytes` bytes of this bot's day in one step, so parallel calls cannot each see room for themselves.
    /// Answers why not, in words for the model, when the day has no room; then nothing is taken.
    pub(crate) fn reserve_day(
        &self,
        place: &Place,
        bot: &str,
        files: u64,
        bytes: u64,
    ) -> Option<String> {
        self.with(place.dir, |ledger| {
            Self::reserve(ledger, place.now, bot, files, bytes)
        })
    }

    fn reserve(ledger: &mut Value, now: u64, bot: &str, files: u64, bytes: u64) -> Option<String> {
        let (day, used_files, used_bytes) = Self::today(ledger, bot, now);
        if used_files + files > FILES_PER_DAY || used_bytes + bytes > BYTES_PER_DAY {
            return Some(day_full(used_files, used_bytes));
        }
        ledger["days"][bot] =
            json!({"day": day, "files": used_files + files, "bytes": used_bytes + bytes});
        None
    }

    pub(crate) fn release_day(&self, place: &Place, bot: &str, files: u64, bytes: u64) {
        self.with(place.dir, |ledger| {
            let (day, used_files, used_bytes) = Self::today(ledger, bot, place.now);
            ledger["days"][bot] = json!({"day": day, "files": used_files.saturating_sub(files), "bytes": used_bytes.saturating_sub(bytes)});
        });
    }

    /// The files this assignment was handed out with. One record for each assignment: a repeat is not recorded again. The sender's
    /// day was charged when the call reserved it.
    pub(crate) fn sent(
        &self,
        place: &Place,
        assignment: &str,
        from: (&str, &str),
        files: &[Value],
    ) {
        if files.is_empty() {
            return;
        }
        self.with(place.dir, |ledger| {
            if Self::batch_index(ledger, assignment, "sent").is_some() {
                return;
            }
            let batch = json!({"assignmentId": assignment, "way": "sent", "from": {"botId": from.0, "name": from.1}, "files": files, "at": place.now});
            ledger["batches"].as_array_mut().expect("batches").push(batch);
            Self::save(ledger, place);
        });
    }

    /// A file the bot working on an assignment attached to its chat: it goes back with the result. False when it does not (no
    /// requester waits for a result, or the assignment already carries its limit).
    pub(crate) fn attached(
        &self,
        place: &Place,
        node: &Node,
        bot_name: Option<&str>,
        attachment: &Value,
        bytes: u64,
    ) -> bool {
        if node.parent_id.is_none()
            || node.mode == "notify"
            || node.reply == "none"
            || text(attachment, "kind") == "audio"
        {
            return false;
        }
        self.with(place.dir, |ledger| {
            let path = text(attachment, "path");
            let all: Vec<Value> = ledger["batches"].as_array().into_iter().flatten().filter(|batch| text(batch, "assignmentId") == node.id).flat_map(|batch| files_of(batch).to_vec()).collect();
            if all.iter().any(|passed| text(passed, "path") == path) {
                return true;
            }
            if all.len() >= FILES_PER_ASSIGNMENT || bytes_of(&all) + bytes > BYTES_PER_ASSIGNMENT {
                return false;
            }
            if Self::reserve(ledger, place.now, &node.bot_id, 1, bytes).is_some() {
                return false;
            }
            let name = Some(text(attachment, "name")).filter(|name| !name.is_empty()).unwrap_or_else(|| base(path));
            let passed = json!({"kind": text(attachment, "kind"), "path": path, "name": name, "mime": text(attachment, "mime"), "bytes": bytes});
            match Self::batch_index(ledger, &node.id, "returned") {
                Some(at) => ledger["batches"][at]["files"].as_array_mut().expect("files").push(passed),
                None => {
                    let from = json!({"botId": node.bot_id, "name": bot_name.unwrap_or("Teammate")});
                    ledger["batches"].as_array_mut().expect("batches").push(json!({"assignmentId": node.id, "way": "returned", "from": from, "files": [passed], "at": place.now}));
                }
            }
            Self::save(ledger, place);
            true
        })
    }

    /// The chips of a hand-off line, as the row's `attachments`.
    pub(crate) fn sent_with(&self, dir: &Path, assignment: &str) -> Vec<Value> {
        self.with(dir, |ledger| {
            Self::chips(
                Self::batch_index(ledger, assignment, "sent").map(|at| &ledger["batches"][at]),
            )
        })
    }

    fn chips(batch: Option<&Value>) -> Vec<Value> {
        let Some(batch) = batch else {
            return Vec::new();
        };
        files_of(batch)
            .iter()
            .map(|file| json!({"kind": text(file, "kind"), "path": text(file, "path"), "mime": text(file, "mime"), "name": text(file, "name")}))
            .collect()
    }

    fn returned_at(
        ledger: &Value,
        child: &Node,
        parent_exists: bool,
        withheld: bool,
    ) -> Option<usize> {
        if !parent_exists || !child.completed || withheld {
            return None;
        }
        Self::batch_index(ledger, &child.id, "returned")
    }

    /// The chips of the line that shows a teammate's result to its requester's conversation.
    pub(crate) fn returned_with(&self, dir: &Path, child: &Node, withheld: bool) -> Vec<Value> {
        self.with(dir, |ledger| {
            Self::chips(
                Self::returned_at(ledger, child, true, withheld).map(|at| &ledger["batches"][at]),
            )
        })
    }

    fn stored(path: &str, attachments: &Path) -> bool {
        let path = real(path);
        path.parent() == Some(attachments) && path.exists()
    }

    /// Copies a batch's files into the receiver's inbox, once each, and answers their lines. A picture's tag stands on a line of
    /// its own, after a blank one: only such a tag becomes an image the engine sees.
    fn deliver(
        ledger: &mut Value,
        batch: usize,
        files: &[(usize, Value)],
        to: (&str, &str),
        shown: &mut (usize, u64),
        place: &Place,
        own_folder: bool,
    ) -> Vec<String> {
        let (from_name, from_id, assignment, returned) = {
            let one = &ledger["batches"][batch];
            (
                text(&one["from"], "name").to_owned(),
                text(&one["from"], "botId").to_owned(),
                text(one, "assignmentId").to_owned(),
                text(one, "way") == "returned",
            )
        };
        let (from_part, assignment_part) = (
            inbox::sender_part(&from_name, &from_id),
            inbox::assignment_part(&assignment, returned),
        );
        ledger["batches"][batch]["to"] = json!({"botId": to.0, "threadId": to.1});
        let names = inbox::file_names(
            &files_of(&ledger["batches"][batch])
                .iter()
                .map(|passed| text(passed, "name").to_owned())
                .collect::<Vec<_>>(),
        );
        let attachments = place.dir.join("attachments");
        let root = own_task_folder(place.dir, to.0, to.1);
        if !ledger["batches"][batch]["placed"].is_object() {
            ledger["batches"][batch]["placed"] = json!({});
        }
        let mut lines = Vec::new();
        let mut pictures = Vec::new();
        for (index, passed) in files {
            let name = &names[*index];
            let path = text(passed, "path");
            let (mime, bytes, kind) = (
                text(passed, "mime"),
                passed["bytes"].as_u64().unwrap_or(0),
                text(passed, "kind"),
            );
            if !Self::stored(path, &attachments) {
                lines.push(format!(
                    "- {name}: no longer kept; ask @{} to send it again if you need it",
                    peer_name(&from_name)
                ));
                continue;
            }
            let landed = root.as_ref().and_then(|root| {
                let home = std::fs::canonicalize(root).unwrap_or_else(|_| root.clone());
                let target = inbox::folder_of(&home, &from_part, &assignment_part).join(name);
                let target_text = target.to_string_lossy().into_owned();
                let same = ledger["batches"][batch]["placed"][&target_text].as_str()
                    == Some(base(path))
                    && target.exists();
                if same {
                    return Some(target);
                }
                let placed = crate::workspace::attachments::open_attachment(&real(path))
                    .map_err(|cause| cause.to_string())
                    .and_then(|mut source| {
                        inbox::place(
                            &home,
                            (&from_part, &assignment_part),
                            false,
                            &mut source,
                            name,
                        )
                        .map_err(|cause| cause.to_string())
                    });
                match placed {
                    Ok(landed) => {
                        ledger["batches"][batch]["placed"][landed.to_string_lossy().as_ref()] =
                            json!(base(path));
                        Some(landed)
                    }
                    Err(cause) => {
                        eprintln!(
                            "handoff files: {name} was not copied into {}: {cause}",
                            home.display()
                        );
                        None
                    }
                }
            });
            let picture =
                kind == "image" && shown.0 < IMAGES_SHOWN && shown.1 + bytes <= IMAGE_BYTES_SHOWN;
            if picture {
                shown.0 += 1;
                shown.1 += bytes;
            }
            let tag = |kind: &str| {
                format!(
                    "<attached-{kind} path=\"{}\" name=\"{}\" />",
                    escape_attribute(path),
                    escape_attribute(name)
                )
            };
            let read = landed.as_ref().map(|landed| {
                if own_folder {
                    inbox::display_path(
                        &from_part,
                        &assignment_part,
                        landed
                            .file_name()
                            .and_then(|name| name.to_str())
                            .unwrap_or(""),
                    )
                } else {
                    landed.to_string_lossy().into_owned()
                }
            });
            lines.push(match read {
                Some(read) => format!("- {read} ({mime}, {})", sized(bytes)),
                None => format!("- {name} ({mime}, {}) {}", sized(bytes), tag("file")),
            });
            if picture {
                pictures.push(String::new());
                pictures.push(tag("image"));
            }
        }
        lines.extend(pictures);
        lines
    }

    /// What the turn about to start for `node` is told about files, with the copies made. The brief's files ride every turn that
    /// carries the brief; returned files are told once, to the turn their results resume.
    pub(crate) fn for_turn(
        &self,
        place: &Place,
        node: &Node,
        resumed: bool,
        rerun: bool,
        children: &[(Node, bool)],
        own_folder: bool,
    ) -> Told {
        let to = (node.bot_id.as_str(), node.thread_id.as_str());
        self.with(place.dir, |ledger| {
            let mut shown = (0usize, 0u64);
            let mut notes = Vec::new();
            let mut told = Vec::new();
            if !resumed {
                let batch = node
                    .parent_id
                    .as_ref()
                    .and_then(|_| Self::batch_index(ledger, &node.id, "sent"));
                if let Some(batch) = batch {
                    let all: Vec<(usize, Value)> = files_of(&ledger["batches"][batch])
                        .iter()
                        .cloned()
                        .enumerate()
                        .collect();
                    let lines =
                        Self::deliver(ledger, batch, &all, to, &mut shown, place, own_folder);
                    notes.push(note(
                        text(&ledger["batches"][batch]["from"], "name"),
                        true,
                        &lines,
                        all.len(),
                    ));
                }
            } else {
                for (child, withheld) in children {
                    let Some(batch) = Self::returned_at(ledger, child, true, *withheld) else {
                        continue;
                    };
                    let listed = ledger["batches"][batch].get("listed").cloned();
                    let from = if rerun {
                        0
                    } else {
                        listed.as_ref().and_then(Value::as_u64).unwrap_or(0) as usize
                    };
                    let fresh: Vec<(usize, Value)> = files_of(&ledger["batches"][batch])
                        .iter()
                        .cloned()
                        .enumerate()
                        .skip(from)
                        .collect();
                    if fresh.is_empty() {
                        continue;
                    }
                    told.push((child.id.clone(), listed));
                    let total = files_of(&ledger["batches"][batch]).len();
                    ledger["batches"][batch]["listed"] = json!(total);
                    let lines =
                        Self::deliver(ledger, batch, &fresh, to, &mut shown, place, own_folder);
                    notes.push(note(
                        text(&ledger["batches"][batch]["from"], "name"),
                        false,
                        &lines,
                        fresh.len(),
                    ));
                }
            }
            if !notes.is_empty() {
                Self::save(ledger, place);
            }
            Told {
                text: notes.join("\n\n"),
                told,
            }
        })
    }

    pub(crate) fn undo(&self, place: &Place, told: &Told) {
        if told.told.is_empty() {
            return;
        }
        self.with(place.dir, |ledger| {
            for (assignment, before) in &told.told {
                let Some(at) = Self::batch_index(ledger, assignment, "returned") else {
                    continue;
                };
                let one = ledger["batches"][at].as_object_mut().expect("batch");
                match before {
                    Some(listed) => {
                        one.insert("listed".to_owned(), listed.clone());
                    }
                    None => {
                        one.shift_remove("listed");
                    }
                }
            }
            Self::save(ledger, place);
        });
    }

    /// Whether the turn about to start for `node` has files to be told of. Read at once, so a turn with none starts exactly as
    /// it would without them.
    pub(crate) fn awaits(
        &self,
        dir: &Path,
        node: &Node,
        resumed: bool,
        rerun: bool,
        children: &[(Node, bool)],
    ) -> bool {
        self.with(dir, |ledger| {
            if !resumed {
                return node.parent_id.is_some()
                    && Self::batch_index(ledger, &node.id, "sent").is_some();
            }
            children.iter().any(|(child, withheld)| {
                Self::returned_at(ledger, child, true, *withheld).is_some_and(|batch| {
                    let one = &ledger["batches"][batch];
                    files_of(one).len() as u64
                        > if rerun {
                            0
                        } else {
                            one["listed"].as_u64().unwrap_or(0)
                        }
                })
            })
        })
    }

    /// A deleted conversation or bot: the inbox copies made for it go, in its own folder. The app keeps the rest of a
    /// conversation's folder, which holds what the bot made for the person.
    pub(crate) fn forget(&self, place: &Place, bot: Option<&str>, thread: Option<&str>) {
        self.with(place.dir, |ledger| {
            let mine: Vec<usize> = ledger["batches"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
                .filter(|(_, batch)| {
                    let to = &batch["to"];
                    to.is_object()
                        && match thread {
                            Some(thread) => text(to, "threadId") == thread,
                            None => text(to, "botId") == bot.unwrap_or("\0"),
                        }
                })
                .map(|(at, _)| at)
                .collect();
            let removed: Vec<Value> = mine
                .iter()
                .map(|at| ledger["batches"][*at].clone())
                .collect();
            Self::remove_copies(&removed);
            for at in &mine {
                if let Some(batch) = ledger["batches"][*at].as_object_mut() {
                    batch.shift_remove("placed");
                    batch.shift_remove("to");
                }
            }
            let root = place.dir.join("task-workspaces");
            let names = |folder: &Path| -> Vec<String> {
                std::fs::read_dir(folder)
                    .map(|entries| {
                        entries
                            .flatten()
                            .filter_map(|entry| entry.file_name().into_string().ok())
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let bots = match bot {
                Some(bot) if thread.is_none() => vec![bot.to_owned()],
                _ => names(&root),
            };
            for bot in bots {
                let threads = match thread {
                    Some(thread) => vec![thread.to_owned()],
                    None => names(&root.join(&bot)),
                };
                for thread in threads {
                    if is_own(place.dir, &bot, &thread) {
                        inbox::remove_inbox(&root.join(&bot).join(&thread));
                    }
                }
            }
            if !mine.is_empty() {
                Self::save(ledger, place);
            }
        });
    }

    /// The paths an assignment was handed out with, in order.
    pub(crate) fn sent_paths(&self, dir: &Path, assignment: &str) -> Option<Vec<String>> {
        self.with(dir, |ledger| {
            let at = Self::batch_index(ledger, assignment, "sent")?;
            Some(
                files_of(&ledger["batches"][at])
                    .iter()
                    .map(|file| text(file, "path").to_owned())
                    .collect(),
            )
        })
    }

    /// The paths a hand-off still carries, so a refused call never takes them away.
    pub(crate) fn named(&self, dir: &Path) -> std::collections::HashSet<String> {
        self.with(dir, |ledger| {
            ledger["batches"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|batch| {
                    files_of(batch)
                        .iter()
                        .map(|file| text(file, "path").to_owned())
                        .collect::<Vec<_>>()
                })
                .collect()
        })
    }
}

use std::os::unix::fs::PermissionsExt as _;

/// A stored file's path as the data folder is configured (what rows and the ledger keep, as pinned Node does) is the same folder
/// as its resolved one; this is the resolved path.
pub(crate) fn real(path: &str) -> PathBuf {
    let path = Path::new(path);
    match (
        path.parent()
            .and_then(|parent| std::fs::canonicalize(parent).ok()),
        path.file_name(),
    ) {
        (Some(parent), Some(name)) => parent.join(name),
        _ => path.to_owned(),
    }
}

/// The receiving conversation's own folder, made if need be; none when it cannot be.
pub(crate) fn own_task_folder(data: &Path, bot: &str, thread: &str) -> Option<PathBuf> {
    let valid = |id: &str| {
        (1..=128).contains(&id.len())
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    };
    if !valid(bot) || !valid(thread) {
        return None;
    }
    let folder = data.join("task-workspaces").join(bot).join(thread);
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode_700()
        .create(&folder)
        .ok()?;
    is_own(data, bot, thread).then_some(folder)
}

/// Security: a bot can put a link where its conversation's folder was; files are never copied or removed through one.
fn is_own(data: &Path, bot: &str, thread: &str) -> bool {
    let root = data.join("task-workspaces");
    let Ok(real) = std::fs::canonicalize(&root) else {
        return false;
    };
    std::fs::canonicalize(root.join(bot).join(thread))
        .is_ok_and(|folder| folder == real.join(bot).join(thread))
}

trait Mode700 {
    fn mode_700(&mut self) -> &mut Self;
}

impl Mode700 for std::fs::DirBuilder {
    fn mode_700(&mut self) -> &mut Self {
        std::os::unix::fs::DirBuilderExt::mode(self, 0o700)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000_000;

    fn child(id: &str) -> Node {
        Node {
            id: id.to_owned(),
            bot_id: "helper".to_owned(),
            thread_id: "work".to_owned(),
            parent_id: Some("asker-row".to_owned()),
            completed: true,
            mode: "work".to_owned(),
            reply: "resume".to_owned(),
        }
    }

    fn batch(id: &str, at: u64) -> Value {
        json!({"assignmentId": id, "way": "returned", "from": {"botId": "helper", "name": "Helper"},
            "files": [{"kind": "file", "path": "/gone/a.txt", "name": "a.txt", "mime": "text/plain", "bytes": 1}], "at": at})
    }

    #[test]
    fn taking_back_what_a_turn_was_told_finds_its_files_after_older_ones_left_the_record() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(FILE),
            json!({"batches": [batch("old", 1), batch("new", NOW)], "days": {}}).to_string(),
        )
        .unwrap();
        let ledger = Ledger::default();
        let place = Place {
            dir: dir.path(),
            now: NOW,
        };
        let asker = Node {
            parent_id: None,
            ..child("asker-row")
        };
        let children = [(child("new"), false)];
        let told = ledger.for_turn(&place, &asker, true, false, &children, true);
        assert!(told.text.contains("a.txt"));
        assert!(!ledger.awaits(dir.path(), &asker, true, false, &children));
        ledger.undo(&place, &told);
        assert!(ledger.awaits(dir.path(), &asker, true, false, &children));
    }

    #[test]
    fn a_batch_without_files_in_the_record_is_left_out_and_the_rest_is_used() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(FILE),
            json!({"batches": [{"assignmentId": "new", "way": "returned"}, 5, batch("new", NOW)], "days": {}})
                .to_string(),
        )
        .unwrap();
        let ledger = Ledger::default();
        let place = Place {
            dir: dir.path(),
            now: NOW,
        };
        let file =
            json!({"kind": "file", "path": "/store/b.txt", "name": "b.txt", "mime": "text/plain"});
        assert!(ledger.attached(&place, &child("new"), None, &file, 1));
        assert_eq!(
            ledger.returned_with(dir.path(), &child("new"), false).len(),
            2
        );
    }

    #[test]
    fn nothing_is_placed_or_removed_through_a_link_in_the_place_of_a_conversations_folder() {
        let dir = tempfile::tempdir().unwrap();
        let tasks = dir.path().join("task-workspaces");
        std::fs::create_dir_all(tasks.join("other/chat/inbox")).unwrap();
        std::fs::write(tasks.join("other/chat/inbox/kept.txt"), "x").unwrap();
        std::fs::create_dir_all(tasks.join("helper")).unwrap();
        std::os::unix::fs::symlink(tasks.join("other/chat"), tasks.join("helper/work")).unwrap();
        assert!(own_task_folder(dir.path(), "helper", "work").is_none());
        assert!(own_task_folder(dir.path(), "helper", "fresh").is_some());
        let place = Place {
            dir: dir.path(),
            now: NOW,
        };
        Ledger::default().forget(&place, Some("helper"), None);
        inbox::remove_copy(&tasks.join("helper/work/inbox/kept.txt"));
        assert!(tasks.join("other/chat/inbox/kept.txt").exists());
    }
}
