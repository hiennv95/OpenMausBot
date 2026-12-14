use omb_backend::workspace_lease::WorkspaceLease;
use serde::{Deserialize, Deserializer};
use serde_json::Number;
use std::{collections::HashSet, io};

use super::task_writes::folder;

const FILE: &str = "place-inbox.json";
const MAX_ROWS: usize = 2_000;
const ID_CHARS: usize = 512;
const NAME_CHARS: usize = 200;
const TEXT_CHARS: usize = 2_000;
// Node's compact JSON can use six bytes per code point, plus keys and punctuation.
const MAX_BYTES: usize = 512 + MAX_ROWS * (6 * (8 * ID_CHARS + 2 * NAME_CHARS + TEXT_CHARS) + 512);

#[derive(Debug)]
struct DurableInbox {
    lines: Vec<Line>,
    seen_asks: HashSet<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Line {
    id: String,
    bot_id: String,
    thread_id: String,
    #[serde(default, deserialize_with = "present")]
    group_id: Option<String>,
    kind: LineKind,
    from: String,
    #[serde(default, deserialize_with = "present")]
    working_for: Option<WorkingFor>,
    #[serde(default, deserialize_with = "present")]
    guest: Option<String>,
    text: String,
    at: Number,
    #[serde(default, deserialize_with = "present")]
    seen: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    done: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    job: Option<String>,
    #[serde(default, deserialize_with = "present")]
    until_reply: Option<bool>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum LineKind {
    Message,
    Result,
    Notice,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkingFor {
    bot_id: String,
    name: String,
}

#[derive(Clone, Copy)]
enum Viewer<'a> {
    Owner,
    Guest(&'a str),
    Nobody,
}

fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    value: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(value).map(Some)
}

fn valid_id(value: &str) -> bool {
    !value.is_empty() && value.chars().count() <= ID_CHARS
}

impl Line {
    fn valid(&self) -> bool {
        [&self.id, &self.bot_id, &self.thread_id]
            .into_iter()
            .chain(self.group_id.as_ref())
            .chain(self.guest.as_ref())
            .chain(self.job.as_ref())
            .all(|id| valid_id(id))
            && self
                .working_for
                .as_ref()
                .is_none_or(|bot| valid_id(&bot.bot_id) && bot.name.chars().count() <= NAME_CHARS)
            && self.from.chars().count() <= NAME_CHARS
            && self.text.chars().count() <= TEXT_CHARS
    }
}

impl DurableInbox {
    fn read(lease: &WorkspaceLease) -> io::Result<Option<Self>> {
        let (directory, canonical) = folder::selected_dir(lease.directory())
            .map_err(|_| io::Error::other("inbox workspace is unavailable"))?;
        if canonical != lease.directory() {
            return Err(io::Error::other("inbox workspace has moved"));
        }
        let bytes = match folder::read(&directory, FILE, MAX_BYTES) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        Self::decode(&bytes).map(Some)
    }

    fn decode(bytes: &[u8]) -> io::Result<Self> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Disk {
            version: f64,
            lines: Vec<Line>,
            seen_asks: Vec<String>,
        }
        let mut disk: Disk = serde_json::from_slice(bytes)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        if disk.version != 1.0
            || disk.lines.len() > MAX_ROWS
            || disk.seen_asks.len() > MAX_ROWS
            || !disk.lines.iter().all(Line::valid)
            || !disk.seen_asks.iter().all(|id| valid_id(id))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid inbox file",
            ));
        }
        disk.lines.retain(|line| {
            !(line.kind == LineKind::Result
                && line.working_for.is_some()
                && line.job.as_ref().is_some_and(|job| job != &line.thread_id))
        });
        Ok(Self {
            lines: disk.lines,
            seen_asks: disk.seen_asks.into_iter().collect(),
        })
    }

    fn visible<'a>(
        &'a self,
        viewer: Viewer<'a>,
        sees: impl Fn(&str) -> bool + 'a,
    ) -> impl Iterator<Item = &'a Line> {
        self.lines.iter().filter(move |line| {
            let belongs = match viewer {
                Viewer::Owner => line.guest.is_none(),
                Viewer::Guest(guest) => line.guest.as_deref() == Some(guest),
                Viewer::Nobody => false,
            };
            belongs && sees(&line.thread_id)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::{fs, os::unix::fs::symlink, process::Command};

    const PINNED: &str = r#"
import { pathToFileURL } from "node:url";
import { join } from "node:path";
const [root, dataDir] = process.argv.slice(1);
const { createPlaceInbox } = await import(pathToFileURL(join(root, "server/host/place-inbox.ts")));
const inbox = createPlaceInbox({
  dataDir,
  store: {
    groupByThread: () => undefined, taskByThread: () => undefined, bot: () => undefined,
    messagesFor: () => [], newestMessageId: () => undefined, onChange: () => () => {},
  },
  openCards: () => [],
  viewer: (auth) => auth,
  sees: (_, threadId) => threadId !== "hidden",
});
const viewers = [{ kind: "owner" }, { kind: "guest", key: "a" }, { kind: "guest", key: "b" }, { kind: "nobody" }];
console.log(JSON.stringify(viewers.map((viewer) => inbox.view(viewer).rows.map((row) => row.id).sort())));
"#;

    fn pinned_rows(directory: &std::path::Path) -> Vec<Vec<String>> {
        let output = Command::new("node")
            .arg("--input-type=module")
            .args(["--eval", PINNED])
            .arg(crate::test_upstream::root())
            .arg(directory)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn notice(id: &str) -> Value {
        json!({
            "id": id, "botId": "bot", "threadId": "former-thread", "kind": "notice",
            "from": "Maus", "text": "News", "at": 1_765_000_000_000u64,
        })
    }

    #[test]
    fn pinned_durable_inbox_views_preserve_guest_boundaries_and_legacy_thread_rows()
    -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let lease = WorkspaceLease::acquire(dir.path())?;
        let path = dir.path().join(FILE);
        assert!(DurableInbox::read(&lease)?.is_none());
        assert_eq!(pinned_rows(dir.path()), vec![Vec::<String>::new(); 4]);

        let mut owned = notice("owner");
        owned["kind"] = json!("message");
        owned["groupId"] = json!("room");
        owned["seen"] = json!(true);
        owned["done"] = json!(false);
        owned["untilReply"] = json!(true);
        owned["from"] = json!("🐭".repeat(NAME_CHARS));
        owned["ignored"] = json!({"private": "not part of the line"});
        let mut guest = notice("private");
        guest["guest"] = json!("a");
        let mut other_guest = notice("other-private");
        other_guest["guest"] = json!("b");
        let mut hidden = notice("hidden");
        hidden["threadId"] = json!("hidden");
        let mut legacy = notice("legacy-handoff-result");
        legacy["kind"] = json!("result");
        legacy["workingFor"] = json!({"botId": "parent", "name": "Parent"});
        legacy["job"] = json!("asking-thread");
        let mut current = legacy.clone();
        current["id"] = json!("current-result");
        current["job"] = current["threadId"].clone();
        let source = serde_json::to_vec(&json!({
            "version": 1.0,
            "seenAsks": ["seen", "seen"],
            "lines": [owned, guest, other_guest, hidden, legacy, current],
        }))?;
        fs::write(&path, &source)?;
        let inbox = DurableInbox::read(&lease)?.expect("inbox file");
        let viewers = [
            Viewer::Owner,
            Viewer::Guest("a"),
            Viewer::Guest("b"),
            Viewer::Nobody,
        ];
        let rows: Vec<Vec<String>> = viewers
            .into_iter()
            .map(|viewer| {
                let mut ids: Vec<String> = inbox
                    .visible(viewer, |thread| thread != "hidden")
                    .map(|line| line.id.clone())
                    .collect();
                ids.sort();
                ids
            })
            .collect();
        assert_eq!(rows, pinned_rows(dir.path()));
        assert_eq!(
            rows,
            [
                vec!["current-result", "owner"],
                vec!["private"],
                vec!["other-private"],
                vec![],
            ]
        );
        let owner = inbox
            .visible(Viewer::Owner, |_| true)
            .find(|line| line.id == "owner")
            .unwrap();
        assert_eq!(owner.at.as_u64(), Some(1_765_000_000_000));
        assert_eq!(
            (owner.seen, owner.done, owner.until_reply),
            (Some(true), Some(false), Some(true))
        );
        assert_eq!(inbox.seen_asks, HashSet::from(["seen".to_owned()]));
        assert_eq!(fs::read(path)?, source);
        Ok(())
    }

    #[test]
    fn rejects_malformed_excessive_and_non_regular_inbox_files() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let lease = WorkspaceLease::acquire(dir.path())?;
        let path = dir.path().join(FILE);
        let mut attendee = notice("owner");
        attendee["guest"] = Value::Null;
        let mut too_long = notice("owner");
        too_long["id"] = json!("🐭".repeat(ID_CHARS + 1));
        for input in [
            json!({"version": 2, "lines": [], "seenAsks": []}),
            json!({"version": 1, "lines": [attendee], "seenAsks": []}),
            json!({"version": 1, "lines": [too_long], "seenAsks": []}),
            json!({"version": 1, "lines": [], "seenAsks": vec!["dup"; MAX_ROWS + 1]}),
            json!({"version": 1, "lines": vec![notice("duplicate"); MAX_ROWS + 1], "seenAsks": []}),
        ] {
            fs::write(&path, input.to_string())?;
            assert_eq!(
                DurableInbox::read(&lease).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
            assert_eq!(pinned_rows(dir.path()), vec![Vec::<String>::new(); 4]);
        }
        fs::write(&path, b"{")?;
        assert_eq!(
            DurableInbox::read(&lease).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        fs::File::options()
            .write(true)
            .open(&path)?
            .set_len(MAX_BYTES as u64 + 1)?;
        assert_eq!(
            DurableInbox::read(&lease).unwrap_err().kind(),
            io::ErrorKind::FileTooLarge
        );
        fs::remove_file(&path)?;
        fs::create_dir(&path)?;
        assert_eq!(
            DurableInbox::read(&lease).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        fs::remove_dir(&path)?;
        symlink("elsewhere", &path)?;
        assert!(DurableInbox::read(&lease).is_err());
        Ok(())
    }
}
