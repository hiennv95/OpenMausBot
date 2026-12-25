//! The `mcpServers` section of `config.json`, saved as pinned Node's `saveConfig` saves it (server/config.ts,
//! server/config-backup.ts, server/unreadable-aside.ts): a dated copy of the file first, then the whole file replaced
//! atomically; a file that cannot be read, or is not a record, is left as it is and the save refused.
use omb_backend::memory::store::write_atomic;
use regex::Regex;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::io;
use std::path::Path;
use std::sync::LazyLock;

const BACKUP_PREFIX: &str = "config.json.bak.";
const BACKUPS_KEPT: usize = 10;
const ASIDE_COPIES: usize = 5;

/// Why a save was refused: the answer is a 503 with this text, and the file was not touched.
pub(super) struct Refused(pub String);

enum Stored {
    Missing,
    Whole(Map<String, Value>, String),
    Unreadable(String),
    Invalid(&'static str),
}

fn reason(error: &io::Error, path: &Path) -> String {
    match error.kind() {
        io::ErrorKind::PermissionDenied => {
            format!("EACCES: permission denied, open '{}'", path.display())
        }
        _ if error.raw_os_error() == Some(21) => {
            "EISDIR: illegal operation on a directory, read".to_owned()
        }
        _ => error.to_string(),
    }
}

fn stored(path: &Path) -> Stored {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Stored::Missing,
        Err(error) => return Stored::Unreadable(reason(&error, path)),
    };
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let json = text.strip_prefix('\u{feff}').unwrap_or(&text);
    match omb_backend::json_input::from_str::<Value>(json) {
        Ok(Value::Object(record)) => Stored::Whole(record, text),
        Ok(_) => Stored::Invalid("it is not a JSON object"),
        Err(_) => Stored::Invalid("it is not valid JSON"),
    }
}

fn aside(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    let digest = Sha256::digest(&bytes);
    let name = path.file_name()?.to_string_lossy().into_owned();
    let kept = path.with_file_name(format!(
        "{name}.unreadable-{}",
        digest
            .iter()
            .take(6)
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    ));
    if kept.exists() {
        return Some(kept.display().to_string());
    }
    let copies = fs::read_dir(path.parent()?)
        .ok()?
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(&format!("{name}.unreadable-"))
        })
        .count();
    if copies >= ASIDE_COPIES {
        return None;
    }
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&kept)
        .and_then(|mut file| io::Write::write_all(&mut file, &bytes))
        .ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&kept, fs::Permissions::from_mode(0o600)).ok()?;
    }
    Some(kept.display().to_string())
}

fn backups(dir: &Path) -> Vec<(String, String, u64)> {
    static NAME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^config\.json\.bak\.([0-9]{8})-([0-9]{6})(?:-([0-9]+))?$")
            .expect("backup name")
    });
    let mut copies: Vec<(String, String, u64)> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let found = NAME.captures(&name)?;
            let order = found
                .get(3)
                .map_or(0, |order| order.as_str().parse().unwrap_or(u64::MAX));
            Some((name.clone(), format!("{}-{}", &found[1], &found[2]), order))
        })
        .collect();
    copies.sort_by(|a, b| a.1.cmp(&b.1).then(a.2.cmp(&b.2)));
    copies
}

/// `writeConfigBackup`: a dated copy of the file as it is now, beside it; false where it could not be written.
fn write_backup(dir: &Path, text: &str) -> bool {
    let base = format!(
        "{BACKUP_PREFIX}{}",
        jiff::Timestamp::now().strftime("%Y%m%d-%H%M%S")
    );
    let first = backups(dir)
        .iter()
        .filter(|copy| copy.0.starts_with(&base))
        .map(|copy| copy.2.saturating_add(1))
        .max()
        .unwrap_or(0);
    for taken in first..first.saturating_add(100) {
        let name = if taken == 0 {
            base.clone()
        } else {
            format!("{base}-{taken}")
        };
        let target = dir.join(&name);
        if target.exists() {
            continue;
        }
        if write_atomic(&target, text).is_err() {
            return false;
        }
        let copies = backups(dir);
        let removable: Vec<_> = copies.iter().filter(|copy| copy.0 != name).collect();
        for copy in removable
            .into_iter()
            .take(copies.len().saturating_sub(BACKUPS_KEPT))
        {
            let _ = fs::remove_file(dir.join(&copy.0));
        }
        return true;
    }
    false
}

