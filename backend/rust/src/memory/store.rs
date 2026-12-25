//! Pinned Node's `server/memory-store.ts` and the memory helpers of `server/workspace.ts` it uses.
//!
//! Security: a memory path is one of four shapes, never a sanitised arbitrary path, and its real location must stay inside
//! the bot's own folder: a bot can turn `memory/` or a topic into a link to anywhere.

use std::cmp::Ordering;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::template_privacy::redact_credentials;

pub const MEMORY_INDEX: &str = "MEMORY.md";
pub const THREAD_NOTES_DIR: &str = "threads";
pub const MEMORY_MAX_LINES: usize = 200;
pub const MEMORY_MAX_BYTES: usize = 24_000;
pub const MEMORY_FILE_MAX_BYTES: usize = 256 * 1024;
const SEP: &str = " · ";

const MEMORY_SEED_EN: &str = "# Memory\n\nDurable notes this bot keeps between tasks. The first 200 lines\nload at the start of every session — keep this file short and curated.\nLonger notes belong in memory/<topic>.md files, read on demand.\n";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocKind {
    Index,
    Topic,
    Log,
    Thread,
}

#[derive(Debug, Clone)]
pub struct DocRef {
    pub path: String,
    pub kind: DocKind,
    pub name: String,
}

/// `MemoryStoreError`: 400 path or forbidden, 409 conflict (with what is on disk now), 413 too large.
#[derive(Debug, Clone, PartialEq)]
pub struct StoreError {
    pub code: &'static str,
    pub status: u16,
    pub message: String,
    pub conflict: Option<(String, String)>,
}

impl StoreError {
    pub fn new(code: &'static str, status: u16, message: String) -> Self {
        Self {
            code,
            status,
            message,
            conflict: None,
        }
    }

    /// The body `replyMemoryError` answers.
    pub fn body(&self) -> Value {
        let mut body = Map::new();
        body.insert("error".into(), json!(self.message));
        body.insert("code".into(), json!(self.code));
        if let Some((hash, current)) = &self.conflict {
            body.insert("currentHash".into(), json!(hash));
            body.insert("current".into(), json!(current));
        }
        Value::Object(body)
    }
}

/// A failure that is not a `MemoryStoreError`: Node lets it reach its catch-all.
#[derive(Debug)]
pub enum Failure {
    Store(StoreError),
    Io(io::Error),
}

impl From<StoreError> for Failure {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

fn quoted(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_default()
}

fn path_error(path: &str) -> StoreError {
    StoreError::new(
        "path",
        400,
        format!(
            "not a memory file: {} — use MEMORY.md, memory/<topic>.md or memory/log/<day>.md",
            quoted(path)
        ),
    )
}

/// `isMemoryTopicName`.
pub fn is_topic_name(name: &str) -> bool {
    static TOPIC: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[\p{L}\p{N}_][\p{L}\p{N}_ .-]{0,199}\.md$").expect("topic name")
    });
    TOPIC.is_match(name)
}

