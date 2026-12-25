//! The person's About me, as a bot may change it: a preference saved, a passage forgotten, a learned fact taken out.
//! Pinned Node: server/about-me.ts, server/profile-learned.ts, `prefer` and `forget` of server/memory-forget.ts.

use super::adopt::{
    JS_SPACE, Learned, MAX_KEPT, MAX_REMOVED, append_about_me, last, line_identity, load_learned,
    save_learned, without_mark,
};
use super::store::{Failure, MemoryFiles};
use super::update::{fact_identity, fold_for_match, passage_matcher};
use crate::data::js_slice;
use crate::js_data;
use crate::template_privacy::redact_credentials;
use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::io;
use std::path::Path;
use std::sync::LazyLock;

const MAX_FORGOTTEN: usize = 200;
const TEXT_MAX: usize = 300;
const BOT_NAME_MAX: usize = 60;
/// The longest preference one line of About me holds, in UTF-16 units.
pub const PREFERENCE_CHARS: usize = 300;

/// About me while nothing else can change the settings file.
pub trait AboutMe {
    fn text(&self) -> &str;
    fn save(&mut self, text: &str) -> Result<(), Failure>;
}

/// The bot that a learned fact came from, and when.
pub struct Teller<'a> {
    pub bot_id: &'a str,
    pub bot_name: &'a str,
    pub today: &'a str,
    pub now_ms: i64,
}

fn collapsed(text: &str) -> String {
    static SPACES: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(&format!("{JS_SPACE}+")).expect("spaces"));
    js_data::trim(&SPACES.replace_all(text, " ")).to_owned()
}

/// `listLearnedFacts`: the newest first.
pub fn list_learned(data_dir: &Path) -> Vec<Value> {
    let mut learned = load_learned(data_dir).learned;
    learned.reverse();
    learned
}

/// `prefer`'s text, one line, or `None` where Node refuses it.
pub fn preference(text: Option<&str>) -> Option<String> {
    let text = collapsed(text?);
    (!text.is_empty() && text.encode_utf16().count() <= PREFERENCE_CHARS).then_some(text)
}

/// `prefer` into the server's one About me. False where it was there already, the person removed it before, or About me
/// has no room.
pub fn save_preference(
    files: &MemoryFiles,
    about_me: &mut dyn AboutMe,
    teller: &Teller<'_>,
    text: &str,
) -> Result<bool, Failure> {
    files.clear_forgotten(text)?;
    learn(files.data_dir(), about_me, teller, text)
}

fn learn(
    data_dir: &Path,
    about_me: &mut dyn AboutMe,
    teller: &Teller<'_>,
    raw: &str,
) -> Result<bool, Failure> {
    let file = load_learned(data_dir);
    let text = js_slice(&redact_credentials(&collapsed(raw), &[]), TEXT_MAX);
    let key = fact_identity(&text);
    let known: HashSet<String> = file
        .removed
        .iter()
        .cloned()
        .chain(about_me.text().split('\n').map(line_identity))
        .collect();
    let forgotten = file
        .forgotten
        .iter()
        .any(|passage| passage_matcher(passage).is_some_and(|mentions| mentions(&text)));
    if key.is_empty() || known.contains(&key) || forgotten {
        return Ok(false);
    }
    let name = js_slice(&collapsed(&teller.bot_name.replace('·', "-")), BOT_NAME_MAX);
    let line = format!("- {} · learned by {name} · {text}", teller.today);
    let Some(next) = append_about_me(about_me.text(), &[line.as_str()]) else {
        return Ok(false);
    };
    about_me.save(&next)?;
    let mut learned = file.learned;
    learned.push(json!({
        "id": uuid::Uuid::new_v4().to_string(),
        "text": text,
        "line": line,
        "botId": teller.bot_id,
        "botName": teller.bot_name,
        "at": teller.now_ms,
    }));
    save_learned(
        data_dir,
        &Learned {
            learned: last(&learned, MAX_KEPT),
            removed: file.removed,
            forgotten: file.forgotten,
        },
    )?;
    Ok(true)
}