/// `saveConfig({ mcpServers })`: the whole section replaced, every other setting kept as it was read.
pub(super) fn save_mcp_servers(
    dir: &Path,
    servers: Map<String, Value>,
) -> io::Result<Result<(), Refused>> {
    let path = dir.join("config.json");
    let named = path.display();
    let refuse = |why: String, kept: String| {
        Ok(Err(Refused(format!(
            "The settings file {named} was left as it is because {why}, so nothing was saved. Repair the file, or put a dated copy back with \"openmausbot config restore\".{kept}"
        ))))
    };
    let (mut disk, before) = match stored(&path) {
        Stored::Missing => (Map::new(), None),
        Stored::Whole(record, text) => (record, Some(text)),
        Stored::Unreadable(why) => {
            return refuse(format!("it could not be read ({why})"), String::new());
        }
        Stored::Invalid(why) => {
            let kept = aside(&path).map_or(String::new(), |copy| {
                format!(" A copy of it was kept at {copy}.")
            });
            return refuse(format!("it is not a settings file ({why})"), kept);
        }
    };
    disk.insert("mcpServers".into(), Value::Object(servers));
    let mut whole = Value::Object(disk);
    omb_backend::memory::adopt::as_js_numbers(&mut whole);
    fs::create_dir_all(dir)?;
    if let Some(text) = before
        && !write_backup(dir, &text)
    {
        return Ok(Err(Refused(format!(
            "The settings file {named} was left as it is because its dated copy could not be written, so nothing was saved."
        ))));
    }
    write_atomic(
        &path,
        &serde_json::to_string_pretty(&whole).map_err(io::Error::other)?,
    )?;
    Ok(Ok(()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn servers() -> Map<String, Value> {
        json!({"google-gmail": {"type": "http", "url": "https://gmailmcp.googleapis.com/mcp/v1"}})
            .as_object()
            .cloned()
            .unwrap()
    }

    #[test]
    fn a_save_replaces_the_section_keeps_the_rest_and_leaves_a_dated_copy() {
        let dir = tempfile::tempdir().unwrap();
        let original = r#"{"profile": {"aboutMe": "x"}, "mcpServers": {"old": {"command": "a"}}}"#;
        fs::write(dir.path().join("config.json"), original).unwrap();
        assert!(save_mcp_servers(dir.path(), servers()).unwrap().is_ok());
        let saved: Value =
            serde_json::from_str(&fs::read_to_string(dir.path().join("config.json")).unwrap())
                .unwrap();
        assert_eq!(saved["profile"]["aboutMe"], "x");
        assert_eq!(saved["mcpServers"], Value::Object(servers()));
        let copies = backups(dir.path());
        assert_eq!(copies.len(), 1);
        assert_eq!(
            fs::read_to_string(dir.path().join(&copies[0].0)).unwrap(),
            original
        );
    }

    #[test]
    fn a_missing_file_is_created_without_a_copy() {
        let dir = tempfile::tempdir().unwrap();
        assert!(save_mcp_servers(dir.path(), servers()).unwrap().is_ok());
        assert!(dir.path().join("config.json").exists());
        assert!(backups(dir.path()).is_empty());
    }

    #[test]
    fn a_file_that_is_not_a_settings_file_is_left_as_it_is_and_the_save_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        fs::write(&path, "[1, 2]").unwrap();
        let Err(refused) = save_mcp_servers(dir.path(), servers()).unwrap() else {
            panic!("the save should be refused");
        };
        assert!(
            refused
                .0
                .contains("it is not a settings file (it is not a JSON object)"),
            "{}",
            refused.0
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "[1, 2]");
        assert!(backups(dir.path()).is_empty());
    }
}
