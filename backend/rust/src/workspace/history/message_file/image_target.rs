/// Why the destination of a rendered image cannot be read here: the text is not plain enough to promise
/// the answer a full CommonMark parse would give.
pub struct Unsure;

/// An attachment tag on a line that continues a paragraph is inline HTML; anywhere else it opens an HTML block.
fn is_tag(line: &str) -> bool {
    let line = line.trim_end_matches(['\r', '\n']);
    line.starts_with("<attached-file ") && line.ends_with("/>") && line.matches('<').count() == 1
}

/// `messageImageTargetAt` of pinned Node for text without code, other HTML, escapes, entities, titles or
/// definitions. `Ok(None)` means no image starts at that UTF-16 offset.
pub fn image_target(text: &str, offset: u64) -> Result<Option<String>, Unsure> {
    let mut at = None;
    let mut units = 0u64;
    for (index, ch) in text.char_indices() {
        if units == offset {
            at = Some(index);
            break;
        }
        units += ch.len_utf16() as u64;
    }
    let Some(at) = at else {
        return Ok(None);
    };
    if !text[at..].starts_with('!') {
        return Ok(None);
    }
    let (mut plain, mut before) = (String::new(), String::new());
    let mut start = 0;
    let mut previous: Option<&str> = None;
    for line in text.split_inclusive('\n') {
        let end = start + line.len();
        if is_tag(line) {
            let inline = previous.is_some_and(|last| {
                last.chars()
                    .next()
                    .is_some_and(|c| c.is_alphabetic() || c == '!')
            });
            if !inline && at >= start || (start..end).contains(&at) {
                return Err(Unsure);
            }
        } else {
            plain.push_str(line);
            if end <= at {
                before.push_str(line);
            } else if start < at {
                before.push_str(&line[..at - start]);
            }
        }
        previous = Some(line);
        start = end;
    }
    if plain.contains(['`', '<', '\\', '&', '~']) || plain.contains("]:") {
        return Err(Unsure);
    }
    if plain
        .lines()
        .any(|line| line.starts_with('\t') || line.starts_with("    "))
    {
        return Err(Unsure);
    }
    let paragraph = before.rsplit("\n\n").next().unwrap_or(&before);
    let balance = |open: char, close: char| {
        paragraph.matches(open).count() == paragraph.matches(close).count()
    };
    if !balance('[', ']') || !balance('(', ')') {
        return Err(Unsure);
    }
    let Some(inner) = text[at..].strip_prefix("![") else {
        return Err(Unsure);
    };
    let Some((alt, after)) = inner.split_once(']') else {
        return Err(Unsure);
    };
    if alt.contains(['[', '\n']) {
        return Err(Unsure);
    }
    let Some(after) = after.strip_prefix('(') else {
        return Err(Unsure);
    };
    let Some((dest, _)) = after.split_once(')') else {
        return Err(Unsure);
    };
    if dest.contains(['(', '[', ']', '"', '\'', '\n', ' ', '\t', '\r']) {
        return Err(Unsure);
    }
    Ok((!dest.is_empty()).then(|| dest.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_images_are_read_and_anything_else_is_unsure() {
        let found = |text: &str, offset| image_target(text, offset).ok();
        assert_eq!(found("see ![a](p.png) ok", 4), Some(Some("p.png".into())));
        assert_eq!(found("see ![a](p.png) ok", 3), Some(None));
        assert_eq!(
            found("x\u{1F600} ![a](p.png)", 4),
            Some(Some("p.png".into()))
        );
        assert_eq!(found("![a]()", 0), Some(None));
        assert_eq!(found("![a](p.png)", 99), Some(None));
        assert!(found("`![a](p.png)`", 1).is_none());
        assert!(found("[![a](p.png)](q)", 1).is_none());
        assert!(found("![a ![b](c)](d)", 0).is_none());
        assert!(found("![a](p q.png)", 0).is_none());
        assert!(found("![a](p.png \"t\")", 0).is_none());
        assert!(found("![a][r]\n\n[r]: p.png", 0).is_none());
        let tag = "<attached-file path=\"p.png\" name=\"p.png\" />";
        assert_eq!(
            found(&format!("look ![a](p.png)\n{tag}"), 5),
            Some(Some("p.png".into()))
        );
        assert!(found(&format!("{tag}\n![a](p.png)"), tag.len() as u64 + 1).is_none());
        assert!(found(&format!("hi\n\n{tag}\n![a](p.png)"), tag.len() as u64 + 5).is_none());
    }

    proptest::proptest! {
        #[test]
        fn a_found_destination_is_plain_and_in_the_text(
            text in "[!\\[\\]() a-z\\n`<\\\\&\"'\u{e9}\u{1F600}]{0,40}",
            offset in 0u64..45,
        ) {
            if let Ok(Some(dest)) = image_target(&text, offset) {
                proptest::prop_assert!(!dest.is_empty());
                let wanted = format!("]({dest})");
                proptest::prop_assert!(text.contains(&wanted));
                proptest::prop_assert!(!dest.contains(['(', ')', '[', ']', '"', '\'', '\n', ' ', '`', '<', '\\', '&']));
            }
        }
    }
}
