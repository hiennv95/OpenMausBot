use omb_backend::template_privacy::redact_credentials;
use serde_json::{Value, json};
use std::{
    fs::{self, DirBuilder, OpenOptions},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::Path,
    sync::LazyLock,
};

static REDACTION_MARKER: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"«redacted [0-9]+ chars»").expect("redaction marker"));

pub(super) fn record(
    directory: &Path,
    bot: &str,
    before: &Value,
    after: &Value,
    soul_changed: bool,
) {
    let folder = directory.join("bots").join(bot);
    if soul_changed && mirror(&folder, after["soul"].as_str().unwrap_or("")).is_err() {
        eprintln!("could not write bot soul mirror");
    }
    if folder.is_dir() && history(&folder, before, after).is_err() {
        eprintln!("could not write bot profile history");
    }
}

pub(in crate::workspace) fn mirror(folder: &Path, soul: &str) -> io::Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)?;
    let mut file = tempfile::NamedTempFile::new_in(folder)?;
    file.write_all(soul.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(folder.join("SOUL.md"))?;
    fs::File::open(folder)?.sync_all()
}

fn text<'a>(bot: &'a Value, field: &str) -> &'a str {
    match bot.get(field) {
        Some(Value::String(text)) => text,
        Some(Value::Bool(true)) => "on",
        Some(Value::Bool(false)) => "off",
        _ if field == "notifications" => "on",
        _ if field == "speakReplies" => "off",
        _ => "",
    }
}

fn one_line(text: &str) -> String {
    let mut used = 0;
    text.split(|ch: char| (ch.is_whitespace() && ch != '\u{85}') || ch == '\u{feff}')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take_while(|ch| {
            used += ch.len_utf16();
            used <= 200
        })
        .collect()
}

fn history(folder: &Path, before: &Value, after: &Value) -> io::Result<()> {
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let mut rows = Vec::new();
    for field in [
        "name",
        "title",
        "description",
        "soul",
        "cwd",
        "notifications",
        "speakReplies",
    ] {
        let (before, after) = (text(before, field), text(after, field));
        if before == after {
            continue;
        }
        let (before, after, summary) = if field == "soul" {
            (
                before.to_owned(),
                after.to_owned(),
                format!("soul: {} → {} bytes", before.len(), after.len()),
            )
        } else {
            let (before, after) = (one_line(before), one_line(after));
            let summary = format!("{field}: {} → {}", json!(before), json!(after));
            (before, after, summary)
        };
        let redacted_before = redact_credentials(&before, &[]);
        let can_restore =
            field == "soul" && before == redacted_before && !REDACTION_MARKER.is_match(&before);
        let mut row = json!({"id": uuid::Uuid::new_v4().to_string(), "at": at, "actor": "user", "via": "api", "field": field, "summary": redact_credentials(&summary, &[]), "before": redacted_before, "after": redact_credentials(&after, &[]), "canRestore": can_restore});
        if field == "soul" && !can_restore {
            row["restoreUnavailableReason"] = json!(
                "This version is missing exact text or contains redacted sensitive text and cannot be restored."
            );
        }
        rows.push(serde_json::to_string(&row)?);
    }
    if !rows.is_empty() {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(folder.join("history.ndjson"))?;
        writeln!(file, "{}", rows.join("\n"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_history_uses_ecmascript_whitespace() {
        assert_eq!(
            one_line("First\u{feff}second\u{85}last"),
            "First second\u{85}last"
        );
        assert_eq!(one_line("\u{feff}  a\r\n\t b \u{feff}"), "a b");
        assert_eq!(one_line("\u{85}a\u{85}"), "\u{85}a\u{85}");
    }

    #[test]
    fn literal_redaction_words_do_not_disable_exact_soul_restore() -> io::Result<()> {
        let folder = tempfile::tempdir()?;
        let before = json!({"soul": "Keep «redacted note» as literal documentation."});
        let after = json!({"soul": "Updated"});
        history(folder.path(), &before, &after)?;
        let row: Value =
            serde_json::from_str(fs::read_to_string(folder.path().join("history.ndjson"))?.trim())?;
        assert_eq!(row["before"], before["soul"]);
        assert_eq!(row["canRestore"], true);
        assert!(row.get("restoreUnavailableReason").is_none());
        Ok(())
    }
}
