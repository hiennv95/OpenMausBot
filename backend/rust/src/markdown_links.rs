//! What pinned Node reads out of a message's Markdown with `mdast-util-from-markdown` (CommonMark, no GFM): link and
//! image targets with its two extensions (`shared/markdown-windows-paths.ts`,
//! `packages/phone-protocol/src/markdown-plain-paths.ts`), standalone attachment tags and an unfinished code fence.
//!
//! Every reader answers `None` for text [`affordable`] refuses or when the parser fails, and callers refuse then: a
//! file that Node would grant may be refused here, never the other way round.

mod plain_paths;
mod windows_paths;

use markdown::mdast::Node;
use markdown::{ParseOptions, to_mdast};
use std::collections::HashMap;

/// Larger text is not parsed: callers refuse the link or keep the text as it is.
pub const MAX_TEXT_BYTES: usize = 64 * 1024;
/// markdown-rs 1.0.0 takes time quadratic in the bytes of one run of non-blank lines, so the sum of their squares is
/// bounded: one run of 16 KiB, or many shorter ones.
pub const MAX_BLOCK_COST: u64 = 1 << 28;
/// markdown-rs 1.0.0 takes time growing faster than linearly in the nesting a line opens; this bounds the container
/// characters before its text.
pub const MAX_LINE_PREFIX: usize = 256;
/// markdown-rs 1.0.0 spends time on every container a line opens; this bounds the markers before text in all lines.
pub const MAX_CONTAINER_MARKERS: usize = 8_192;
const PARSE_STACK_BYTES: usize = 64 * 1024 * 1024;

struct Tree(Option<Node>);

impl Drop for Tree {
    fn drop(&mut self) {
        let mut pending: Vec<Node> = self.0.take().into_iter().collect();
        while let Some(mut node) = pending.pop() {
            if let Some(children) = node.children_mut() {
                pending.append(children);
            }
        }
    }
}

/// Whether `text` is small enough to parse within a fraction of a second, judged on its lines alone.
pub fn affordable(text: &str) -> bool {
    if text.len() > MAX_TEXT_BYTES {
        return false;
    }
    let mut cost: u64 = 0;
    let mut run: u64 = 0;
    let mut markers: usize = 0;
    let mut rest = text;
    loop {
        let end = rest.find(['\n', '\r']).unwrap_or(rest.len());
        let line = &rest[..end];
        let prefix = line
            .bytes()
            .take_while(|byte| {
                matches!(
                    byte,
                    b' ' | b'\t' | b'>' | b'-' | b'*' | b'+' | b'.' | b')' | b'0'..=b'9'
                )
            })
            .count();
        markers += line.as_bytes()[..prefix]
            .iter()
            .filter(|byte| !matches!(byte, b' ' | b'\t'))
            .count();
        if prefix > MAX_LINE_PREFIX || markers > MAX_CONTAINER_MARKERS {
            return false;
        }
        if line.bytes().all(|byte| byte == b' ' || byte == b'\t') {
            cost += run * run;
            run = 0;
        } else {
            run += line.len() as u64 + 1;
        }
        if end == rest.len() {
            break;
        }
        let ending = if rest[end..].starts_with("\r\n") {
            2
        } else {
            1
        };
        rest = &rest[end + ending..];
    }
    cost += run * run;
    cost <= MAX_BLOCK_COST
}

fn with_tree<T: Send>(text: &str, read: impl FnOnce(&Node) -> T + Send) -> Option<T> {
    if !affordable(text) {
        return None;
    }
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("markdown".into())
            .stack_size(PARSE_STACK_BYTES)
            .spawn_scoped(scope, || {
                let tree = Tree(Some(to_mdast(text, &ParseOptions::default()).ok()?));
                tree.0.as_ref().map(read)
            })
            .ok()?
            .join()
            .ok()?
    })
}

/// Node's `walkMarkdown`: every node, parents before children, in document order.
fn walk<'a>(root: &'a Node, mut visit: impl FnMut(&'a Node)) {
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        visit(node);
        if let Some(children) = node.children() {
            pending.extend(children.iter().rev());
        }
    }
}

fn start(node: &Node) -> Option<usize> {
    node.position().map(|position| position.start.offset)
}

/// Targets of `renderedMarkdownTargets` (server/message-file.ts): links, images and the definitions their references
/// use, with plain file paths as links when `plain_paths`. Order is not kept; callers compare each target.
pub fn rendered_targets(text: &str, plain_paths: bool) -> Option<Vec<String>> {
    with_tree(text, |root| {
        let mut definitions: HashMap<&str, String> = HashMap::new();
        let mut links: Vec<String> = Vec::new();
        let mut references: Vec<&str> = Vec::new();
        walk(root, |node| match node {
            Node::Definition(definition) if !definition.identifier.is_empty() => {
                if let Some(url) =
                    windows_paths::destination(text, node).filter(|url| !url.is_empty())
                {
                    definitions
                        .entry(definition.identifier.as_str())
                        .or_insert(url);
                }
            }
            Node::Link(_) | Node::Image(_) => {
                if let Some(url) =
                    windows_paths::destination(text, node).filter(|url| !url.is_empty())
                {
                    links.push(url);
                }
            }
            Node::LinkReference(reference) if !reference.identifier.is_empty() => {
                references.push(reference.identifier.as_str());
            }
            Node::ImageReference(reference) if !reference.identifier.is_empty() => {
                references.push(reference.identifier.as_str());
            }
            _ => {}
        });
        if plain_paths {
            links.extend(plain_paths::targets(root, text));
        }
        for identifier in references {
            if let Some(target) = definitions.get(identifier) {
                links.push(target.clone());
            }
        }
        links
    })
}

