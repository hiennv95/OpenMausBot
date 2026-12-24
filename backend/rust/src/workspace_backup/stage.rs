//! Stages a backup the way `stageWorkspaceBackup` does (server/workspace-backup.ts): decrypt, read the tar without
//! extracting, check every entry, extract into a job folder only, then check the manifest, the checksums, the rosters,
//! the configuration, the webhooks and the message database. Nothing outside `<data_dir>/.backups/<id>` is written.
use super::export::{
    Copied, count_roster, database_counts, forbidden, hash_file, new_job, portable_config,
    private_json, refuse,
};
use super::tar::{Entry, Kind, read_entries};
use super::{BackupError, MAX_WORKSPACE_BACKUP_BYTES, open};
use crate::bot_move_files::valid_relative;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

const MAX_FILES: usize = 100_000;
const MAX_METADATA: u64 = 16 * 1024 * 1024;
const CLIENT_KEYS: [&str; 16] = [
    "omb-drafts",
    "omb-draft-attachments",
    "omb-draft-send-ids",
    "omb-draft-channel-modes",
    "omb-skin",
    "omb-show-threads",
    "omb-show-run-card",
    "omb-send-key",
    "omb-color-user-bubbles",
    "omb-chat-width",
    "openmausbot.sidebarDensity",
    "openmausbot.sidebarToolsLayout",
    "openmausbot.sidebarCollapsedSections.v1",
    "openmausbot.sidebarSectionOrder.v1",
    "omb-analytics-opt-out",
    "openmausbot.remote-voice.v1",
];
const SUMMARY_KEYS: [&str; 14] = [
    "format",
    "version",
    "id",
    "createdAt",
    "appVersion",
    "files",
    "directories",
    "bytes",
    "bots",
    "groups",
    "threads",
    "messages",
    "exclusions",
    "warnings",
];

pub struct Staged {
    pub id: String,
    pub summary: Value,
}

pub(super) struct Declared {
    pub(super) path: String,
    pub(super) directory: bool,
    pub(super) size: u64,
    pub(super) mode: u32,
    pub(super) sha256: String,
}

pub(super) struct Manifest {
    pub(super) summary: Value,
    pub(super) source_data_dir: String,
    pub(super) client_state: Value,
    pub(super) entries: Vec<Declared>,
}

fn bad<T>(text: &str) -> Result<T, BackupError> {
    refuse(text)
}

pub(super) fn is_v4(id: &str) -> bool {
    let b = id.as_bytes();
    b.len() == 36
        && [8, 13, 18, 23].iter().all(|&i| b[i] == b'-')
        && b[14] == b'4'
        && matches!(b[19], b'8' | b'9' | b'a' | b'b')
        && b.iter().enumerate().all(|(i, c)| {
            [8, 13, 18, 23].contains(&i) || c.is_ascii_digit() || (b'a'..=b'f').contains(c)
        })
}

fn absolute_source(path: &str) -> bool {
    let windows = path.len() >= 3
        && path.as_bytes()[0].is_ascii_alphabetic()
        && &path[1..2] == ":"
        && matches!(path.as_bytes()[2], b'\\' | b'/');
    let root = path == "/" || (windows && path.len() == 3) || path == "\\";
    (path.starts_with('/') || windows || path.starts_with("\\\\"))
        && path.len() <= 4096
        && !path.contains('\0')
        && !root
        && !path
            .replace('\\', "/")
            .split('/')
            .any(|part| part == "." || part == "..")
}

fn count(value: &Value) -> Option<u64> {
    value.as_u64().filter(|n| *n <= 9_007_199_254_740_991)
}

