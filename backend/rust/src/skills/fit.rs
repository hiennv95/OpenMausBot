//! `shared/skill-fit.ts` of pinned Node: which skills fit a bot, by the words they share.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;

use crate::data::js_slice;

const COMMON: [&str; 38] = [
    "about", "after", "also", "and", "any", "are", "can", "does", "each", "for", "from", "has",
    "have", "how", "into", "its", "not", "one", "skill", "that", "the", "their", "them", "then",
    "this", "use", "used", "user", "using", "was", "what", "when", "which", "who", "will", "with",
    "you", "your",
];

/// `fitWords`.
pub fn fit_words(text: &str) -> Vec<String> {
    static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\p{L}\p{N}]+").expect("word"));
    let lower = text.to_lowercase();
    WORD.find_iter(&lower)
        .filter_map(|found| {
            let word = found.as_str();
            let length = crate::data::js_len(word);
            if length < 3 || COMMON.contains(&word) {
                return None;
            }
            let single = if length > 3 && word.ends_with('s') && !word.ends_with("ss") {
                &word[..word.len() - 1]
            } else {
                word
            };
            Some(js_slice(single, 6))
        })
        .collect()
}

/// `rankSkills`: the skills that share a word with `about`, best first.
pub fn rank<'a, T>(
    skills: &'a [T],
    name: impl Fn(&T) -> &str,
    description: impl Fn(&T) -> &str,
    about: &str,
) -> Vec<&'a T> {
    let wanted: HashSet<String> = fit_words(about).into_iter().collect();
    if wanted.is_empty() || skills.is_empty() {
        return Vec::new();
    }
    let docs: Vec<Vec<(String, f64)>> = skills
        .iter()
        .map(|skill| {
            let mut weights: Vec<(String, f64)> = Vec::new();
            let mut set = |word: String, weight: f64| match weights
                .iter_mut()
                .find(|(known, _)| *known == word)
            {
                Some(slot) => slot.1 = weight,
                None => weights.push((word, weight)),
            };
            for word in fit_words(description(skill)) {
                set(word, 1.0);
            }
            for word in fit_words(&name(skill).replace('-', " ")) {
                set(word, 2.0);
            }
            weights
        })
        .collect();
    let mut used_by: HashMap<&str, f64> = HashMap::new();
    for doc in &docs {
        for (word, _) in doc {
            *used_by.entry(word.as_str()).or_default() += 1.0;
        }
    }
    let total: f64 = docs.iter().map(|doc| doc.len() as f64).sum::<f64>() / docs.len() as f64;
    let average = if total == 0.0 { 1.0 } else { total };
    let count = skills.len() as f64;
    let mut scored: Vec<(f64, &T)> = skills
        .iter()
        .zip(&docs)
        .map(|(skill, doc)| {
            let mut score = 0.0;
            for (word, weight) in doc {
                if wanted.contains(word) {
                    score += weight * (1.0 + count / used_by[word.as_str()]).ln();
                }
            }
            (score / (0.5 + (0.5 * doc.len() as f64) / average), skill)
        })
        .filter(|(score, _)| *score > 0.0)
        .collect();
    scored.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| name(a.1).cmp(name(b.1)))
    });
    scored.into_iter().map(|(_, skill)| skill).collect()
}