/// `messageImageTargetAt`: the target of the image that starts at `utf16_offset`, the offset a JavaScript client counts.
pub fn image_target_at(text: &str, utf16_offset: u64) -> Option<String> {
    let byte = byte_offset(text, utf16_offset)?;
    with_tree(text, |root| {
        let mut definitions: HashMap<&str, Option<String>> = HashMap::new();
        let mut direct: Option<Option<String>> = None;
        let mut reference: Option<&str> = None;
        walk(root, |node| {
            if let Node::Definition(definition) = node {
                if !definition.identifier.is_empty() && !definition.url.is_empty() {
                    definitions
                        .entry(definition.identifier.as_str())
                        .or_insert_with(|| windows_paths::destination(text, node));
                }
                return;
            }
            if start(node) != Some(byte) {
                return;
            }
            match node {
                Node::Image(image) if !image.url.is_empty() => {
                    direct = Some(windows_paths::destination(text, node));
                }
                Node::ImageReference(image) if !image.identifier.is_empty() => {
                    reference = Some(image.identifier.as_str());
                }
                _ => {}
            }
        });
        match direct {
            Some(url) => url,
            None => reference
                .and_then(|identifier| definitions.get(identifier).cloned())
                .flatten(),
        }
    })
    .flatten()
}

fn byte_offset(text: &str, utf16_offset: u64) -> Option<usize> {
    let mut units = 0u64;
    for (byte, character) in text.char_indices() {
        if units == utf16_offset {
            return Some(byte);
        }
        if units > utf16_offset {
            return None;
        }
        units += character.len_utf16() as u64;
    }
    (units == utf16_offset).then_some(text.len())
}

/// The raw `value` of every HTML node that stands alone on its lines (only spaces around it), in document order: what
/// `messageAttachmentName` tests against its transport tag.
pub fn standalone_html(text: &str) -> Option<Vec<String>> {
    with_tree(text, |root| {
        let mut found = Vec::new();
        walk(root, |node| {
            let Node::Html(html) = node else { return };
            let Some(position) = html.position.as_ref() else {
                return;
            };
            let (start, end) = (position.start.offset, position.end.offset);
            let (Some(before), Some(after)) = (text.get(..start), text.get(end..)) else {
                return;
            };
            let line_start = before.rfind('\n').map_or(0, |at| at + 1);
            let line_end = after.find('\n').unwrap_or(after.len());
            if js_trim(&before[line_start..]).is_empty() && js_trim(&after[..line_end]).is_empty() {
                found.push(html.value.clone());
            }
        });
        found
    })
}

/// `closeUnfinishedCodeFence` (shared/markdown-code-fence.ts): closes the fence of a reply whose last block is a fenced
/// code block left open. `None` when the text is too large to parse.
pub fn close_unfinished_code_fence(text: &str) -> Option<String> {
    if !text
        .split(['\n', '\r', '\u{2028}', '\u{2029}'])
        .any(|line| fence_run(line, false).is_some())
    {
        return Some(text.to_owned());
    }
    let last = with_tree(text, |root| {
        match root.children().and_then(|all| all.last()) {
            Some(Node::Code(code)) => code
                .position
                .as_ref()
                .map(|position| (position.start.offset, position.end.offset)),
            _ => None,
        }
    })?;
    let Some((start, end)) = last else {
        return Some(text.to_owned());
    };
    let Some(block) = text.get(start..end) else {
        return Some(text.to_owned());
    };
    let lines: Vec<&str> = split_lines(block);
    let Some(fence) = lines.first().and_then(|line| fence_run(line, false)) else {
        return Some(text.to_owned());
    };
    let closing = lines.last().and_then(|line| fence_run(line, true));
    if lines.len() > 1 && closing.is_some_and(|closing| closing.starts_with(fence)) {
        return Some(text.to_owned());
    }
    let joint = if text.ends_with(['\r', '\n']) {
        ""
    } else {
        "\n"
    };
    Some(format!("{text}{joint}{fence}"))
}

/// `^ {0,3}(`{3,}|~{3,})` when `closing` is false, `^ {0,3}(`+|~+)[\t ]*$` when it is true: the run of marks.
fn fence_run(line: &str, closing: bool) -> Option<&str> {
    let rest = line.trim_start_matches(' ');
    if line.len() - rest.len() > 3 {
        return None;
    }
    let mark = rest.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let run = &rest[..rest.len() - rest.trim_start_matches(mark).len()];
    if closing {
        rest[run.len()..]
            .chars()
            .all(|c| c == ' ' || c == '\t')
            .then_some(run)
    } else {
        (run.len() >= 3).then_some(run)
    }
}

/// `split(/\r\n?|\n/)`.
fn split_lines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find(['\r', '\n']) {
        lines.push(&rest[..at]);
        let skip = if rest[at..].starts_with("\r\n") { 2 } else { 1 };
        rest = &rest[at + skip..];
    }
    lines.push(rest);
    lines
}

/// JavaScript's `\s` and `String.prototype.trim` set.
pub(crate) fn js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

pub(crate) fn js_trim(text: &str) -> &str {
    text.trim_matches(js_space)
}

#[cfg(test)]
mod tests;
