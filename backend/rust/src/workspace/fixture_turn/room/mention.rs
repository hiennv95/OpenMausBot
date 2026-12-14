use crate::stop_line::{is_mention_boundary, is_mention_continuation};
use regex::Regex;
use serde_json::Value;
use std::{cmp::Reverse, sync::LazyLock};

static STOP_WORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[^\p{L}\p{N}_-])(?:stop|halt|pause)(?:$|[^\p{L}\p{N}_-])")
        .expect("room stop words")
});

struct Name {
    lower: String,
    units: usize,
}

impl Name {
    fn new(name: &str) -> Self {
        Self {
            lower: name.to_lowercase(),
            units: name.encode_utf16().count(),
        }
    }

    fn matches(&self, text: &str) -> bool {
        let mut units = 0;
        for (offset, ch) in text.char_indices() {
            if units == self.units {
                let (prefix, tail) = text.split_at(offset);
                return prefix.to_lowercase() == self.lower && !is_mention_continuation(tail);
            }
            units += ch.len_utf16();
            if units > self.units {
                return false;
            }
        }
        units == self.units && text.to_lowercase() == self.lower
    }
}

pub(super) struct UnsupportedMention;

pub(super) fn single_member<'a>(
    text: &str,
    picks: &[String],
    group: &Value,
    bots: &'a [Value],
) -> Result<Option<&'a Value>, UnsupportedMention> {
    match named_members(text, picks, group, bots)?.as_slice() {
        [] => Ok(None),
        [bot] => Ok(Some(*bot)),
        _ => Err(UnsupportedMention),
    }
}

pub(super) fn named_members<'a>(
    text: &str,
    picks: &[String],
    group: &Value,
    bots: &'a [Value],
) -> Result<Vec<&'a Value>, UnsupportedMention> {
    if !text.contains('@') {
        return Ok(Vec::new());
    }
    if STOP_WORD.is_match(text) {
        return Err(UnsupportedMention);
    }
    let members = group["memberIds"].as_array().expect("room members");
    let mut candidates: Vec<_> = members
        .iter()
        .filter_map(|id| {
            bots.iter()
                .find(|bot| &bot["id"] == id && bot["hidden"] != true)
        })
        .filter_map(|bot| {
            let name = bot["name"].as_str()?;
            (!name.trim().is_empty()).then(|| (Name::new(name), bot))
        })
        .collect();
    candidates.sort_by_key(|(name, _)| Reverse(name.units));
    let section = group["section"].as_str().expect("room section").trim();
    let department = Name::new(if section.is_empty() {
        "General"
    } else {
        section
    });
    let broadcast = [Name::new("everyone"), Name::new("all")];
    let mut selected = Vec::new();
    for (at, _) in text.match_indices('@') {
        if !is_mention_boundary(text, at) {
            continue;
        }
        let rest = &text[at + 1..];
        let (name, _) = candidates
            .iter()
            .find(|(name, _)| name.matches(rest))
            .ok_or(UnsupportedMention)?;
        if broadcast
            .iter()
            .any(|tag| tag.units > name.units && tag.matches(rest))
            || department.units > name.units && department.matches(rest)
        {
            return Err(UnsupportedMention);
        }
        let sharing = || {
            candidates
                .iter()
                .filter(|(candidate, _)| candidate.lower == name.lower)
                .map(|(_, bot)| *bot)
        };
        let duplicate = sharing().nth(1).is_some();
        let mut chosen = sharing()
            .filter(|bot| {
                !duplicate
                    || bot["id"]
                        .as_str()
                        .is_some_and(|id| picks.iter().any(|picked| picked == id))
            })
            .peekable();
        if chosen.peek().is_none() {
            return Err(UnsupportedMention);
        }
        for bot in chosen {
            if !selected.contains(&bot) {
                selected.push(bot);
            }
        }
    }
    Ok(selected)
}