fn is_word_id(text: &str, max: usize) -> bool {
    let count = text.chars().count();
    (1..=max).contains(&count)
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// `threadNotesPath`.
pub fn thread_notes_path(thread_id: &str) -> String {
    format!("memory/{THREAD_NOTES_DIR}/{thread_id}.md")
}

/// `parseMemoryPath`: an allowlist of four shapes.
pub fn parse_memory_path(path: &str) -> Result<DocRef, StoreError> {
    let doc = |kind, name: &str| {
        Ok(DocRef {
            path: path.to_owned(),
            kind,
            name: name.to_owned(),
        })
    };
    if path.is_empty() {
        return Err(path_error(path));
    }
    if path == MEMORY_INDEX {
        return doc(DocKind::Index, MEMORY_INDEX);
    }
    let parts: Vec<&str> = path.split('/').collect();
    match parts.as_slice() {
        ["memory", name] if is_topic_name(name) => doc(DocKind::Topic, name),
        ["memory", "log", name] if is_topic_name(name) => doc(DocKind::Log, name),
        ["memory", THREAD_NOTES_DIR, name]
            if name
                .strip_suffix(".md")
                .is_some_and(|stem| is_word_id(stem, 128)) =>
        {
            doc(DocKind::Thread, name)
        }
        _ => Err(path_error(path)),
    }
}

pub fn is_thread_notes(path: &str) -> bool {
    parse_memory_path(path).is_ok_and(|doc| doc.kind == DocKind::Thread)
}

fn relative_segments(doc: &DocRef) -> Vec<&str> {
    match doc.kind {
        DocKind::Index => vec![MEMORY_INDEX],
        DocKind::Topic => vec!["memory", &doc.name],
        DocKind::Thread => vec!["memory", THREAD_NOTES_DIR, &doc.name],
        DocKind::Log => vec!["memory", "log", &doc.name],
    }
}

/// `hashMemoryText`.
pub fn hash_text(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn line_count(raw: &str) -> usize {
    if raw.is_empty() {
        0
    } else {
        raw.split('\n').count()
    }
}

/// `memoryCapacity`: cut exactly as the prompt loads the index, lines first, then bytes.
pub fn capacity(raw: &str) -> Map<String, Value> {
    let lines = line_count(raw);
    let mut loaded = raw.to_owned();
    let mut truncated = false;
    if lines > MEMORY_MAX_LINES {
        loaded = raw
            .split('\n')
            .take(MEMORY_MAX_LINES)
            .collect::<Vec<_>>()
            .join("\n");
        truncated = true;
    }
    if loaded.len() > MEMORY_MAX_BYTES {
        loaded = String::from_utf8_lossy(&loaded.as_bytes()[..MEMORY_MAX_BYTES])
            .trim_end_matches('\u{FFFD}')
            .to_owned();
        truncated = true;
    }
    let mut out = Map::new();
    out.insert("lines".into(), json!(lines));
    out.insert("bytes".into(), json!(raw.len()));
    out.insert("maxLines".into(), json!(MEMORY_MAX_LINES));
    out.insert("maxBytes".into(), json!(MEMORY_MAX_BYTES));
    out.insert("loadedLines".into(), json!(line_count(&loaded)));
    out.insert("loadedBytes".into(), json!(loaded.len()));
    out.insert("truncated".into(), json!(truncated));
    out.insert("hash".into(), json!(hash_text(raw)));
    out
}

/// `String.prototype.localeCompare` under the default collation, closely enough for file names.
pub fn locale_compare(a: &str, b: &str) -> Ordering {
    let fold = |text: &str| -> Vec<(bool, char)> {
        text.chars()
            .map(|ch| {
                (
                    !ch.is_alphanumeric(),
                    ch.to_lowercase().next().unwrap_or(ch),
                )
            })
            .collect()
    };
    fold(a).cmp(&fold(b)).then_with(|| {
        let case = |text: &str| -> Vec<bool> { text.chars().map(char::is_uppercase).collect() };
        case(a).cmp(&case(b))
    })
}

pub(crate) fn modified_ms(meta: &fs::Metadata) -> f64 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0.0, |elapsed| elapsed.as_secs_f64() * 1000.0)
}

/// `writeFileAtomic` with a mode: a reader sees the whole old file or the whole new one.
pub fn write_atomic(path: &Path, text: &str) -> io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    temp.write_all(text.as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn create_private_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(path)
    }
}

/// The bots' memory folders under `<data>/workspaces`.
pub struct MemoryFiles {
    data_dir: PathBuf,
}

