use super::{
    Failure, SECRET_REFUSAL, canonical_roots, in_secret_folder, names, outside, reference,
};
use serde_json::{Value, json};
use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use unicode_normalization::UnicodeNormalization;

const MAX_ENTRIES: usize = 200;

pub(super) struct Folder {
    pub listing: Value,
    pub path: PathBuf,
    names: Vec<String>,
}

impl Folder {
    pub(super) fn lists(&self, entry: &str) -> bool {
        self.names.iter().any(|name| name == entry)
    }
}

/// Pinned Node's `readMessageFolder` (server/message-file.ts): the files of a folder a message links, inside its roots.
pub(super) fn read(href: &str, roots: &[PathBuf]) -> Result<Folder, Failure> {
    let requested = reference::path(href, false, true)?;
    let roots = canonical_roots(roots);
    if roots.is_empty() {
        return Err(Failure::new(404, "the linked folder is unavailable"));
    }
    let requested = Path::new(&requested);
    let mut candidates: Vec<PathBuf> = if requested.is_absolute() {
        vec![reference::resolve(Path::new("/"), requested)]
    } else {
        roots
            .iter()
            .map(|root| reference::resolve(root, requested))
            .collect()
    };
    let mut seen = Vec::new();
    candidates.retain(|candidate| {
        let fresh = !seen.contains(candidate);
        seen.push(candidate.clone());
        fresh
    });
    let mut saw_outside = false;
    for candidate in candidates {
        let Ok(folder) = std::fs::canonicalize(&candidate) else {
            continue;
        };
        let Some(root) = roots.iter().find(|root| folder.starts_with(root)) else {
            saw_outside = true;
            continue;
        };
        if in_secret_folder(&folder) {
            return Err(Failure::new(403, SECRET_REFUSAL));
        }
        let is_folder = std::fs::metadata(&folder)
            .map_err(|_| Failure::new(404, "the linked folder is unavailable"))?
            .is_dir();
        if !is_folder {
            return Err(Failure::new(400, "the link does not point to a folder"));
        }
        let mut found: Vec<String> = std::fs::read_dir(&folder)
            .map_err(|_| Failure::new(404, "the linked folder is unavailable"))?
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .collect();
        found.sort_by(|a, b| locale_compare(a, b));
        let mut entries = Vec::new();
        let mut names = Vec::new();
        let mut truncated = false;
        for name in found {
            let child = folder.join(&name);
            let Ok(own) = std::fs::symlink_metadata(&child) else {
                continue;
            };
            if !own.is_file() && !own.file_type().is_symlink() {
                continue;
            }
            let Ok(target) = std::fs::canonicalize(&child) else {
                continue;
            };
            if !target.starts_with(root) || in_secret_folder(&target) {
                continue;
            }
            let Ok(info) = std::fs::metadata(&target) else {
                continue;
            };
            if !info.is_file() {
                continue;
            }
            if entries.len() >= MAX_ENTRIES {
                truncated = true;
                break;
            }
            entries.push(
                json!({ "name": name, "bytes": info.len(), "mime": names::mime_for(&target) }),
            );
            names.push(name);
        }
        let shown = folder
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        return Ok(Folder {
            listing: json!({ "name": shown, "entries": entries, "truncated": truncated }),
            path: folder,
            names,
        });
    }
    Err(if saw_outside {
        outside()
    } else {
        Failure::new(404, "the linked folder is unavailable")
    })
}

/// The `file:` link of a path, as Node's `pathToFileURL(path).href` spells it.
pub(super) fn file_link(path: &Path) -> Option<String> {
    url::Url::from_file_path(path)
        .ok()
        .map(|link| link.as_str().to_owned())
}

/// ICU's root collation order of the printable ASCII characters, which `String.prototype.localeCompare` uses on the
/// en-US locale of Node 26: whitespace, punctuation and symbols, digits, then letters with case only a tertiary
/// difference.
const ASCII_ORDER: &str = " _-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$0123456789abcdefghijklmnopqrstuvwxyz";

struct Weights {
    primary: Vec<u32>,
    secondary: Vec<u32>,
    tertiary: Vec<u8>,
}

fn weights(text: &str) -> Weights {
    let mut weights = Weights {
        primary: Vec::new(),
        secondary: Vec::new(),
        tertiary: Vec::new(),
    };
    for character in text.nfd() {
        if unicode_normalization::char::is_combining_mark(character) {
            if let Some(last) = weights.secondary.last_mut() {
                *last = last.saturating_mul(4096).saturating_add(character as u32);
            }
            continue;
        }
        let lower = character.to_lowercase().next().unwrap_or(character);
        let primary = match ASCII_ORDER.find(lower) {
            Some(at) if lower.is_ascii() => at as u32,
            _ => 0x1_0000 + lower as u32,
        };
        weights.primary.push(primary);
        weights.secondary.push(0);
        weights.tertiary.push(u8::from(character != lower));
    }
    weights
}

/// `a.localeCompare(b)` for file names: primary letters, then accents, then case.
pub(super) fn locale_compare(a: &str, b: &str) -> Ordering {
    let (a, b) = (weights(a), weights(b));
    a.primary
        .cmp(&b.primary)
        .then_with(|| a.secondary.cmp(&b.secondary))
        .then_with(|| a.tertiary.cmp(&b.tertiary))
}

#[cfg(test)]
mod tests {
    use super::locale_compare;

    #[test]
    fn names_sort_as_node_sorts_them_with_locale_compare() {
        let mut names = vec![
            "a.txt", "A.txt", "ab", "a-b", "B.txt", "b.txt", "10.txt", "9.txt", "_x", "é.txt",
            "e.txt", "f.txt", "Ab", "aB", "a b", "a_b",
        ];
        names.sort_by(|a, b| locale_compare(a, b));
        assert_eq!(
            names,
            [
                "_x", "10.txt", "9.txt", "a b", "a_b", "a-b", "a.txt", "A.txt", "ab", "aB", "Ab",
                "b.txt", "B.txt", "e.txt", "é.txt", "f.txt"
            ]
        );
        let mut printable: Vec<String> =
            (32u8..127).map(|byte| (byte as char).to_string()).collect();
        printable.sort_by(|a, b| locale_compare(a, b));
        assert_eq!(
            printable.concat(),
            " _-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$0123456789aAbBcCdDeEfFgGhHiIjJkKlLmMnNoOpPqQrRsStTuUvVwWxXyYzZ"
        );
    }
}