/// `validateManifest`.
pub(super) fn validate_manifest(value: &Value) -> Result<Manifest, BackupError> {
    const METADATA: &str = "Invalid or unsupported workspace backup metadata.";
    let (Some(top), Some(summary)) = (value.as_object(), value["summary"].as_object()) else {
        return bad(METADATA);
    };
    let text = |v: &Value| v.as_str().map(str::to_owned);
    let created = summary
        .get("createdAt")
        .and_then(Value::as_str)
        .is_some_and(|c| c.parse::<jiff::Timestamp>().is_ok());
    let source = value["sourceDataDir"].as_str();
    let state = value["clientState"].as_object();
    if summary.get("format").and_then(Value::as_str) != Some("openmaus.workspace-backup")
        || summary.get("version") != Some(&Value::from(1))
        || !summary.get("id").and_then(Value::as_str).is_some_and(is_v4)
        || !created
        || text(&summary["appVersion"]).is_none()
        || !source.is_some_and(absolute_source)
        || !top
            .keys()
            .all(|k| ["summary", "sourceDataDir", "clientState", "entries"].contains(&k.as_str()))
        || !summary.keys().all(|k| SUMMARY_KEYS.contains(&k.as_str()))
        || !state.is_some_and(|s| s.values().all(Value::is_string))
        || value["entries"]
            .as_array()
            .is_none_or(|e| e.len() > MAX_FILES)
    {
        return bad(METADATA);
    }
    let state = state.expect("checked");
    if !state.keys().all(|k| CLIENT_KEYS.contains(&k.as_str()))
        || serde_json::to_string(state).map_or(true, |s| s.len() > 2 * 1024 * 1024)
    {
        return bad("Invalid or oversized workspace client preferences.");
    }
    for key in [
        "files",
        "directories",
        "bytes",
        "bots",
        "groups",
        "threads",
        "messages",
    ] {
        if summary.get(key).and_then(count).is_none() {
            return bad("Invalid workspace backup summary.");
        }
    }
    for key in ["exclusions", "warnings"] {
        if !summary
            .get(key)
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().all(Value::is_string))
        {
            return bad("Invalid workspace backup summary.");
        }
    }
    let mut names: HashMap<String, bool> = HashMap::new();
    let (mut bytes, mut files) = (0u64, 0u64);
    let mut entries = Vec::new();
    for raw in value["entries"].as_array().expect("checked") {
        let unsafe_entry = || bad::<()>("Unsafe or duplicate workspace backup entry.");
        let Some(fields) = raw.as_object() else {
            return unsafe_entry().map(|()| unreachable!());
        };
        let path = fields.get("path").and_then(Value::as_str);
        let kind = fields.get("type").and_then(Value::as_str);
        let size = fields.get("size").and_then(count);
        let mode = fields.get("mode").and_then(Value::as_u64);
        let ok = path.is_some_and(|p| valid_relative(p) && !forbidden(p))
            && fields
                .keys()
                .all(|k| ["path", "type", "size", "mode", "sha256"].contains(&k.as_str()))
            && matches!(kind, Some("file" | "directory"))
            && size.is_some()
            && matches!(mode, Some(0o600 | 0o700))
            && !names.contains_key(&path.unwrap_or_default().to_lowercase());
        if !ok {
            return unsafe_entry().map(|()| unreachable!());
        }
        let (path, size, directory) = (
            path.expect("checked"),
            size.expect("checked"),
            kind == Some("directory"),
        );
        names.insert(path.to_lowercase(), directory);
        let sha256 = fields
            .get("sha256")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if directory {
            if size != 0 {
                return bad("A backup directory has an invalid size.");
            }
        } else {
            if sha256.len() != 64
                || !sha256
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return bad("A backup file has no valid checksum.");
            }
            bytes = bytes.saturating_add(size);
            files += 1;
        }
        entries.push(Declared {
            path: path.to_owned(),
            directory,
            size,
            mode: mode.expect("checked") as u32,
            sha256: sha256.to_owned(),
        });
    }
    if bytes > MAX_WORKSPACE_BACKUP_BYTES
        || Some(bytes) != summary.get("bytes").and_then(count)
        || Some(files) != summary.get("files").and_then(count)
        || Some(names.len() as u64 - files) != summary.get("directories").and_then(count)
    {
        return bad("Workspace backup contents do not match their summary or exceed the limit.");
    }
    for path in names.keys() {
        let parts: Vec<&str> = path.split('/').collect();
        for i in 1..parts.len() {
            if names.get(&parts[..i].join("/")) != Some(&true) {
                return bad("A backup entry has an unsafe parent.");
            }
        }
    }
    Ok(Manifest {
        summary: value["summary"].clone(),
        source_data_dir: source.unwrap_or_default().to_owned(),
        client_state: value["clientState"].clone(),
        entries,
    })
}