/// `AboutMe.forget`, then `rememberForgotten`: the facts taken out of About me; what mentions the passage is never learned
/// again. `None` for a passage too short to match.
pub fn forget(
    data_dir: &Path,
    about_me: &mut dyn AboutMe,
    passage: &str,
) -> Result<Option<Vec<String>>, Failure> {
    let Some(mentions) = passage_matcher(passage) else {
        return Ok(None);
    };
    let (next, removed) = without_mentioned_lines(about_me.text(), &mentions);
    if !removed.is_empty() {
        about_me.save(&next)?;
    }
    remember_forgotten(data_dir, passage, &mentions)?;
    Ok(Some(removed))
}

/// `withoutMentionedLines`: a learned line is judged by its fact, never by the bot that learned it.
fn without_mentioned_lines(
    about_me: &str,
    mentions: &dyn Fn(&str) -> bool,
) -> (String, Vec<String>) {
    static BULLET: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(r"^{JS_SPACE}*(?:[-*•]|[0-9]+[.)]){JS_SPACE}+")).expect("bullet")
    });
    let mut removed = Vec::new();
    let kept: Vec<&str> = about_me
        .split('\n')
        .filter(|line| {
            let unmarked = without_mark(line);
            let bare = BULLET.replace(&unmarked, "");
            let fact = js_data::trim(&bare);
            if fact.is_empty() || !mentions(fact) {
                return true;
            }
            removed.push(fact.to_owned());
            false
        })
        .collect();
    (kept.join("\n"), removed)
}

fn remember_forgotten(
    data_dir: &Path,
    passage: &str,
    mentions: &dyn Fn(&str) -> bool,
) -> io::Result<()> {
    let file = load_learned(data_dir);
    let text = |fact: &Value| fact["text"].as_str().unwrap_or_default().to_owned();
    let (gone, learned): (Vec<Value>, Vec<Value>) = file
        .learned
        .into_iter()
        .partition(|fact| mentions(&text(fact)));
    let mut removed = file.removed;
    removed.extend(gone.iter().map(|fact| fact_identity(&text(fact))));
    let folded = fold_for_match(passage);
    let mut forgotten = file.forgotten;
    forgotten.retain(|kept| *kept != folded);
    forgotten.push(folded);
    save_learned(
        data_dir,
        &Learned {
            learned,
            removed: last(&removed, MAX_REMOVED),
            forgotten: last(&forgotten, MAX_FORGOTTEN),
        },
    )
}

