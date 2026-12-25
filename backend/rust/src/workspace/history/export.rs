use super::{Reads, error, known_thread};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use omb_backend::registry::{Part, read_leased_part};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
pub(super) struct ExportQuery {
    format: Option<String>,
}

fn owner_title(rosters: [(&Value, bool); 2], thread: &str) -> Option<(String, Option<String>)> {
    for (roster, is_bot) in rosters {
        for owner in roster.as_array()? {
            let task = owner["tasks"]
                .as_array()
                .and_then(|tasks| tasks.iter().find(|task| task["threadId"] == thread));
            if owner["threadId"] != thread && task.is_none() {
                continue;
            }
            let name = owner["name"].as_str().unwrap_or_default();
            let title = task
                .and_then(|task| task["title"].as_str())
                .filter(|title| !title.is_empty())
                .unwrap_or(name);
            return Some((title.to_owned(), is_bot.then(|| name.to_owned())));
        }
    }
    None
}

fn file_stem(title: &str) -> String {
    let kept: String = title
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ' '))
        .collect();
    let stem = kept.trim_matches(|c: char| c.is_whitespace());
    let stem = if stem.is_empty() {
        "conversation"
    } else {
        stem
    };
    stem.chars().take(60).collect()
}

enum Block {
    Other,
    Paragraph,
    Indented,
    Fence { run: String, open: bool },
}

fn fence_open(rest: &str) -> Option<String> {
    let mark = rest.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let run: String = rest.chars().take_while(|&c| c == mark).collect();
    if run.len() < 3 || (mark == '`' && rest[run.len()..].contains('`')) {
        return None;
    }
    Some(run)
}

fn closes(line: &str, run: &str) -> bool {
    let indent = line.len() - line.trim_start_matches(' ').len();
    let rest = &line[indent..];
    let mark = run.chars().next().expect("fence mark");
    let own: String = rest.chars().take_while(|&c| c == mark).collect();
    indent <= 3 && own.len() >= run.len() && rest[own.len()..].trim_matches([' ', '\t']).is_empty()
}

fn thematic_break(rest: &str) -> bool {
    let marks: Vec<char> = rest.chars().filter(|c| !matches!(c, ' ' | '\t')).collect();
    marks.len() >= 3 && matches!(marks[0], '-' | '*' | '_') && marks.iter().all(|&c| c == marks[0])
}

fn heading(rest: &str) -> bool {
    let marks = rest.chars().take_while(|&c| c == '#').count();
    (1..=6).contains(&marks)
        && rest[marks..]
            .chars()
            .next()
            .is_none_or(|c| c == ' ' || c == '\t')
}

fn list_item(rest: &str) -> bool {
    let bullet = rest.starts_with(['-', '+', '*'])
        && rest[1..]
            .chars()
            .next()
            .is_none_or(|c| c == ' ' || c == '\t');
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let ordered = (1..=9).contains(&digits)
        && rest[digits..].starts_with(['.', ')'])
        && rest[digits + 1..]
            .chars()
            .next()
            .is_none_or(|c| c == ' ' || c == '\t');
    bullet || ordered
}

/// Pinned Node's `closeUnfinishedCodeFence` (shared/markdown-code-fence.ts): a reply whose last block is a fenced code
/// block left open gets its fence closed. Node finds that block with its Markdown parser; this reads the block structure
/// of text without block quotes, lists, HTML blocks or tabs before a line's words, and answers `None` for any other.
fn close_unfinished_fence(text: &str) -> Option<String> {
    let has_fence = text.split(['\n', '\r']).any(|line| {
        let rest = line.trim_start_matches(' ');
        line.len() - rest.len() <= 3 && (rest.starts_with("```") || rest.starts_with("~~~"))
    });
    if !has_fence {
        return Some(text.to_owned());
    }
    if text.contains(['\u{2028}', '\u{2029}', '\0']) {
        return None;
    }
    let mut last = Block::Other;
    for line in text.split("\r\n").flat_map(|part| part.split(['\r', '\n'])) {
        if let Block::Fence { run, open: true } = &last {
            if closes(line, run) {
                last = Block::Fence {
                    run: run.clone(),
                    open: false,
                };
            }
            continue;
        }
        let rest = line.trim_start_matches(' ');
        let indent = line.len() - rest.len();
        if rest.trim_matches([' ', '\t']).is_empty() {
            if matches!(last, Block::Paragraph) {
                last = Block::Other;
            }
            continue;
        }
        if rest.starts_with('\t') {
            return None;
        }
        if indent >= 4 {
            if !matches!(last, Block::Paragraph) {
                last = Block::Indented;
            }
            continue;
        }
        if let Some(run) = fence_open(rest) {
            last = Block::Fence { run, open: true };
        } else if thematic_break(rest) || heading(rest) {
            last = Block::Other;
        } else if rest.starts_with(['>', '<']) || list_item(rest) {
            return None;
        } else {
            last = Block::Paragraph;
        }
    }
    Some(match last {
        Block::Fence { run, open: true } => {
            let joint = if text.ends_with(['\r', '\n']) {
                ""
            } else {
                "\n"
            };
            format!("{text}{joint}{run}")
        }
        _ => text.to_owned(),
    })
}