impl MemoryFiles {
    pub fn new(data_dir: PathBuf) -> Self {
        Self { data_dir }
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// `workspaceDir`.
    pub fn workspace_dir(&self, bot_id: &str) -> PathBuf {
        self.data_dir.join("workspaces").join(bot_id)
    }

    fn assert_bot_id(bot_id: &str) -> Result<(), StoreError> {
        if is_word_id(bot_id, 128) {
            Ok(())
        } else {
            Err(StoreError::new("path", 400, "invalid bot id".into()))
        }
    }

    /// `ensureWorkspace`: the memory folder, private, and the index seeded when it is missing.
    pub fn ensure_workspace(&self, bot_id: &str) -> io::Result<PathBuf> {
        let dir = self.workspace_dir(bot_id);
        create_private_dir(&dir.join("memory"))?;
        let index = dir.join(MEMORY_INDEX);
        if !index.exists() {
            write_atomic(&index, MEMORY_SEED_EN)?;
        }
        Ok(dir)
    }

    /// `resolveMemoryPath`.
    pub fn resolve(&self, bot_id: &str, path: &str) -> Result<PathBuf, StoreError> {
        Self::assert_bot_id(bot_id)?;
        let doc = parse_memory_path(path)?;
        let root = self.workspace_dir(bot_id);
        let mut absolute = root.clone();
        absolute.extend(relative_segments(&doc));
        let Ok(real_root) = fs::canonicalize(&root) else {
            return Ok(absolute);
        };
        let mut ancestor = absolute.parent().map(Path::to_path_buf).unwrap_or_default();
        while !ancestor.exists() && ancestor != root {
            ancestor = ancestor.parent().map(Path::to_path_buf).unwrap_or_default();
        }
        let escapes = || {
            StoreError::new(
                "path",
                400,
                format!("memory path escapes the workspace: {}", quoted(path)),
            )
        };
        let real_ancestor = fs::canonicalize(&ancestor).map_err(|_| escapes())?;
        if !real_ancestor.starts_with(&real_root) {
            return Err(escapes());
        }
        if fs::symlink_metadata(&absolute).is_ok_and(|meta| meta.file_type().is_symlink()) {
            return Err(StoreError::new(
                "path",
                400,
                format!("memory file is a link, not a file: {}", quoted(path)),
            ));
        }
        Ok(absolute)
    }

    fn list_markdown(dir: &Path, prefix: &str) -> Vec<Value> {
        let Ok(entries) = fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut files: Vec<(f64, String, Value)> = entries
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !is_topic_name(&name) {
                    return None;
                }
                let meta = fs::symlink_metadata(entry.path()).ok()?;
                if !meta.is_file() {
                    return None;
                }
                let modified = modified_ms(&meta).round();
                let info = json!({
                    "path": format!("{prefix}/{name}"), "name": name, "bytes": meta.len(), "modifiedAt": modified as i64,
                });
                Some((modified, name, info))
            })
            .collect();
        files.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(Ordering::Equal)
                .then_with(|| locale_compare(&a.1, &b.1))
        });
        files.into_iter().map(|(_, _, info)| info).collect()
    }

    /// `memoryOverview`.
    pub fn overview(&self, bot_id: &str) -> Result<Map<String, Value>, Failure> {
        Self::assert_bot_id(bot_id)?;
        let root = self.workspace_dir(bot_id);
        let index = self.resolve(bot_id, MEMORY_INDEX)?;
        let raw = fs::read_to_string(index).unwrap_or_default();
        let mut out = Map::new();
        out.insert("botId".into(), json!(bot_id));
        out.insert("workspacePath".into(), json!(root.to_string_lossy()));
        out.insert("index".into(), Value::Object(capacity(&raw)));
        out.insert(
            "topics".into(),
            Value::Array(Self::list_markdown(&root.join("memory"), "memory")),
        );
        out.insert(
            "logs".into(),
            Value::Array(Self::list_markdown(
                &root.join("memory").join("log"),
                "memory/log",
            )),
        );
        Ok(out)
    }

    /// `readMemoryDoc`: a missing file reads as empty.
    pub fn read_doc(&self, bot_id: &str, path: &str) -> Result<Doc, Failure> {
        let absolute = self.resolve(bot_id, path)?;
        match fs::read_to_string(&absolute) {
            Ok(text) => Ok(Doc {
                path: path.to_owned(),
                hash: hash_text(&text),
                text,
                exists: true,
            }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Doc {
                path: path.to_owned(),
                text: String::new(),
                hash: hash_text(""),
                exists: false,
            }),
            Err(error) => Err(Failure::Io(error)),
        }
    }

    /// `writeMemoryDoc`: atomic, private and redacted; `expected_hash` refuses a save over a write the caller has not seen.
    pub fn write_doc(
        &self,
        bot_id: &str,
        path: &str,
        text: &str,
        expected_hash: Option<&str>,
    ) -> Result<Written, Failure> {
        let doc = parse_memory_path(path)?;
        self.ensure_workspace(bot_id)?;
        if matches!(doc.kind, DocKind::Log | DocKind::Thread) {
            let mut dir = self.workspace_dir(bot_id);
            let segments = relative_segments(&doc);
            dir.extend(&segments[..segments.len() - 1]);
            create_private_dir(&dir)?;
        }
        let absolute = self.resolve(bot_id, path)?;
        let after = redact_credentials(text, &[]);
        let current = self.read_doc(bot_id, path)?;
        if let Some(expected) = expected_hash
            && expected != current.hash
        {
            let mut error = StoreError::new(
                "conflict",
                409,
                "this file changed since you opened it — reload to see the new version, or save again to overwrite it".into(),
            );
            error.conflict = Some((current.hash.clone(), current.text.clone()));
            return Err(error.into());
        }
        let trims_log = doc.kind == DocKind::Log && after.len() < current.text.len();
        if after.len() > MEMORY_FILE_MAX_BYTES && !trims_log {
            return Err(StoreError::new(
                "too-large",
                413,
                format!(
                    "memory files are capped at {}KB — move longer notes into memory/<topic>.md files",
                    MEMORY_FILE_MAX_BYTES / 1024
                ),
            )
            .into());
        }
        write_atomic(&absolute, &after)?;
        Ok(Written {
            before: current.exists.then_some(current.text),
            hash: hash_text(&after),
            after,
        })
    }

    /// `deleteMemoryDoc`: the index is never deleted, only cleared.
    pub fn delete_doc(&self, bot_id: &str, path: &str) -> Result<Option<String>, Failure> {
        let doc = parse_memory_path(path)?;
        if doc.kind == DocKind::Index {
            return Err(StoreError::new(
                "forbidden",
                400,
                "MEMORY.md cannot be deleted — clear its text instead".into(),
            )
            .into());
        }
        let absolute = self.resolve(bot_id, path)?;
        let current = self.read_doc(bot_id, path)?;
        if current.exists {
            fs::remove_file(absolute)?;
        }
        Ok(current.exists.then_some(current.text))
    }

    /// `appendMemoryLog`: one stamped line in today's log, never loaded into a prompt.
    pub fn append_log(
        &self,
        bot_id: &str,
        text: Option<&str>,
        source: &str,
        now: jiff::civil::DateTime,
    ) -> Result<Value, Failure> {
        let Some(text) = text.filter(|text| !text.trim().is_empty()) else {
            return Ok(json!({
                "ok": false, "code": "invalid", "error": "memory_log needs the text of what happened.",
            }));
        };
        let source = clean_source(source);
        let from = if source.is_empty() {
            String::new()
        } else {
            format!("from {source}{SEP}")
        };
        let line = format!(
            "- {}{SEP}{from}{}",
            now.strftime("%H:%M"),
            normalise_entry_text(&redact_credentials(text, &[]))
        );
        let dir = self.ensure_workspace(bot_id)?.join("memory").join("log");
        create_private_dir(&dir)?;
        let name = format!("{}.md", now.strftime("%Y-%m-%d"));
        let path = dir.join(&name);
        let current = fs::read_to_string(&path).unwrap_or_default();
        let gap = if !current.is_empty() && !current.ends_with('\n') {
            "\n"
        } else {
            ""
        };
        write_atomic(&path, &format!("{current}{gap}{line}\n"))?;
        Ok(json!({ "ok": true, "file": format!("memory/log/{name}"), "line": line }))
    }
}

