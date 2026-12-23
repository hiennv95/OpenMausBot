//! Where the bytes of a file that crosses the link wait before they are stored (pinned Node server/bot-link/link-files.ts):
//! named for the place and the hand-off, never by a path the other side chose.
use sha2::{Digest, Sha256};

pub const DIRECTORY: &str = "bot-link-files";
pub const FILE_MAX_BYTES: u64 = 100 * 1024 * 1024;
pub const FILES_MAX: i64 = 20;
const KEEP_MS: f64 = 86_400_000.0;
pub const PLACE_MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// A place's key as its folders start; anything else shares one name.
pub fn tag(peer: &str) -> &str {
    if peer.len() == 8 && peer.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        peer
    } else {
        "other"
    }
}

pub fn folder(peer: &str, id: &str) -> String {
    let digest = Sha256::digest(format!("{peer}\0{id}").as_bytes());
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("{}-{}", tag(peer), &hex[..32])
}

/// `<index>-<name>` with the name cut to its last path part and to word characters, dots and dashes.
pub fn file_name(index: i64, name: &str) -> String {
    let slashed = name.replace('\\', "/");
    let last = slashed
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("");
    let mut clean = String::new();
    let mut pending = false;
    for ch in last.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-') {
            if pending {
                clean.push('_');
                pending = false;
            }
            clean.push(ch);
        } else {
            pending = true;
        }
    }
    if pending {
        clean.push('_');
    }
    let tail: String = {
        let chars: Vec<char> = clean.chars().collect();
        chars[chars.len().saturating_sub(120)..].iter().collect()
    };
    format!("{index}-{}", if tail.is_empty() { "file" } else { &tail })
}

/// Whether a folder of the spool has outlived its keep, or its place's together hold too much.
pub fn goes(age_ms: f64, place_bytes: u64) -> bool {
    age_ms > KEEP_MS || place_bytes > PLACE_MAX_BYTES
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_never_carry_a_path() {
        assert_eq!(file_name(0, "../../etc/passwd"), "0-passwd");
        assert_eq!(file_name(1, "a b\\c d.txt"), "1-c_d.txt");
        assert_eq!(file_name(2, "///"), "2-file");
        assert_eq!(file_name(3, "é.png"), "3-_.png");
        assert_eq!(tag("0a1b2c3d"), "0a1b2c3d");
        assert_eq!(tag("../x"), "other");
        assert_eq!(folder("0a1b2c3d", "x").len(), 8 + 1 + 32);
    }
}