/// `removeLearned`: About me is saved first, so a save that fails leaves the fact to be removed again. False where no
/// fact has this id.
pub fn remove_learned(
    data_dir: &Path,
    about_me: &mut dyn AboutMe,
    id: &str,
) -> Result<bool, Failure> {
    let file = load_learned(data_dir);
    let Some(fact) = file.learned.iter().find(|fact| fact["id"] == id).cloned() else {
        return Ok(false);
    };
    let mut lines: Vec<&str> = about_me.text().split('\n').collect();
    if let Some(at) = lines.iter().position(|line| fact["line"] == *line) {
        lines.remove(at);
        let next = lines.join("\n");
        about_me.save(&next)?;
    }
    let mut removed = file.removed;
    removed.push(fact_identity(fact["text"].as_str().unwrap_or_default()));
    save_learned(
        data_dir,
        &Learned {
            learned: file
                .learned
                .into_iter()
                .filter(|fact| fact["id"] != id)
                .collect(),
            removed: last(&removed, MAX_REMOVED),
            forgotten: file.forgotten,
        },
    )?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Profile {
        text: String,
        refuses: bool,
    }

    impl AboutMe for Profile {
        fn text(&self) -> &str {
            &self.text
        }
        fn save(&mut self, text: &str) -> Result<(), Failure> {
            if self.refuses {
                return Err(io::Error::other("the settings file is not writable").into());
            }
            self.text = text.to_owned();
            Ok(())
        }
    }

    fn profile(text: &str) -> Profile {
        Profile {
            text: text.to_owned(),
            refuses: false,
        }
    }

    const ADA: Teller<'_> = Teller {
        bot_id: "b1",
        bot_name: "Ada · notes",
        today: "2026-12-25",
        now_ms: 1_766_620_800_000,
    };

    #[test]
    fn a_preference_is_saved_once_with_the_bot_that_heard_it() {
        let dir = tempfile::tempdir().unwrap();
        let files = MemoryFiles::new(dir.path().to_owned());
        let mut about = profile("Hi\n");
        assert!(save_preference(&files, &mut about, &ADA, "Short answers").unwrap());
        assert_eq!(
            about.text,
            "Hi\n- 2026-12-25 · learned by Ada - notes · Short answers"
        );
        assert!(!save_preference(&files, &mut about, &ADA, "Short answers.").unwrap());
        assert_eq!(list_learned(dir.path()).len(), 1);
        assert_eq!(list_learned(dir.path())[0]["botName"], "Ada · notes");
    }

    #[test]
    fn a_forgotten_passage_leaves_about_me_and_holds_again_once_it_is_said_again() {
        let dir = tempfile::tempdir().unwrap();
        let files = MemoryFiles::new(dir.path().to_owned());
        let mut about = profile("I run a bakery\n- likes green tea");
        save_preference(&files, &mut about, &ADA, "Green tea at four").unwrap();
        let gone = forget(dir.path(), &mut about, "Green Tea").unwrap();
        assert_eq!(gone.unwrap(), ["likes green tea", "Green tea at four"]);
        assert_eq!(about.text, "I run a bakery");
        assert!(list_learned(dir.path()).is_empty());
        assert!(!learn(dir.path(), &mut about, &ADA, "Drinks green tea").unwrap());
        assert!(save_preference(&files, &mut about, &ADA, "Drinks green tea").unwrap());
        assert!(forget(dir.path(), &mut about, "ab").unwrap().is_none());
    }

    #[test]
    fn a_removed_fact_stays_when_the_settings_cannot_be_saved_and_is_never_learned_again() {
        let dir = tempfile::tempdir().unwrap();
        let files = MemoryFiles::new(dir.path().to_owned());
        let mut about = profile("");
        save_preference(&files, &mut about, &ADA, "Likes tea").unwrap();
        let id = list_learned(dir.path())[0]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        about.refuses = true;
        assert!(remove_learned(dir.path(), &mut about, &id).is_err());
        assert_eq!(list_learned(dir.path()).len(), 1);
        about.refuses = false;
        assert!(remove_learned(dir.path(), &mut about, &id).unwrap());
        assert_eq!(about.text, "");
        assert!(!remove_learned(dir.path(), &mut about, &id).unwrap());
        assert!(!learn(dir.path(), &mut about, &ADA, "Likes tea").unwrap());
    }

    #[test]
    fn a_preference_with_a_credential_is_masked_and_a_long_one_refused() {
        let dir = tempfile::tempdir().unwrap();
        let files = MemoryFiles::new(dir.path().to_owned());
        let mut about = profile("");
        let secret = format!("sk-ant-{}", "a1B2".repeat(12));
        save_preference(&files, &mut about, &ADA, &format!("My key is {secret}")).unwrap();
        assert!(!about.text.contains(&secret));
        let kept = std::fs::read_to_string(dir.path().join("profile-learned.json")).unwrap();
        assert!(!kept.contains(&secret));
        assert_eq!(preference(Some("  a\n b ")).as_deref(), Some("a b"));
        assert!(preference(Some(&"x".repeat(301))).is_none());
        assert!(preference(Some(" ")).is_none());
    }
}