/// `inspectTar`: every entry judged before anything is extracted.
fn inspect(archive: &Path) -> Result<Vec<Entry>, BackupError> {
    let mut head = [0u8; 4];
    File::open(archive)?.read_exact(&mut head).ok();
    if head[..2] == [0x1f, 0x8b] || head == [0x28, 0xb5, 0x2f, 0xfd] {
        return bad("Compressed payloads are not supported in this workspace backup version.");
    }
    let entries = read_entries(archive, MAX_FILES + 2).map_err(|e| match e.kind() {
        io::ErrorKind::InvalidData => {
            BackupError::Refused("The archive is damaged or not a supported tar.".into())
        }
        _ => BackupError::Io(e),
    })?;
    let mut problem: Option<&str> = None;
    let mut seen: HashSet<String> = HashSet::new();
    let mut kept: Vec<Entry> = Vec::new();
    let mut bytes = 0u64;
    for entry in entries {
        let name = entry.name.trim_end_matches('/').to_owned();
        let root = name == "manifest.json" || name == "data" || name.starts_with("data/");
        let directory = entry.kind == Kind::Directory;
        if entry.name.contains('\\')
            || !valid_relative(&name)
            || !root
            || !matches!(entry.kind, Kind::File | Kind::Directory)
            || seen.contains(&name.to_lowercase())
            || kept.len() >= MAX_FILES + 2
            || (directory && entry.size != 0)
        {
            problem.get_or_insert("The archive contains unsafe, duplicate or unsupported entries.");
            continue;
        }
        if name == "manifest.json" && (directory || entry.size > MAX_METADATA) {
            problem.get_or_insert("Invalid backup metadata file.");
        }
        bytes = bytes.saturating_add(entry.size);
        if bytes > MAX_WORKSPACE_BACKUP_BYTES + MAX_METADATA {
            problem.get_or_insert("The archive exceeds the extracted size limit.");
        }
        seen.insert(name.to_lowercase());
        kept.push(Entry { name, ..entry });
    }
    if let Some(problem) = problem {
        return bad(problem);
    }
    let kinds: HashMap<&str, Kind> = kept.iter().map(|e| (e.name.as_str(), e.kind)).collect();
    let kind_of = |n: &str| kinds.get(n).copied();
    if kind_of("data") != Some(Kind::Directory) || kind_of("manifest.json") != Some(Kind::File) {
        return bad("The archive has no workspace data or manifest.");
    }
    for entry in &kept {
        let parts: Vec<&str> = entry.name.split('/').collect();
        for i in 1..parts.len() {
            if kind_of(&parts[..i].join("/")) != Some(Kind::Directory) {
                return bad("An archive entry has an unsafe parent.");
            }
        }
    }
    Ok(kept)
}

fn extract(archive: &Path, entries: &[Entry], into: &Path) -> Result<(), BackupError> {
    let mut input = File::open(archive)?;
    for entry in entries {
        let to = into.join(&entry.name);
        if entry.kind == Kind::Directory {
            fs::DirBuilder::new().mode(0o700).create(&to)?;
            continue;
        }
        input.seek(SeekFrom::Start(entry.offset))?;
        let mut out = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&to)?;
        io::copy(&mut (&mut input).take(entry.size), &mut out)?;
        out.flush()?;
    }
    Ok(())
}

fn walk_declared(root: &Path, prefix: &str, declared: &HashSet<&str>) -> Result<(), BackupError> {
    for entry in fs::read_dir(root)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        let path = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        if !declared.contains(path.as_str()) {
            return bad("Staged workspace contains files absent from its manifest.");
        }
        let meta = fs::symlink_metadata(root.join(&name))?;
        if meta.file_type().is_symlink() {
            return bad("Staged workspace contains a symbolic link.");
        }
        if meta.is_dir() {
            walk_declared(&root.join(&name), &path, declared)?;
        }
    }
    Ok(())
}