/// None when a line needs Node's Markdown parser, which this port does not have.
fn markdown(
    title: &str,
    bot_name: Option<&str>,
    person: &str,
    messages: &[Value],
) -> Option<String> {
    let mut lines = vec![format!("# {title}"), String::new()];
    for message in messages {
        let text = message["text"].as_str().unwrap_or_default();
        let who = if message["role"] == "user" {
            let sent_by = message["sender"]["name"].as_str().unwrap_or(person);
            if message["via"] == "api" {
                format!("{sent_by} (via the local API)")
            } else {
                sent_by.to_owned()
            }
        } else {
            message["from"]["name"]
                .as_str()
                .or(bot_name)
                .unwrap_or("Bot")
                .to_owned()
        };
        match message["kind"].as_str() {
            Some("text" | "widget" | "app") if !text.is_empty() => {
                lines.extend([
                    format!("**{who}:**"),
                    String::new(),
                    close_unfinished_fence(text)?,
                    String::new(),
                ]);
            }
            Some("activity") if message["tool"].is_object() => {
                let name = message["tool"]["name"].as_str().unwrap_or_default();
                lines.extend([format!("> {name}"), String::new()]);
            }
            Some("screen") => lines.extend(["> [screen capture]".to_owned(), String::new()]),
            Some("options") if message["card"].is_object() => {
                let card = &message["card"];
                let answered = card["answered"]
                    .as_str()
                    .filter(|answer| !answer.is_empty())
                    .map(|answer| format!(" — answered: {answer}"))
                    .unwrap_or_default();
                lines.extend([
                    format!("> {}{answered}", card["title"].as_str().unwrap_or_default()),
                    String::new(),
                ]);
            }
            _ => {}
        }
    }
    Some(lines.join("\n"))
}

pub(super) async fn get(
    State(reads): State<Reads>,
    Path(thread): Path<String>,
    headers: HeaderMap,
    Query(query): Query<ExportQuery>,
    companion: Option<axum::Extension<crate::workspace::CompanionRead>>,
) -> Response {
    let peer = match crate::workspace::workspace_reader(&reads.app, &headers, companion) {
        Ok(peer) => peer,
        Err(refusal) => return *refusal,
    };
    let visible = {
        let state = reads.app.workspace.state.lock().expect("workspace lock");
        peer.visibility(&state.snapshot).thread(&thread)
    };
    if !visible || !known_thread(&reads, &thread) {
        return error(StatusCode::NOT_FOUND, "no such conversation");
    }
    let format = query.format.unwrap_or_else(|| "markdown".to_owned());
    if format != "markdown" && format != "json" {
        return error(StatusCode::BAD_REQUEST, "format must be markdown or json");
    }
    let Some(permit) = reads.slots.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let held = reads.lease.clone().lock_owned().await;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let rosters = [Part::Bots, Part::Rooms].map(|part| read_leased_part(&held, part));
        let [Ok(bots), Ok(rooms)] = &rosters else {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "couldn't read that conversation",
            );
        };
        let Some((title, bot_name)) = owner_title([(bots, true), (rooms, false)], &thread) else {
            return error(StatusCode::NOT_FOUND, "no such conversation");
        };
        let messages = match reads.history.full(&thread) {
            Ok(page) => page.active_branch(),
            Err(e) if e.kind() == std::io::ErrorKind::Unsupported => {
                return StatusCode::NOT_IMPLEMENTED.into_response();
            }
            Err(_) => {
                return error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "couldn't read that conversation",
                );
            }
        };
        let stem = file_stem(&title);
        let (kind, extension, body) = if format == "json" {
            let slim: Vec<Value> = messages
                .into_iter()
                .map(|mut message| {
                    if let Some(row) = message.as_object_mut() {
                        row.remove("png");
                        row.remove("mime");
                    }
                    message
                })
                .collect();
            let document = json!({ "name": title, "threadId": thread, "messages": slim });
            (
                "application/json",
                "json",
                serde_json::to_string_pretty(&document).unwrap_or_default(),
            )
        } else {
            let Ok(person) = reads.history.person() else {
                return StatusCode::NOT_IMPLEMENTED.into_response();
            };
            let Some(text) = markdown(&title, bot_name.as_deref(), &person, &messages) else {
                return StatusCode::NOT_IMPLEMENTED.into_response();
            };
            ("text/markdown; charset=utf-8", "md", text)
        };
        let mut response = (StatusCode::OK, body).into_response();
        response
            .headers_mut()
            .insert(header::CONTENT_TYPE, kind.parse().expect("static type"));
        if let Ok(value) = format!("attachment; filename=\"{stem}.{extension}\"").parse() {
            response
                .headers_mut()
                .insert(header::CONTENT_DISPOSITION, value);
        }
        peer.response(response)
    })
    .await
    .unwrap_or_else(|_| {
        error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "couldn't read that conversation",
        )
    })
}
