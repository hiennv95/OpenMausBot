use super::super::folder::{DIR, SelectionError, read, selected_dir};
use crate::botmrr::export::{Draft, MAX_MARKDOWN, manifest_name};
use crate::workspace::folder::{ensure_private_dir, write_private_atomic};
use base64::{Engine, engine::general_purpose::STANDARD};
use omb_backend::workspace_lease::WorkspaceLease;
use rustix::fs::{AtFlags, Dir, FileType, Mode, fsync, open, openat, statat, unlinkat};
use rustix::io::Errno;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    ffi::CString,
    fs::File,
    io,
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const INDEX: &str = "templates.json";
#[cfg(test)]
const MANIFEST: &str = "bot.md";
const FILES: &str = "files.json";
const FILES_LIMIT: usize = 8 * 1024 * 1024;
const MAX_STORED_FILES: usize = 300;
const INDEX_LIMIT: usize = 2 * 1024 * 1024;
const TREE_DEPTH: usize = 16;
const TREE_ENTRIES: usize = 10_000;

#[derive(Deserialize, Serialize)]
struct Index {
    version: u8,
    templates: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    id: String,
    bot_id: Option<String>,
    scope: String,
    dir: PathBuf,
    slug: String,
    redacted: usize,
    scrubbed: Option<Scrubbed>,
    secret: Option<bool>,
    skipped: Option<Value>,
    avatars: Option<Value>,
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
    write_private_atomic(dir, name, ".rust-template-", bytes)?;
    Ok(fsync(dir)?)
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
    let manifest = draft.manifest_name();
    match statat(&output, manifest, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile => {
            return Err(SaveError::Occupied);
        }
        Ok(_) | Err(Errno::NOENT) => (),
        Err(_) => return Err(SaveError::Unavailable),
    }
    for (path, bytes) in &draft.files {
        write_nested(&output, path, bytes).map_err(|_| SaveError::Unavailable)?;
    }
    write(&output, manifest, draft.markdown.as_bytes()).map_err(|_| SaveError::Unavailable)?;
    Ok(canonical.join(&draft.slug))
}

fn write_nested(root: &File, path: &str, bytes: &[u8]) -> io::Result<()> {
    let mut parts: Vec<&str> = path.split('/').collect();
    let name = parts.pop().ok_or_else(invalid)?;
    let mut dir: Option<File> = None;
    for part in parts {
        dir = Some(ensure_private_dir(dir.as_ref().unwrap_or(root), part)?);
    }
    write(dir.as_ref().unwrap_or(root), name, bytes)
}

fn safe_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 300
        && !path.contains(['\\', '\0'])
        && path
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.'))
}

fn encode_files(files: &[(String, Vec<u8>)]) -> io::Result<Vec<u8>> {
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let rows: Vec<Value> = files
        .iter()
        .map(|(path, bytes)| json!({ "path": path, "data": STANDARD.encode(bytes) }))
        .collect();
    Ok(serde_json::to_vec(&json!({ "files": rows }))?)
}

fn decode_files(bytes: &[u8]) -> io::Result<Vec<(String, Vec<u8>)>> {
    #[derive(Deserialize)]
    struct Stored {
        files: Vec<StoredFile>,
    }
    #[derive(Deserialize)]
    struct StoredFile {
        path: String,
        data: String,
    }
    let stored: Stored = omb_backend::json_input::from_slice(bytes).map_err(|_| invalid())?;
    if stored.files.len() > MAX_STORED_FILES {
        return Err(invalid());
    }
    stored
        .files
        .into_iter()
        .map(|file| {
            if !safe_path(&file.path) {
                return Err(invalid());
            }
            let data = STANDARD.decode(file.data).map_err(|_| invalid())?;
            Ok((file.path, data))
        })
        .collect()
}

fn hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|ch| ch.is_ascii_digit() || (b'a'..=b'f').contains(&ch))
}

/// A template folder's name: the manifest's digest, and with files beside it the files' too.
fn generation(id: &str, markdown: &[u8], files: &[u8]) -> String {
    let mut digest = Sha256::new();
    digest.update(markdown);
    if !files.is_empty() {
        digest.update([0u8]);
        digest.update(files);
    }
    format!("rust-{id}-{:x}", digest.finalize())
}

