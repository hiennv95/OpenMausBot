//! The pictures a message carries (`turn-images.ts` `extractTurnImages`): standalone `<attached-image>` tags that name a
//! file of the attachment store become native image input; any other tag stays words.
use omb_backend::{
    engine::prompt::{Role, TranscriptLine},
    harness_mcp::files::escape_attribute,
};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Component, Path, PathBuf},
    sync::OnceLock,
};

const MAX_COUNT: usize = 10;
const IMAGE_MAX_BYTES: u64 = 10 * 1024 * 1024;
const MAX_BYTES: u64 = 4 * IMAGE_MAX_BYTES;
/// Node's `REPLAYED_IMAGE_NOTE`: without it the model reads an old picture as part of the latest message.
const REPLAYED: &str = "[An image was attached to this earlier message. It is attached again to this turn only so you can still see it; it is not new and was not sent with the latest message.]";

pub(in crate::workspace) struct Extracted {
    pub text: String,
    pub images: Vec<Value>,
}

fn tag_pattern() -> &'static Regex {
    static TAG: OnceLock<Regex> = OnceLock::new();
    TAG.get_or_init(|| {
        Regex::new(
            r#"^<attached-image[\t ]+path="([^"\r\n]*)"(?:[\t ]+name="[^"\r\n]*")?[\t ]*/>$"#,
        )
        .expect("attachment tag")
    })
}

fn owned_name() -> &'static Regex {
    static NAME: OnceLock<Regex> = OnceLock::new();
    NAME.get_or_init(|| {
        Regex::new(r"^[0-9a-f]{8}-[0-9a-f]{4}-[1-8][0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}\.(png|jpg|gif|webp)$")
            .expect("attachment name")
    })
}

/// `decodeAttachmentAttribute`: one pass, so a double-encoded value stays encoded.
fn decode(value: &str) -> String {
    static ENTITY: OnceLock<Regex> = OnceLock::new();
    let entity =
        ENTITY.get_or_init(|| Regex::new(r"&(quot|lt|gt|amp);|&#(9|10|13);").expect("entity"));
    entity
        .replace_all(value, |found: &regex::Captures<'_>| {
            match (
                found.get(1).map(|m| m.as_str()),
                found.get(2).map(|m| m.as_str()),
            ) {
                (Some("quot"), _) => "\"",
                (Some("lt"), _) => "<",
                (Some("gt"), _) => ">",
                (Some("amp"), _) => "&",
                (_, Some("9")) => "\t",
                (_, Some("10")) => "\n",
                _ => "\r",
            }
            .to_owned()
        })
        .into_owned()
}

fn normalized(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    Some(out)
}

/// `ownedImage`: a file the store made, still there, not a link, within one picture's size.
fn owned(path: &str, store: &Path) -> Option<(String, &'static str, u64)> {
    if path.is_empty() || path.contains('\0') {
        return None;
    }
    let name = path.rsplit(['/', '\\']).next().unwrap_or_default();
    if !owned_name().is_match(name) {
        return None;
    }
    let expected = normalized(store)?.join(name);
    if normalized(Path::new(path))? != expected {
        return None;
    }
    let entry = fs::symlink_metadata(&expected).ok()?;
    if !entry.is_file() || entry.len() == 0 || entry.len() > IMAGE_MAX_BYTES {
        return None;
    }
    let real = fs::canonicalize(&expected).ok()?;
    if real.parent()? != fs::canonicalize(store).ok()? {
        return None;
    }
    if fs::metadata(&real).ok()?.len() != entry.len() {
        return None;
    }
    let mime = match name.rsplit('.').next()? {
        "png" => "image/png",
        "jpg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => return None,
    };
    Some((expected.to_str()?.to_owned(), mime, entry.len()))
}

/// Byte ranges of the standalone tags: a tag alone on its line that starts a block ends it at the next blank line, one that
/// follows words in the same paragraph is inline; code fences hold none.
fn tags(text: &str) -> Vec<(usize, usize, String)> {
    let mut lines = Vec::new();
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        lines.push((start, line));
        start += line.len();
    }
    let blank = |line: &str| line.trim().is_empty();
    let mut found = Vec::new();
    let mut fence: Option<char> = None;
    let mut at = 0;
    while at < lines.len() {
        let (_, line) = lines[at];
        let trimmed = line.trim_start_matches(' ');
        let indent = line.len() - trimmed.len();
        if let Some(mark) = fence {
            if indent <= 3 && trimmed.starts_with(&mark.to_string().repeat(3)) {
                fence = None;
            }
            at += 1;
            continue;
        }
        if indent <= 3 && (trimmed.starts_with("```") || trimmed.starts_with("~~~")) {
            fence = trimmed.chars().next();
            at += 1;
            continue;
        }
        if blank(line) {
            at += 1;
            continue;
        }
        let mut end = at;
        while end + 1 < lines.len() && !blank(lines[end + 1].1) {
            end += 1;
        }
        let tag_line = |line: &str| {
            let body = line.trim_end_matches(['\r', '\n']);
            let inner = body.trim_start_matches(' ');
            (body.len() - inner.len() <= 3)
                .then(|| tag_pattern().captures(inner.trim_end()))
                .flatten()
                .map(|found| {
                    (
                        body.len() - inner.len(),
                        inner.trim_end().len(),
                        decode(&found[1]),
                    )
                })
        };
        if tag_line(lines[at].1).is_some() {
            if end == at
                && let Some((lead, length, path)) = tag_line(lines[at].1)
            {
                found.push((lines[at].0 + lead, lines[at].0 + lead + length, path));
            }
        } else {
            for (line_start, line) in &lines[at + 1..=end] {
                if let Some((lead, length, path)) = tag_line(line) {
                    found.push((line_start + lead, line_start + lead + length, path));
                }
            }
        }
        at = end + 1;
    }
    found
}

