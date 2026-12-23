//! `restorePaths(source, destination).message(row)` of server/workspace-backup-paths.ts for two POSIX folders: the paths
//! a sent row keeps in its attachment fields move from the sender's folder to this one's.

use serde_json::Value;

const PATH_KEYS: [&str; 12] = [
    "cwd",
    "pinnedCwd",
    "workspace",
    "configDir",
    "profileDirectory",
    "agentDir",
    "dataDir",
    "home",
    "cli",
    "path",
    "filePath",
    "localPath",
];
const FIELDS: [&str; 5] = ["attachments", "images", "fileAttachments", "file", "card"];
const DEVICES: [&str; 4] = ["con", "prn", "aux", "nul"];

/// Why a row's paths cannot be moved here exactly as Node moves them.
pub struct Unsupported;

fn windows(path: &str) -> bool {
    let bytes = path.as_bytes();
    (bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/'))
        || path.starts_with("\\\\")
}

fn reserved(part: &str) -> bool {
    let name = part.split('.').next().unwrap_or(part).to_ascii_lowercase();
    DEVICES.contains(&name.as_str())
        || (name.len() == 4
            && (name.starts_with("com") || name.starts_with("lpt"))
            && matches!(name.as_bytes()[3], b'1'..=b'9'))
}

fn valid_relative(path: &str) -> bool {
    !path.is_empty()
        && path.encode_utf16().count() <= 4096
        && !path.starts_with('/')
        && !path.contains(['\\', '\0', ':'])
        && path.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && !part.ends_with(['.', ' '])
                && !reserved(part)
        })
}

pub struct Paths {
    root: String,
    destination: String,
}

impl Paths {
    /// None when the folders are the same: nothing moves.
    pub fn new(source: &str, destination: &str) -> Result<Option<Self>, Unsupported> {
        if source == destination {
            return Ok(None);
        }
        if windows(source) || windows(destination) || source.contains('\\') {
            return Err(Unsupported);
        }
        Ok(Some(Self {
            root: source.trim_end_matches('/').to_owned(),
            destination: destination.trim_end_matches('/').to_owned(),
        }))
    }

    fn rebase(&self, value: &str) -> String {
        let normalized = value.replace('\\', "/");
        let suffix = match normalized.strip_prefix(&self.root) {
            Some("") => "",
            Some(rest) => match rest.strip_prefix('/') {
                Some(suffix) => suffix,
                None => return value.to_owned(),
            },
            None => return value.to_owned(),
        };
        if suffix.is_empty() {
            return self.destination.clone();
        }
        if !valid_relative(suffix) {
            return value.to_owned();
        }
        format!("{}/{suffix}", self.destination)
    }

    fn fields(&self, value: &mut Value) {
        match value {
            Value::Array(items) => items.iter_mut().for_each(|item| self.fields(item)),
            Value::Object(object) => {
                for (key, item) in object.iter_mut() {
                    match item {
                        Value::String(text) if PATH_KEYS.contains(&key.as_str()) => {
                            *text = self.rebase(text);
                        }
                        Value::Array(_) | Value::Object(_) => self.fields(item),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    /// Moves the paths of a row's attachment fields; refuses a row whose text names attachments by tag, which Node reads as Markdown.
    pub fn message(&self, row: &mut Value) -> Result<(), Unsupported> {
        if row["text"]
            .as_str()
            .is_some_and(|text| text.contains("<attached-"))
        {
            return Err(Unsupported);
        }
        for field in FIELDS {
            if let Some(value) = row.get_mut(field) {
                self.fields(value);
            }
        }
        Ok(())
    }
}