/// `validateStaged`.
pub(super) fn validate_staged(
    staged: &Path,
    expected: Option<&[Entry]>,
) -> Result<Manifest, BackupError> {
    let manifest = validate_manifest(&private_json(&staged.join("manifest.json"))?)?;
    if expected.is_some_and(|expected| expected.len() != manifest.entries.len() + 2) {
        return bad("Archive entries do not match the backup manifest.");
    }
    let data = staged.join("data");
    let declared: HashSet<&str> = manifest.entries.iter().map(|e| e.path.as_str()).collect();
    walk_declared(&data, "", &declared)?;
    let archived: Option<HashMap<&str, &Entry>> =
        expected.map(|expected| expected.iter().map(|e| (e.name.as_str(), e)).collect());
    for entry in &manifest.entries {
        let path = data.join(&entry.path);
        let meta = fs::symlink_metadata(&path)?;
        let matches = !meta.file_type().is_symlink()
            && if entry.directory {
                meta.is_dir()
            } else {
                meta.is_file() && meta.len() == entry.size
            };
        if !matches {
            return bad("Staged workspace files do not match the backup manifest.");
        }
        if let Some(archived) = &archived {
            let in_archive = archived.get(format!("data/{}", entry.path).as_str());
            if !in_archive.is_some_and(|a| {
                (a.kind == Kind::Directory) == entry.directory && a.size == entry.size
            }) {
                return bad("Archive contents do not match the backup manifest.");
            }
        }
        if !entry.directory {
            let Copied { sha256, .. } = hash_file(&path)?;
            if sha256 != entry.sha256 {
                return bad("A workspace backup file failed its checksum.");
            }
        }
        fs::set_permissions(&path, fs::Permissions::from_mode(entry.mode))?;
    }
    let number = |key: &str| manifest.summary[key].as_u64();
    if Some(count_roster(&data, "bots.json")? as u64) != number("bots")
        || Some(count_roster(&data, "groups.json")? as u64) != number("groups")
    {
        return bad("The backup roster does not match its summary.");
    }
    if data.join("config.json").exists() {
        let config = private_json(&data.join("config.json"))?;
        if serde_json::to_string(&config).ok()
            != serde_json::to_string(&portable_config(&config)?).ok()
        {
            return bad("Workspace backup contains non-portable connection settings.");
        }
    }
    for name in ["webhooks.json", "webhooks-events.json"] {
        if !data.join(name).exists() {
            continue;
        }
        let value = private_json(&data.join(name))?;
        let carries = |hook: &Value, fields: &[&str]| fields.iter().any(|f| hook.get(*f).is_some());
        let secret = |list: &Value, field_list: &[&str], inner: bool| {
            list.as_array().is_some_and(|items| {
                items
                    .iter()
                    .any(|i| carries(if inner { &i["webhook"] } else { i }, field_list))
            })
        };
        if !value.is_object()
            || secret(&value["webhooks"], &["secretHash", "sealedSecret"], false)
            || secret(&value["deleted"], &["sealedSecret"], true)
        {
            return bad("Workspace backup contains webhook credentials.");
        }
    }
    let (threads, messages) = database_counts(&data.join("messages.db"))?;
    if Some(messages as u64) != number("messages") || Some(threads as u64) != number("threads") {
        return bad("The message database does not match the backup summary.");
    }
    Ok(manifest)
}

fn newer(backup: &str, current: &str) -> bool {
    let parse = |v: &str| -> Option<[u64; 3]> {
        let core = v.split(['-', '+']).next()?;
        let mut parts = core.split('.');
        let out = [
            parts.next()?.parse().ok()?,
            parts.next()?.parse().ok()?,
            parts.next()?.parse().ok()?,
        ];
        parts.next().is_none().then_some(out)
    };
    let (Some(a), Some(b)) = (parse(backup), parse(current)) else {
        return false;
    };
    a > b
}

/// Blocking: derives the key (128 MiB) and reads the whole backup.
pub fn stage(
    data_dir: &Path,
    archive: &Path,
    password: &str,
    current_app_version: Option<&str>,
) -> Result<Staged, BackupError> {
    let root = fs::canonicalize(data_dir)?;
    let (id, job) = new_job(&root)?;
    let staged = (|| {
        let plaintext = job.join("archive.tar");
        open(archive, password, &plaintext)?;
        let entries = inspect(&plaintext)?;
        let folder = job.join("staged");
        fs::DirBuilder::new().mode(0o700).create(&folder)?;
        extract(&plaintext, &entries, &folder)?;
        let manifest = validate_staged(&folder, Some(&entries))?;
        if current_app_version.is_some_and(|current| {
            newer(
                manifest.summary["appVersion"].as_str().unwrap_or_default(),
                current,
            )
        }) {
            return bad(
                "This backup was made by a newer OpenMausBot version. Update the app before restoring it.",
            );
        }
        fs::remove_file(&plaintext)?;
        let ready = serde_json::json!({"id": id, "summary": manifest.summary});
        fs::write(job.join("ready.json"), ready.to_string())?;
        Ok(Staged {
            id: id.clone(),
            summary: manifest.summary,
        })
    })();
    if staged.is_err() {
        let _ = fs::remove_dir_all(&job);
    }
    staged
}