/// `extractReplayImages`: the pictures of earlier messages, newest first, within what the turn's own leave. Rewrites the
/// lines whose pictures ride on the turn.
pub(in crate::workspace) fn replay(
    history: &mut [TranscriptLine],
    current: &[Value],
    store: &Path,
) -> Vec<Value> {
    let size = |image: &Value| {
        image["path"]
            .as_str()
            .and_then(|path| fs::metadata(path).ok())
            .map_or(0, |meta| meta.len())
    };
    let mut count = MAX_COUNT.saturating_sub(current.len());
    let mut bytes = MAX_BYTES.saturating_sub(current.iter().map(size).sum());
    let mut images = Vec::new();
    for line in history.iter_mut().rev() {
        if count == 0 {
            break;
        }
        if !matches!(line.role, Role::User) {
            continue;
        }
        let Ok(found) = rewrite(&line.text, store, Some(REPLAYED)) else {
            break;
        };
        if found.images.is_empty() {
            continue;
        }
        let total: u64 = found.images.iter().map(size).sum();
        if found.images.len() > count || total > bytes {
            break;
        }
        count -= found.images.len();
        bytes -= total;
        line.text = found.text;
        images.splice(..0, found.images);
    }
    images
}

/// `Err` carries Node's 413 words.
pub(in crate::workspace) fn extract(text: &str, store: &Path) -> Result<Extracted, String> {
    rewrite(text, store, None)
}

fn rewrite(text: &str, store: &Path, note: Option<&str>) -> Result<Extracted, String> {
    if !text.contains("<attached-image") {
        return Ok(Extracted {
            text: text.to_owned(),
            images: Vec::new(),
        });
    }
    let admitted: Vec<_> = tags(text)
        .into_iter()
        .filter_map(|(start, end, path)| Some((start, end, owned(&path, store)?)))
        .collect();
    if admitted.len() > MAX_COUNT {
        return Err(format!("Send no more than {MAX_COUNT} images at a time"));
    }
    if admitted
        .iter()
        .map(|(_, _, (_, _, bytes))| bytes)
        .sum::<u64>()
        > MAX_BYTES
    {
        return Err(format!(
            "Attached images exceed {} MB total",
            MAX_BYTES / (1024 * 1024)
        ));
    }
    let mut out = text.to_owned();
    for (start, end, (path, _, _)) in admitted.iter().rev() {
        let tag = &text[*start..*end];
        let rewritten = tag_pattern()
            .captures(tag)
            .map(|found| {
                let path_end = found.get(1).map_or(0, |path| path.end());
                format!(
                    "<attached-file path=\"{}\"{}",
                    escape_attribute(path),
                    &tag[path_end + 1..]
                )
            })
            .unwrap_or_else(|| tag.to_owned());
        let rewritten = match note {
            Some(note) => format!("{note}\n\n{rewritten}"),
            None => rewritten,
        };
        out.replace_range(*start..*end, &rewritten);
    }
    Ok(Extracted {
        text: out,
        images: admitted
            .into_iter()
            .map(|(_, _, (path, mime, _))| json!({"path": path, "mime": mime}))
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_standalone_tags_outside_code_count() {
        let tag = r#"<attached-image path="/a/x.png" name="x.png" />"#;
        assert_eq!(tags(&format!("Look\n\n{tag}\n")).len(), 1);
        assert_eq!(tags(&format!("Look\n{tag}\nmore")).len(), 1);
        assert_eq!(tags(&format!("Look\n\n{tag}\nmore")).len(), 0);
        assert_eq!(tags(&format!("```\n{tag}\n```\n")).len(), 0);
        assert_eq!(tags(&format!("words {tag}")).len(), 0);
        assert_eq!(tags(&format!("    {tag}")).len(), 0);
    }

    #[test]
    fn earlier_pictures_come_back_newest_first_within_what_the_turn_leaves() {
        let store = tempfile::tempdir().unwrap();
        let line = |index: u8| {
            let name = format!("00000000-0000-4000-8000-0000000000{index:02}.png");
            let path = store.path().join(name);
            fs::write(&path, "png").unwrap();
            TranscriptLine {
                role: Role::User,
                text: format!("Look\n\n<attached-image path=\"{}\" />", path.display()),
            }
        };
        let mut history: Vec<_> = (0..3).map(line).collect();
        let current = vec![json!({"path": "/gone"}); MAX_COUNT - 2];
        let images = replay(&mut history, &current, store.path());
        assert_eq!(images.len(), 2);
        assert!(images[1]["path"].as_str().unwrap().ends_with("02.png"));
        assert!(history[0].text.contains("<attached-image"));
        assert!(history[2].text.contains(REPLAYED) && history[2].text.contains("<attached-file"));
    }

    #[test]
    fn a_tag_naming_no_stored_file_stays_words() {
        let text = "Look\n\n<attached-image path=\"/elsewhere/x.png\" />";
        let out = extract(text, Path::new("/store")).unwrap();
        assert_eq!(out.text, text);
        assert!(out.images.is_empty());
    }
}
