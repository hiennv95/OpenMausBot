use super::super::folder::{DIR, SelectionError, read, selected_dir};
use crate::botmrr::export::{Draft, MAX_MARKDOWN};
use crate::workspace::task_writes::folder::ensure_private_dir;
use omb_backend::workspace_lease::WorkspaceLease;
use rustix::fs::{
    AtFlags, FileType, Mode, OFlags, fsync, open, openat, renameat, statat, unlinkat,
};
use rustix::io::Errno;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::File,
    io::{self, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

const INDEX: &str = "templates.json";
const MANIFEST: &str = "bot.md";
const INDEX_LIMIT: usize = 2 * 1024 * 1024;
const PRIVATE: Mode = Mode::RUSR.union(Mode::WUSR);

#[derive(Deserialize, Serialize)]
struct Index {
    version: u8,
    templates: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    id: String,
    bot_id: String,
    dir: PathBuf,
    slug: String,
    redacted: usize,
    scrubbed: Option<Scrubbed>,
    secret: Option<bool>,
}

#[derive(Deserialize, Serialize)]
struct Scrubbed {
    paths: usize,
    emails: usize,
    phones: usize,
    names: usize,
}

pub(super) struct Drafts {
    share: File,
    path: PathBuf,
    index: Index,
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid template storage")
}

fn write(dir: &File, name: &str, bytes: &[u8]) -> io::Result<()> {
    let temp = format!(".rust-template-{}", Uuid::new_v4());
    let mut file = File::from(openat(
        dir,
        temp.as_str(),
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
        PRIVATE,
    )?);
    let saved = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        renameat(dir, temp.as_str(), dir, name)?;
        fsync(dir)?;
        Ok(())
    })();
    if saved.is_err() {
        let _ = unlinkat(dir, temp.as_str(), AtFlags::empty());
    }
    saved
}

pub(super) enum SaveError {
    Selection(SelectionError),
    Occupied,
    Unavailable,
}

pub(super) fn save_to(draft: &Draft, selected: &Path) -> Result<PathBuf, SaveError> {
    let (dir, canonical) = selected_dir(selected).map_err(SaveError::Selection)?;
    let output =
        ensure_private_dir(&dir, &draft.slug).map_err(|error| match error.raw_os_error() {
            Some(code)
                if code == Errno::LOOP.raw_os_error() || code == Errno::NOTDIR.raw_os_error() =>
            {
                SaveError::Occupied
            }
            _ => SaveError::Unavailable,
        })?;
    match statat(&output, MANIFEST, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile => {
            return Err(SaveError::Occupied);
        }
        Ok(_) | Err(Errno::NOENT) => (),
        Err(_) => return Err(SaveError::Unavailable),
    }
    write(&output, MANIFEST, draft.markdown.as_bytes()).map_err(|_| SaveError::Unavailable)?;
    Ok(canonical.join(&draft.slug))
}

fn hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|ch| ch.is_ascii_digit() || (b'a'..=b'f').contains(&ch))
}

fn generation(id: &str, bytes: &[u8]) -> String {
    format!("rust-{id}-{:x}", Sha256::digest(bytes))
}

fn owned_name<'a>(path: &Path, row: &'a Row) -> Option<&'a str> {
    if !hex(&row.id, 16) || row.dir.parent()? != path {
        return None;
    }
    let name = row.dir.file_name()?.to_str()?;
    let (id, digest) = name.strip_prefix("rust-")?.split_once('-')?;
    (id == row.id && hex(digest, 64)).then_some(name)
}