fn clean_source(source: &str) -> String {
    static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").expect("spaces"));
    let replaced = source.replace('·', "-");
    let collapsed = SPACES.replace_all(&replaced, " ");
    crate::data::js_slice(collapsed.trim(), 80)
}

fn normalise_entry_text(text: &str) -> String {
    static BULLET: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(?:[-*•]|\d+[.)])\s+").expect("bullet"));
    static LINE_BREAK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\s*\n\s*").expect("line break"));
    static BLANKS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[ \t]+").expect("blanks"));
    let trimmed = BULLET.replace(text.trim(), "").into_owned();
    if trimmed.contains("```") {
        return trimmed.replace('\n', "\n  ");
    }
    BLANKS
        .replace_all(&LINE_BREAK.replace_all(&trimmed, " "), " ")
        .into_owned()
}

/// `MemoryDoc`.
#[derive(Debug, Clone)]
pub struct Doc {
    pub path: String,
    pub text: String,
    pub hash: String,
    pub exists: bool,
}

impl Doc {
    pub fn fields(&self) -> Map<String, Value> {
        let mut out = Map::new();
        out.insert("path".into(), json!(self.path));
        out.insert("text".into(), json!(self.text));
        out.insert("hash".into(), json!(self.hash));
        out.insert("exists".into(), json!(self.exists));
        out
    }
}

/// `MemoryWriteResult` without its path.
#[derive(Debug, Clone)]
pub struct Written {
    pub before: Option<String>,
    pub after: String,
    pub hash: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_four_path_shapes_are_memory_files() {
        assert!(parse_memory_path("MEMORY.md").is_ok());
        assert!(parse_memory_path("memory/people.md").is_ok());
        assert!(parse_memory_path("memory/log/2026-01-01.md").is_ok());
        assert!(parse_memory_path("memory/threads/t-1.md").is_ok());
        for path in [
            "",
            "../x.md",
            "memory/a/b.md",
            "memory/.x.md",
            "notes.txt",
            "memory/threads/a.b.md",
        ] {
            assert!(parse_memory_path(path).is_err(), "{path}");
        }
    }

    #[test]
    fn the_capacity_cuts_lines_then_bytes() {
        let long = "a\n".repeat(250);
        let cut = capacity(&long);
        assert_eq!(cut["lines"], 251);
        assert_eq!(cut["loadedLines"], 200);
        assert_eq!(cut["truncated"], true);
    }
}