/// For the fuzz targets: the entries of an uncompressed tar file Node's checks would let through, or why not.
#[doc(hidden)]
pub fn check_tar(path: &Path) -> Result<usize, BackupError> {
    inspect(path).map(|entries| entries.len())
}

/// For the fuzz targets: whether `validate_manifest` accepts this manifest.
#[doc(hidden)]
pub fn check_manifest(value: &Value) -> bool {
    validate_manifest(value).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(seed: u64, len: usize) -> Vec<u8> {
        let mut state = seed | 1;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 24) as u8
            })
            .collect()
    }

    #[test]
    fn noise_and_damaged_tars_never_panic_and_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.tar");
        let mut valid = Vec::new();
        let mut writer = super::super::tar::Writer::new(&mut valid);
        writer.directory("data", 0o700).unwrap();
        writer.file("data/a.txt", 0o600, 5, &b"hello"[..]).unwrap();
        writer.finish().unwrap();
        assert_eq!(
            check_tar_bytes(&path, &valid),
            Err(()),
            "no manifest, so refused, but read"
        );
        for seed in 0..200u64 {
            let mut bytes = if seed % 2 == 0 {
                noise(seed, 100 + (seed as usize) * 7)
            } else {
                valid.clone()
            };
            if seed % 2 == 1 {
                let at = (seed as usize * 31) % bytes.len();
                bytes[at] ^= (seed as u8) | 1;
                bytes.truncate(bytes.len() - (seed as usize % 600));
            }
            assert!(check_tar_bytes(&path, &bytes).is_err(), "seed {seed}");
        }
    }

    #[test]
    fn a_tar_of_too_many_entries_is_refused_and_a_full_one_is_judged_quickly() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.tar");
        let tar = |files: usize| {
            let mut writer = super::super::tar::Writer::new(Vec::new());
            writer.file("manifest.json", 0o600, 0, &b""[..]).unwrap();
            writer.directory("data", 0o700).unwrap();
            for at in 0..files {
                writer
                    .file(&format!("data/{at}"), 0o600, 0, &b""[..])
                    .unwrap();
            }
            writer.finish().unwrap()
        };
        let started = std::time::Instant::now();
        assert_eq!(
            check_tar_bytes(&path, &tar(MAX_FILES)),
            Ok(MAX_FILES + 2),
            "the most a backup holds"
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(30));
        assert!(check_tar_bytes(&path, &tar(MAX_FILES + 1)).is_err());
        assert_eq!(
            read_entries(&path, 10).unwrap().len(),
            11,
            "it stops reading"
        );
    }

    #[test]
    fn a_size_near_the_largest_number_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.tar");
        let mut writer = super::super::tar::Writer::new(Vec::new());
        writer.directory("data", 0o700).unwrap();
        writer.file("data/a", 0o600, 0, &b""[..]).unwrap();
        let mut bytes = writer.finish().unwrap();
        let header = &mut bytes[512..1024];
        header[124..136].copy_from_slice(&[0x80, 0, 0, 0, 255, 255, 255, 255, 255, 255, 255, 255]);
        header[148..156].fill(b' ');
        let sum: u32 = header.iter().map(|byte| u32::from(*byte)).sum();
        header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        assert!(check_tar_bytes(&path, &bytes).is_err());
        assert!(read_entries(&path, 10).is_err());
    }

    fn check_tar_bytes(path: &Path, bytes: &[u8]) -> Result<usize, ()> {
        std::fs::write(path, bytes).unwrap();
        check_tar(path).map_err(|_| ())
    }

    #[test]
    fn manifests_of_every_wrong_shape_are_refused() {
        for text in [
            "null",
            "[]",
            "{}",
            r#"{"summary":{},"entries":[]}"#,
            r#"{"summary":1}"#,
            r#"{"entries":{"length":2}}"#,
        ] {
            assert!(
                !check_manifest(&serde_json::from_str(text).unwrap()),
                "{text}"
            );
        }
    }
}
