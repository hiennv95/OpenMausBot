use std::fs;
use std::io::Read;
use std::sync::LazyLock;

use regex::Regex;

use super::js::{is_js_space, json_string, trim, utf16_len, utf16_prefix};
use super::{PromptBot, PromptError, PromptWorkspace, path_text, text};

fn unquote(value: &str) -> String {
    let value = trim(value);
    if value.len() >= 2 {
        if value.starts_with('"') && value.ends_with('"') {
            return serde_json::from_str::<String>(value)
                .unwrap_or_else(|_| {
                    value[1..value.len() - 1]
                        .replace("\\\"", "\"")
                        .replace("\\\\", "\\")
                })
                .trim_matches(is_js_space)
                .to_owned();
        }
        if value.starts_with('\'') && value.ends_with('\'') {
            return trim(&value[1..value.len() - 1].replace("''", "'")).to_owned();
        }
    }
    value.to_owned()
}

fn topic_about(head: &str) -> (String, Vec<String>) {
    const JS_SPACE: &str = r"[[\s\u{FEFF}]--\u{0085}]";
    static LEAD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"^(?:{JS_SPACE}*\r?\n|#{{1,6}}[ \t]+[^\r\n]*\r?\n)*"
        ))
        .unwrap()
    });
    static HEADING: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m)^#{1,6}[ \t]+([^\r\n]+)").unwrap());
    static BLOCK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^---\r?\n([\s\S]*?)\r?\n---(?:\r?\n|$)").unwrap());
    static FIELD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"^(title|description|aliases|tags){JS_SPACE}*:{JS_SPACE}*([^\r\n\u{{2028}}\u{{2029}}]*)$"
        ))
        .unwrap()
    });
    static ITEM: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(&format!(r"^{JS_SPACE}*-{JS_SPACE}+")).unwrap());
    static LINES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\r?\n").unwrap());
    let lead = LEAD.find(head).unwrap().as_str();
    let heading = HEADING
        .captures(lead)
        .map(|c| utf16_prefix(trim(&c[1]), 160));
    let mut title = None;
    let mut description = None;
    let mut aliases = Vec::new();
    if let Some(block) = BLOCK.captures(&head[lead.len()..]) {
        let lines: Vec<_> = LINES.split(&block[1]).collect();
        let mut index = 0;
        while index < lines.len() {
            if let Some(field) = FIELD.captures(lines[index]) {
                let value = trim(&field[2]);
                match &field[1] {
                    "title" | "description" => {
                        let parsed = utf16_prefix(&unquote(value), 160);
                        let target = if &field[1] == "title" {
                            &mut title
                        } else {
                            &mut description
                        };
                        *target = (!parsed.is_empty()).then_some(parsed);
                    }
                    _ => {
                        let mut items = Vec::new();
                        if !value.is_empty() {
                            let value = value
                                .strip_prefix('[')
                                .map_or(value, |value| value.strip_suffix(']').unwrap_or(value));
                            items.extend(value.split(','));
                        } else {
                            while index + 1 < lines.len() && ITEM.is_match(lines[index + 1]) {
                                index += 1;
                                items.push(
                                    ITEM.find(lines[index])
                                        .map(|m| &lines[index][m.end()..])
                                        .unwrap(),
                                );
                            }
                        }
                        for item in items {
                            let item = unquote(item);
                            if !item.is_empty() && !aliases.contains(&item) {
                                aliases.push(utf16_prefix(&item, 40));
                            }
                        }
                    }
                }
            }
            index += 1;
        }
    }
    aliases.truncate(12);
    (
        title
            .or(heading)
            .into_iter()
            .chain(description)
            .collect::<Vec<_>>()
            .join(" — "),
        aliases,
    )
}

fn topic_index(ws: &PromptWorkspace, bot: &PromptBot) -> Result<String, PromptError> {
    static NAME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[\p{L}\p{N}_][\p{L}\p{N}_ .-]{0,199}\.md$").unwrap());
    let dir = ws.workspace_dir(&bot.id);
    let mut topics: Vec<_> = fs::read_dir(dir.join("memory"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            (NAME.is_match(&name) && entry.path().is_file()).then_some((name, entry.path()))
        })
        .collect();
    topics.sort_by(|(a, _), (b, _)| {
        (a == "archive.md")
            .cmp(&(b == "archive.md"))
            .then_with(|| a.to_lowercase().cmp(&b.to_lowercase()))
            .then_with(|| b.cmp(a))
    });
    let mut lines = Vec::new();
    let mut length = 0;
    let mut omitted = 0;
    for (name, path) in topics {
        let mut head = Vec::new();
        if let Ok(file) = fs::File::open(path) {
            let _ = file.take(2048).read_to_end(&mut head);
        }
        let (mut about, aliases) = topic_about(&String::from_utf8_lossy(&head));
        if name == "archive.md" {
            about = "older notes moved out of MEMORY.md, kept for the record".into();
        }
        let mut line = format!("- memory/{name}");
        if !about.is_empty() {
            line.push_str(&format!(" — {about}"));
        }
        if !aliases.is_empty() {
            line.push_str(&format!(" (also: {})", aliases.join(", ")));
        }
        let line = line
            .split(is_js_space)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if lines.len() >= 40 || length + utf16_len(&line) + 1 > 2000 {
            omitted += 1;
            continue;
        }
        length += utf16_len(&line) + 1;
        lines.push(line);
    }
    if omitted > 0 {
        lines.push(format!("- …and {omitted} more in memory/"));
    }
    if lines.is_empty() {
        return Ok(String::new());
    }
    Ok(format!(
        "\n\nYour topic notes (not loaded; paths are relative to {}, not your working folder; when a request touches one of these topics, read that file with your file tools before you answer):\n{}",
        json_string(path_text(&dir)?),
        lines.join("\n")
    ))
}