impl Drafts {
    pub(super) fn open(lease: &WorkspaceLease, create: bool) -> io::Result<Self> {
        let root = File::from(open(lease.directory(), DIR, Mode::empty())?);
        let share = if create {
            ensure_private_dir(&root, "share")?
        } else {
            File::from(openat(&root, "share", DIR, Mode::empty())?)
        };
        let index: Index = match read(&share, INDEX, INDEX_LIMIT) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Index {
                version: 1,
                templates: Vec::new(),
            },
            Err(error) => return Err(error),
        };
        let mut ids = HashSet::new();
        if index.version != 1
            || index
                .templates
                .iter()
                .filter_map(|row| row["id"].as_str())
                .any(|id| !ids.insert(id))
        {
            return Err(invalid());
        }
        Ok(Self {
            share,
            path: lease.directory().join("share"),
            index,
        })
    }

    pub(super) fn existing_id(&self, bot_id: &str) -> io::Result<Option<String>> {
        let Some(record) =
            self.index.templates.iter().find(|row| {
                row["scope"] == "bot" && row["status"] != "gone" && row["botId"] == bot_id
            })
        else {
            return Ok(None);
        };
        let row: Row = serde_json::from_value(record.clone())?;
        if record["status"] != "draft" || owned_name(&self.path, &row).is_none() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "existing upstream template",
            ));
        }
        Ok(Some(row.id))
    }

    pub(super) fn save(mut self, bot_id: &str, draft: &Draft) -> io::Result<()> {
        let bytes = draft.markdown.as_bytes();
        let name = generation(&draft.id, bytes);
        let path = self.path.join(&name);
        let existing = self
            .index
            .templates
            .iter()
            .position(|row| row["id"] == draft.id);
        let previous = existing
            .map(|at| serde_json::from_value::<Row>(self.index.templates[at].clone()))
            .transpose()?;
        if previous
            .as_ref()
            .is_some_and(|row| row.bot_id != bot_id || owned_name(&self.path, row).is_none())
        {
            return Err(invalid());
        }
        let mut record = json!({
            "id": draft.id, "botId": bot_id, "dir": path, "slug": draft.slug, "scope": "bot",
            "status": "draft", "redacted": draft.card["redacted"], "skipped": [], "avatars": draft.card["avatars"], "cards": [],
            "updatedAt": SystemTime::now().duration_since(UNIX_EPOCH).map_err(io::Error::other)?.as_millis(),
        });
        for field in ["scrubbed", "secret"] {
            if let Some(value) = draft.card.get(field) {
                record[field] = value.clone();
            }
        }
        if let Some(at) = existing {
            if let Some(cards) = self.index.templates[at].get("cards") {
                record["cards"] = cards.clone();
            }
            self.index.templates[at] = record;
        } else {
            self.index.templates.push(record);
        }
        let index = serde_json::to_vec(&self.index)?;
        if index.len() > INDEX_LIMIT {
            return Err(invalid());
        }
        let dir = ensure_private_dir(&self.share, &name)?;
        write(&dir, MANIFEST, bytes)?;
        write(&self.share, INDEX, &index)?;
        if let Some(old) = previous
            .as_ref()
            .and_then(|row| owned_name(&self.path, row))
            .filter(|old| *old != name)
            && let Ok(dir) = openat(&self.share, old, DIR, Mode::empty())
        {
            let _ = unlinkat(&dir, MANIFEST, AtFlags::empty());
            let _ = unlinkat(&self.share, old, AtFlags::REMOVEDIR);
        }
        Ok(())
    }

    pub(super) fn read(&self, id: &str, visible: impl FnOnce(&str) -> bool) -> io::Result<Draft> {
        let missing = || io::Error::from(io::ErrorKind::NotFound);
        let record = self
            .index
            .templates
            .iter()
            .find(|row| row["id"] == id && row["scope"] == "bot" && row["status"] == "draft")
            .ok_or_else(missing)?;
        let row: Row = serde_json::from_value(record.clone())?;
        let name = owned_name(&self.path, &row)
            .filter(|_| visible(&row.bot_id))
            .ok_or_else(missing)?;
        let dir = File::from(openat(&self.share, name, DIR, Mode::empty())?);
        let markdown = read(&dir, MANIFEST, MAX_MARKDOWN)?;
        if generation(id, &markdown) != name {
            return Err(invalid());
        }
        let mut stamp = json!({"redacted": row.redacted});
        if let Some(scrubbed) = row.scrubbed {
            stamp["scrubbed"] = json!(scrubbed);
        }
        if row.secret == Some(true) {
            stamp["secret"] = json!(true);
        }
        Draft::reopen(
            row.id,
            row.slug,
            String::from_utf8(markdown).map_err(|_| invalid())?,
            stamp,
        )
        .map_err(|_| invalid())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::botmrr::export::Bot;
    use omb_backend::template_privacy::TemplatePrivacy;
    use std::fs;

    #[test]
    fn a_failed_index_publish_preserves_the_last_committed_generation() {
        let root = tempfile::tempdir().unwrap();
        let lease = WorkspaceLease::acquire(root.path()).unwrap();
        let id = Draft::new_id();
        let make = |soul| {
            serde_json::from_value::<Bot>(json!({
                "name": "Reporter", "soul": soul, "color": "cyan",
                "installedPackage": {"id": "reporter", "agentKey": "reporter", "requiredApps": []},
            }))
            .unwrap()
            .export(id.clone(), TemplatePrivacy::new([], "", &[]))
            .ok()
            .unwrap()
        };
        let first = make("First committed draft");
        let replacement = make("New draft");
        Drafts::open(&lease, true)
            .unwrap()
            .save("bot", &first)
            .unwrap();
        let share = lease.directory().join("share");
        let next = share.join(generation(&id, replacement.markdown.as_bytes()));
        fs::create_dir(&next).unwrap();
        fs::create_dir(next.join(MANIFEST)).unwrap();
        assert!(
            Drafts::open(&lease, false)
                .unwrap()
                .save("bot", &replacement)
                .is_err()
        );
        assert_eq!(
            Drafts::open(&lease, false)
                .unwrap()
                .read(&id, |_| true)
                .unwrap()
                .markdown,
            first.markdown,
        );
        fs::remove_dir(next.join(MANIFEST)).unwrap();

        let pending = Drafts::open(&lease, false).unwrap();
        let index = share.join(INDEX);
        let backup = share.join("old-index");
        fs::rename(&index, &backup).unwrap();
        fs::create_dir(&index).unwrap();
        assert!(pending.save("bot", &replacement).is_err());
        assert_eq!(
            fs::read_to_string(next.join(MANIFEST)).unwrap(),
            replacement.markdown
        );
        fs::remove_dir(&index).unwrap();
        fs::rename(&backup, &index).unwrap();

        let reopened = Drafts::open(&lease, false).unwrap();
        assert_eq!(
            reopened.read(&id, |_| true).unwrap().markdown,
            first.markdown
        );
        assert!(reopened.read(&id, |_| false).is_err());
        assert_eq!(reopened.existing_id("bot").unwrap(), Some(id.clone()));
        reopened.save("bot", &replacement).unwrap();
        assert_eq!(
            Drafts::open(&lease, false)
                .unwrap()
                .read(&id, |_| true)
                .unwrap()
                .markdown,
            replacement.markdown,
        );
        assert!(
            !share
                .join(generation(&id, first.markdown.as_bytes()))
                .exists()
        );
    }

    fn draft_for(id: &str) -> Draft {
        serde_json::from_value::<Bot>(json!({
            "name": "Reporter", "soul": "Reports", "color": "cyan",
            "installedPackage": {"id": "reporter", "agentKey": "reporter", "requiredApps": []},
        }))
        .unwrap()
        .export(id.to_owned(), TemplatePrivacy::new([], "", &[]))
        .ok()
        .unwrap()
    }

    #[test]
    fn save_to_writes_the_manifest_and_refuses_occupied_folders() {
        let draft = draft_for(&Draft::new_id());
        let selected = tempfile::tempdir().unwrap();
        let path = save_to(&draft, selected.path()).ok().unwrap();
        assert_eq!(
            path,
            selected.path().canonicalize().unwrap().join(&draft.slug)
        );
        assert_eq!(
            fs::read_to_string(path.join(MANIFEST)).unwrap(),
            draft.markdown
        );
        assert!(save_to(&draft, selected.path()).is_ok());

        let dir_manifest = selected.path().join(&draft.slug).join(MANIFEST);
        fs::remove_file(&dir_manifest).unwrap();
        fs::create_dir(&dir_manifest).unwrap();
        assert!(matches!(
            save_to(&draft, selected.path()),
            Err(SaveError::Occupied)
        ));

        assert!(matches!(
            save_to(&draft, Path::new("relative/folder")),
            Err(SaveError::Selection(SelectionError::Relative))
        ));
        assert!(matches!(
            save_to(&draft, Path::new("/nonexistent/omb-template-target")),
            Err(SaveError::Selection(SelectionError::Missing))
        ));
        let file = selected.path().join("plain.txt");
        fs::write(&file, "x").unwrap();
        assert!(matches!(
            save_to(&draft, &file),
            Err(SaveError::Selection(SelectionError::NotDirectory))
        ));
    }

    #[test]
    fn open_and_lookup_guards() {
        let root = tempfile::tempdir().unwrap();
        let lease = WorkspaceLease::acquire(root.path()).unwrap();
        assert!(Drafts::open(&lease, false).is_err());
        let drafts = Drafts::open(&lease, true).unwrap();
        assert_eq!(drafts.existing_id("ghost").unwrap(), None);
        let read = drafts.read(&Draft::new_id(), |_| true);
        assert!(matches!(read, Err(error) if error.kind() == io::ErrorKind::NotFound));

        let share = lease.directory().join("share");
        fs::write(share.join(INDEX), "{\"version\":2,\"templates\":[]}").unwrap();
        assert!(Drafts::open(&lease, false).is_err());
        fs::write(
            share.join(INDEX),
            "{\"version\":1,\"templates\":[{\"id\":\"x\"},{\"id\":\"x\"}]}",
        )
        .unwrap();
        assert!(Drafts::open(&lease, false).is_err());
        fs::write(share.join(INDEX), vec![b'x'; INDEX_LIMIT + 1]).unwrap();
        assert!(Drafts::open(&lease, false).is_err());
    }

    #[test]
    fn name_and_generation_rules() {
        assert!(hex("0123abcd", 8));
        assert!(!hex("0123abcg", 8));
        assert!(!hex("0123abc", 8));
        let bytes = b"markdown";
        assert!(generation("abc", bytes).starts_with("rust-abc-"));
        assert_eq!(generation("abc", bytes).len(), "rust-abc-".len() + 64);
        assert_ne!(generation("abc", bytes), generation("abd", bytes));
    }
}