fn remove_tree<P: rustix::path::Arg + Copy>(
    parent: &File,
    name: P,
    depth: usize,
    budget: &mut usize,
) -> io::Result<()> {
    match statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) {
        Err(Errno::NOENT) => return Ok(()),
        Err(error) => return Err(error.into()),
        Ok(stat) if FileType::from_raw_mode(stat.st_mode) != FileType::Directory => {
            return Ok(unlinkat(parent, name, AtFlags::empty())?);
        }
        Ok(_) => (),
    }
    if depth == 0 {
        return Err(invalid());
    }
    let dir = File::from(openat(parent, name, DIR, Mode::empty())?);
    let mut names: Vec<CString> = Vec::new();
    for entry in Dir::read_from(&dir)? {
        let entry = entry?;
        if matches!(entry.file_name().to_bytes(), b"." | b"..") {
            continue;
        }
        *budget = budget.checked_sub(1).ok_or_else(invalid)?;
        names.push(entry.file_name().to_owned());
    }
    for child in &names {
        remove_tree(&dir, child.as_c_str(), depth - 1, budget)?;
    }
    Ok(unlinkat(parent, name, AtFlags::REMOVEDIR)?)
}

/// The plain names leading from `base` to `dir`; none when `dir` is not strictly inside `base`.
fn inside<'a>(base: &Path, dir: &'a Path) -> Option<Vec<&'a str>> {
    let rest = dir.strip_prefix(base).ok()?;
    let parts = rest
        .components()
        .map(|part| match part {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    (!parts.is_empty()).then_some(parts)
}

/// Node's `ownFolder`: a folder under `share/`, or under the bot's own `templates/`; removed without following a link.
fn remove_own_folder(root: &Path, bot_id: Option<&str>, dir: &Path) -> io::Result<()> {
    let mut base = root.to_owned();
    let parts = match inside(&root.join("share"), dir) {
        Some(parts) if parts != [INDEX] => {
            base.push("share");
            parts
        }
        Some(_) => return Ok(()),
        None => {
            let Some(bot) = bot_id
                .filter(|bot| !bot.is_empty() && !bot.contains('/') && *bot != "." && *bot != "..")
            else {
                return Ok(());
            };
            base.push("bots");
            base.push(bot);
            base.push("templates");
            match inside(&base, dir) {
                Some(parts) => parts,
                None => return Ok(()),
            }
        }
    };
    let mut at = {
        let fd = open(root, DIR, Mode::empty())?;
        File::from(fd)
    };
    let leading = base
        .strip_prefix(root)
        .map_err(|_| invalid())?
        .components()
        .filter_map(|part| part.as_os_str().to_str())
        .chain(parts[..parts.len() - 1].iter().copied())
        .collect::<Vec<_>>();
    for name in leading {
        at = match openat(&at, name, DIR, Mode::empty()) {
            Ok(fd) => File::from(fd),
            Err(Errno::NOENT) => return Ok(()),
            Err(error) => return Err(error.into()),
        };
    }
    let mut budget = TREE_ENTRIES;
    remove_tree(&at, parts[parts.len() - 1], TREE_DEPTH, &mut budget)?;
    Ok(fsync(&at)?)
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

    /// The draft of a bot (`key` is its ID) or of a department (`key` is its name), when one was made.
    pub(super) fn existing_id(&self, scope: &str, key: &str) -> io::Result<Option<String>> {
        let Some(record) = self.index.templates.iter().find(|row| {
            row["scope"] == scope
                && row["status"] != "gone"
                && if scope == "bot" {
                    row["botId"] == key
                } else {
                    row["section"] == key && row.get("botId").is_none()
                }
        }) else {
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

    pub(super) fn save(
        mut self,
        bot_id: Option<&str>,
        section: Option<&str>,
        draft: &Draft,
    ) -> io::Result<()> {
        let bytes = draft.markdown.as_bytes();
        let files = encode_files(&draft.files)?;
        let name = generation(&draft.id, bytes, &files);
        let path = self.path.join(&name);
        let existing = self
            .index
            .templates
            .iter()
            .position(|row| row["id"] == draft.id);
        let previous = existing
            .map(|at| serde_json::from_value::<Row>(self.index.templates[at].clone()))
            .transpose()?;
        if previous.as_ref().is_some_and(|row| {
            row.bot_id.as_deref() != bot_id
                || row.scope != draft.scope
                || owned_name(&self.path, row).is_none()
        }) {
            return Err(invalid());
        }
        let mut record = json!({
            "id": draft.id, "dir": path, "slug": draft.slug, "scope": draft.scope,
            "status": "draft", "redacted": draft.card["redacted"], "skipped": draft.card["skipped"],
            "avatars": draft.card["avatars"], "cards": [],
            "updatedAt": SystemTime::now().duration_since(UNIX_EPOCH).map_err(io::Error::other)?.as_millis(),
        });
        if let Some(bot) = bot_id {
            record["botId"] = json!(bot);
        }
        if let Some(section) = section {
            record["section"] = json!(section);
        }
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
        write(&dir, draft.manifest_name(), bytes)?;
        if !files.is_empty() {
            write(&dir, FILES, &files)?;
        }
        write(&self.share, INDEX, &index)?;
        if let Some(old) = previous
            .as_ref()
            .and_then(|row| owned_name(&self.path, row))
            .filter(|old| *old != name)
            && let Ok(dir) = openat(&self.share, old, DIR, Mode::empty())
        {
            let _ = unlinkat(&dir, draft.manifest_name(), AtFlags::empty());
            let _ = unlinkat(&dir, FILES, AtFlags::empty());
            let _ = unlinkat(&self.share, old, AtFlags::REMOVEDIR);
        }
        Ok(())
    }

    /// Node's `delete`: the folder goes and the row stays, marked gone. Any scope, any status.
    pub(super) fn delete(
        mut self,
        root: &Path,
        id: &str,
        visible: impl FnOnce(&str) -> bool,
    ) -> io::Result<()> {
        let missing = || io::Error::from(io::ErrorKind::NotFound);
        let at = self
            .index
            .templates
            .iter()
            .position(|row| row["id"] == id)
            .ok_or_else(missing)?;
        let record = &self.index.templates[at];
        let bot_id = match record.get("botId") {
            None => None,
            Some(Value::String(bot)) => Some(bot.clone()),
            Some(_) => return Err(invalid()),
        };
        if bot_id.as_deref().is_some_and(|bot| !visible(bot)) {
            return Err(missing());
        }
        let dir = record
            .get("dir")
            .and_then(Value::as_str)
            .map(PathBuf::from)
            .ok_or_else(invalid)?;
        remove_own_folder(root, bot_id.as_deref(), &dir)?;
        let row = self.index.templates[at]
            .as_object_mut()
            .ok_or_else(invalid)?;
        row.insert("status".into(), json!("gone"));
        row.insert(
            "updatedAt".into(),
            json!(
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_err(io::Error::other)?
                    .as_millis()
            ),
        );
        let index = serde_json::to_vec(&self.index)?;
        if index.len() > INDEX_LIMIT {
            return Err(invalid());
        }
        write(&self.share, INDEX, &index)
    }

    pub(super) fn read(&self, id: &str, visible: impl FnOnce(&str) -> bool) -> io::Result<Draft> {
        let missing = || io::Error::from(io::ErrorKind::NotFound);
        let record = self
            .index
            .templates
            .iter()
            .find(|row| row["id"] == id && row["status"] == "draft")
            .ok_or_else(missing)?;
        let row: Row = serde_json::from_value(record.clone())?;
        let scope = match row.scope.as_str() {
            "bot" => "bot",
            "department" => "department",
            _ => return Err(missing()),
        };
        let name = owned_name(&self.path, &row)
            .filter(|_| row.bot_id.as_deref().is_none_or(visible))
            .ok_or_else(missing)?;
        let dir = File::from(openat(&self.share, name, DIR, Mode::empty())?);
        let markdown = read(&dir, manifest_name(scope), MAX_MARKDOWN)?;
        let stored = match read(&dir, FILES, FILES_LIMIT) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error),
        };
        if generation(id, &markdown, &stored) != name {
            return Err(invalid());
        }
        let files = if stored.is_empty() {
            Vec::new()
        } else {
            decode_files(&stored)?
        };
        let mut stamp = json!({"redacted": row.redacted});
        for (field, value) in [("skipped", row.skipped), ("avatars", row.avatars)] {
            if let Some(value) = value {
                stamp[field] = value;
            }
        }
        if let Some(scrubbed) = row.scrubbed {
            stamp["scrubbed"] = json!(scrubbed);
        }
        if row.secret == Some(true) {
            stamp["secret"] = json!(true);
        }
        Draft::reopen_files(
            row.id,
            row.slug,
            scope,
            String::from_utf8(markdown).map_err(|_| invalid())?,
            files,
            stamp,
        )
        .map_err(|_| invalid())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::botmrr::export::{BotIn, Input, Installed, SkillIn, export};
    use omb_backend::template_privacy::TemplatePrivacy;
    use std::fs;

    #[test]
    fn a_failed_index_publish_preserves_the_last_committed_generation() {
        let root = tempfile::tempdir().unwrap();
        let lease = WorkspaceLease::acquire(root.path()).unwrap();
        let id = Draft::new_id();
        let make = |soul: &str| single(&id, soul);
        let first = make("First committed draft");
        let replacement = make("New draft");
        Drafts::open(&lease, true)
            .unwrap()
            .save(Some("bot"), None, &first)
            .unwrap();
        let share = lease.directory().join("share");
        let next = share.join(generation(&id, replacement.markdown.as_bytes(), &[]));
        fs::create_dir(&next).unwrap();
        fs::create_dir(next.join(MANIFEST)).unwrap();
        assert!(
            Drafts::open(&lease, false)
                .unwrap()
                .save(Some("bot"), None, &replacement)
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
        assert!(pending.save(Some("bot"), None, &replacement).is_err());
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
        assert_eq!(
            reopened.existing_id("bot", "bot").unwrap(),
            Some(id.clone())
        );
        reopened.save(Some("bot"), None, &replacement).unwrap();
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
                .join(generation(&id, first.markdown.as_bytes(), &[]))
                .exists()
        );
    }

    fn bot_in(soul: &str) -> BotIn {
        BotIn {
            id: "bot".to_owned(),
            name: "Reporter".to_owned(),
            soul: soul.to_owned(),
            color: "cyan".to_owned(),
            installed: Some(Installed {
                id: "reporter".to_owned(),
                agent_key: "reporter".to_owned(),
                apps: Vec::new(),
            }),
            ..Default::default()
        }
    }

    fn single(id: &str, soul: &str) -> Draft {
        export(
            Input {
                bots: vec![bot_in(soul)],
                ..Default::default()
            },
            id.to_owned(),
            TemplatePrivacy::new([], "", &[]),
        )
        .ok()
        .unwrap()
    }

    fn draft_for(id: &str) -> Draft {
        single(id, "Reports")
    }

    fn crew(id: &str) -> Draft {
        let mut worker = bot_in("Works");
        worker.skills = vec![SkillIn {
            name: "notes".to_owned(),
            text: "---\nname: notes\ndescription: Takes notes\n---\n\nWrite it down.\n".to_owned(),
            files: vec![("scripts/run.sh".to_owned(), "echo hi\n".to_owned())],
        }];
        export(
            Input {
                section: Some("Crew".to_owned()),
                bots: vec![worker],
                ..Default::default()
            },
            id.to_owned(),
            TemplatePrivacy::new([], "", &[]),
        )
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
        assert_eq!(drafts.existing_id("bot", "ghost").unwrap(), None);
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
    fn delete_removes_own_folders_keeps_the_row_and_follows_no_link() {
        let root = tempfile::tempdir().unwrap();
        let lease = WorkspaceLease::acquire(root.path()).unwrap();
        let id = Draft::new_id();
        let draft = draft_for(&id);
        Drafts::open(&lease, true)
            .unwrap()
            .save(Some("bot"), None, &draft)
            .unwrap();
        let share = lease.directory().join("share");
        let folder = share.join(generation(&id, draft.markdown.as_bytes(), &[]));
        assert!(folder.is_dir());
        assert!(
            Drafts::open(&lease, false)
                .unwrap()
                .delete(lease.directory(), &id, |_| false)
                .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
        );
        assert!(folder.is_dir());
        Drafts::open(&lease, false)
            .unwrap()
            .delete(lease.directory(), &id, |_| true)
            .unwrap();
        assert!(!folder.exists());
        let index: Value = serde_json::from_slice(&fs::read(share.join(INDEX)).unwrap()).unwrap();
        assert_eq!(index["templates"][0]["status"], "gone");
        assert!(
            Drafts::open(&lease, false)
                .unwrap()
                .read(&id, |_| true)
                .is_err()
        );
        Drafts::open(&lease, false)
            .unwrap()
            .delete(lease.directory(), &id, |_| true)
            .unwrap();
        assert!(
            Drafts::open(&lease, false)
                .unwrap()
                .delete(lease.directory(), "0123456789abcdef", |_| true)
                .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
        );

        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("keep.md"), "kept").unwrap();
        let templates = lease.directory().join("bots/node-bot/templates");
        fs::create_dir_all(templates.join("crew/skills/a")).unwrap();
        fs::write(templates.join("crew/bot.md"), "x").unwrap();
        fs::write(templates.join("crew/skills/a/SKILL.md"), "x").unwrap();
        std::os::unix::fs::symlink(outside.path(), templates.join("crew/skills/link")).unwrap();
        let mut drafts = Drafts::open(&lease, false).unwrap();
        drafts.index.templates.push(json!({
            "id": "fedcba9876543210", "botId": "node-bot", "dir": templates.join("crew"), "slug": "crew",
            "scope": "bot", "status": "published", "cards": [], "updatedAt": 1,
        }));
        drafts.index.templates.push(json!({
            "id": "0000000000000001", "dir": outside.path(), "slug": "elsewhere",
            "scope": "department", "status": "draft", "cards": [], "updatedAt": 1,
        }));
        write(
            &drafts.share,
            INDEX,
            &serde_json::to_vec(&drafts.index).unwrap(),
        )
        .unwrap();
        Drafts::open(&lease, false)
            .unwrap()
            .delete(lease.directory(), "fedcba9876543210", |bot| {
                bot == "node-bot"
            })
            .unwrap();
        assert!(!templates.join("crew").exists());
        assert!(templates.is_dir());
        assert_eq!(
            fs::read_to_string(outside.path().join("keep.md")).unwrap(),
            "kept"
        );
        Drafts::open(&lease, false)
            .unwrap()
            .delete(lease.directory(), "0000000000000001", |_| true)
            .unwrap();
        assert_eq!(
            fs::read_to_string(outside.path().join("keep.md")).unwrap(),
            "kept"
        );
    }

    #[test]
    fn name_and_generation_rules() {
        assert!(hex("0123abcd", 8));
        assert!(!hex("0123abcg", 8));
        assert!(!hex("0123abc", 8));
        let bytes = b"markdown";
        assert!(generation("abc", bytes, &[]).starts_with("rust-abc-"));
        assert_eq!(generation("abc", bytes, &[]).len(), "rust-abc-".len() + 64);
        assert_ne!(generation("abc", bytes, &[]), generation("abd", bytes, &[]));
    }

    #[test]
    fn a_department_with_files_round_trips_and_tampering_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let lease = WorkspaceLease::acquire(root.path()).unwrap();
        let id = Draft::new_id();
        let draft = crew(&id);
        assert_eq!(draft.files.len(), 2);
        Drafts::open(&lease, true)
            .unwrap()
            .save(None, Some("Crew"), &draft)
            .unwrap();
        let drafts = Drafts::open(&lease, false).unwrap();
        assert_eq!(
            drafts.existing_id("department", "Crew").unwrap(),
            Some(id.clone())
        );
        assert_eq!(drafts.existing_id("department", "Other").unwrap(), None);
        assert_eq!(drafts.existing_id("bot", "bot").unwrap(), None);
        let read = drafts.read(&id, |_| false).unwrap();
        assert_eq!(read.scope, "department");
        assert_eq!(read.markdown, draft.markdown);
        assert_eq!(read.files, draft.files);
        assert_eq!(read.card, draft.card);

        let share = lease.directory().join("share");
        let folder = share.join(generation(
            &id,
            draft.markdown.as_bytes(),
            &encode_files(&draft.files).unwrap(),
        ));
        assert!(folder.join("team.md").is_file());
        assert!(folder.join(FILES).is_file());
        let stored: Value = serde_json::from_slice(&fs::read(share.join(INDEX)).unwrap()).unwrap();
        assert_eq!(stored["templates"][0]["section"], "Crew");
        assert!(stored["templates"][0].get("botId").is_none());

        let mut changed = fs::read(folder.join(FILES)).unwrap();
        changed.push(b' ');
        fs::write(folder.join(FILES), changed).unwrap();
        assert!(
            Drafts::open(&lease, false)
                .unwrap()
                .read(&id, |_| true)
                .is_err()
        );
    }

    #[test]
    fn save_to_writes_every_file_beside_the_manifest() {
        let draft = crew(&Draft::new_id());
        let selected = tempfile::tempdir().unwrap();
        let path = save_to(&draft, selected.path()).ok().unwrap();
        assert_eq!(
            fs::read_to_string(path.join("team.md")).unwrap(),
            draft.markdown
        );
        assert_eq!(
            fs::read_to_string(path.join("skills/notes/scripts/run.sh")).unwrap(),
            "echo hi\n"
        );
        assert!(path.join("skills/notes/SKILL.md").is_file());
        assert!(save_to(&draft, selected.path()).is_ok());
    }

    #[test]
    fn stored_file_lists_refuse_unsafe_paths() {
        assert!(safe_path("skills/a/SKILL.md"));
        for bad in ["", "/etc/passwd", "../x", "a//b", ".hidden", "a/.b", "a\\b"] {
            assert!(!safe_path(bad), "{bad}");
        }
        let hostile = br#"{"files":[{"path":"../escape","data":""}]}"#;
        assert!(decode_files(hostile).is_err());
        let bad_data = br#"{"files":[{"path":"a","data":"***"}]}"#;
        assert!(decode_files(bad_data).is_err());
        let rows = vec![("a/b.txt".to_owned(), vec![0u8, 1, 2])];
        assert_eq!(decode_files(&encode_files(&rows).unwrap()).unwrap(), rows);
        assert!(encode_files(&[]).unwrap().is_empty());
    }
}