fn without_expired(raw: &str, today: &str) -> String {
    static DATED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(- (\d{4}-\d{2}-\d{2}) · (?:from [^·\n]* · )?)(.*)$").unwrap()
    });
    static UNTIL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r" · until (\d{4}-\d{2}-\d{2})(?: · |$)").unwrap());
    let lines: Vec<_> = raw.split('\n').collect();
    let mut dropped = vec![false; lines.len()];
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index].trim_end_matches('\r');
        let Some(entry) = DATED.captures(line) else {
            index += 1;
            continue;
        };
        let mut open = line.matches("```").count() % 2 == 1;
        let mut end = index + 1;
        for (next, line) in lines.iter().enumerate().skip(index + 1) {
            let line = line.trim_end_matches('\r');
            if DATED.is_match(line)
                || (!open && !line.starts_with([' ', '\t']) && !line.starts_with("```"))
            {
                break;
            }
            if line.matches("```").count() % 2 == 1 {
                open = !open;
            }
            if !open {
                end = next + 1;
            }
        }
        if !entry[3].starts_with("~~")
            && UNTIL
                .captures(&entry[3])
                .is_some_and(|until| &until[1] < today)
        {
            dropped[index..end].fill(true);
        }
        index = end;
    }
    lines
        .into_iter()
        .zip(dropped)
        .filter_map(|(line, drop)| (!drop).then_some(line))
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn notes(ws: &PromptWorkspace, bot: &PromptBot) -> Result<String, PromptError> {
    let mut out = String::new();
    if let Some(raw) = ws
        .memory_text(&bot.id)
        .filter(|raw| !trim(raw).is_empty() && !text::MEMORY_SEEDS.contains(&raw.as_str()))
    {
        let count = raw.strip_suffix('\n').unwrap_or(&raw).split('\n').count();
        let today = jiff::ZonedDateTime::now().date().to_string();
        let mut shown = without_expired(&raw, &today);
        let over_lines = shown
            .strip_suffix('\n')
            .unwrap_or(&shown)
            .split('\n')
            .count()
            > 200;
        if over_lines {
            shown = shown.split('\n').take(200).collect::<Vec<_>>().join("\n");
        }
        let truncated = over_lines || shown.len() > 24_000;
        if shown.len() > 24_000 {
            shown.truncate(shown.floor_char_boundary(24_000));
            shown = shown.trim_end_matches('\u{FFFD}').to_owned();
        }
        out.push_str(&format!("\n\nYour memory (MEMORY.md):\n{shown}"));
        if truncated {
            out.push_str(&format!(" [MEMORY.md is {count} lines and {} bytes; only the first 200 lines / 24000 bytes are shown above.]", raw.len()));
        }
    }
    out.push_str(&topic_index(ws, bot)?);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topic_headers_match_pinned_node() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../verification/baselines/2026-12-19-memory-headers/headers.json"
        )))
        .unwrap();
        let actual: Vec<_> = fixture["cases"]
            .as_array()
            .unwrap()
            .iter()
            .map(|case| {
                let (about, aliases) = topic_about(case["text"].as_str().unwrap());
                let mut row = case.clone();
                row["about"] = serde_json::json!(about);
                row["aliases"] = serde_json::json!(aliases);
                row
            })
            .collect();
        assert_eq!(serde_json::json!(actual), fixture["cases"]);
    }

    #[test]
    fn expired_entries_hide_their_continuations_but_struck_entries_stay() {
        let raw = "# Memory\n- 2000-01-01 · from owner · expired · until 2000-01-02\n  continuation\n```\nquoted\n```\n- 2000-01-01 · ~~struck · until 2000-01-02~~\n";
        assert_eq!(
            without_expired(raw, "2026-12-19"),
            "# Memory\n- 2000-01-01 · ~~struck · until 2000-01-02~~\n"
        );
        assert_eq!(without_expired(raw, "2000-01-02"), raw);
    }

    #[test]
    fn node_memory_notes_include_core_and_topic_metadata() {
        let data = tempfile::tempdir().unwrap();
        let ws = PromptWorkspace {
            data_dir: data.path().into(),
            ..Default::default()
        };
        let bot = PromptBot {
            id: "fixture".into(),
            memory_enabled: true,
            ..Default::default()
        };
        let dir = ws.workspace_dir(&bot.id);
        fs::create_dir_all(dir.join("memory/logs")).unwrap();
        fs::write(dir.join("MEMORY.md"), "# Memory\nThe owner likes figs.\n").unwrap();
        fs::write(dir.join("memory/trip.md"), "---\ntitle: Travel\ndescription: Upcoming trips\naliases: [holiday, vacation]\n---\nPrivate body.\n").unwrap();
        let expected = format!(
            "\n\nYour memory (MEMORY.md):\n# Memory\nThe owner likes figs.\n\n\nYour topic notes (not loaded; paths are relative to {}, not your working folder; when a request touches one of these topics, read that file with your file tools before you answer):\n- memory/trip.md — Travel — Upcoming trips (also: holiday, vacation)",
            json_string(dir.to_str().unwrap())
        );
        assert_eq!(notes(&ws, &bot).unwrap(), expected);
    }
}
