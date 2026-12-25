//! What may be posted into a room by a bot: pinned Node's `room-post-budget.ts`, and the @names of `same-name-mentions.ts`
//! and `shared/room-mentions.ts` a post is checked for.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use super::reach::shared_name_choices;
use super::roster::Bot;
use crate::engine::prompt::peer_name;

const MINUTE: u64 = 60_000;
const SENDER_MAX: usize = 10;
const RING_WINDOW: u64 = 2 * MINUTE;
const BREAKER_COOLDOWN: u64 = 5 * MINUTE;
/// How long a post that nobody answered counts, and so how long any post is remembered.
pub const ESCALATE_WINDOW: u64 = 5 * MINUTE;
const ESCALATE_MAX: usize = 2;
const PICKS_MAX: usize = 20;

#[derive(Clone, Debug)]
struct Post {
    bot: String,
    text: String,
    at: u64,
}

/// The posts of one room that still count.
#[derive(Clone, Debug, Default)]
pub struct Budget {
    posts: Vec<Post>,
    tripped: Option<u64>,
}

pub struct Attempt<'a> {
    pub bot: &'a str,
    pub bot_name: &'a str,
    pub text: &'a str,
    pub now: u64,
    pub last_human: Option<u64>,
}

impl Budget {
    /// `decideRoomPost`: records the post, or says in words for the bot why it may not go. A refused post is not counted.
    pub fn admit(&mut self, attempt: &Attempt) -> Result<(), String> {
        let since = |at: u64| attempt.now.saturating_sub(at);
        self.posts.retain(|post| since(post.at) < ESCALATE_WINDOW);
        self.tripped = self.tripped.filter(|at| since(*at) < BREAKER_COOLDOWN);
        if self.tripped.is_some() {
            return Err("Posting into this room is closed: its bots were answering each other in a loop. Do not call post_to_room again for this room — say what you wanted to post in your own reply, where the user will read it.".to_owned());
        }
        let mine = |post: &&Post| post.bot == attempt.bot && since(post.at) < MINUTE;
        if self
            .posts
            .iter()
            .filter(mine)
            .any(|post| post.text == attempt.text)
        {
            return Err("You already posted that exact message in this room a moment ago, and it is still there. Do not post it again; treat it as delivered and move on.".to_owned());
        }
        if self.closes_ring(attempt) {
            self.tripped = Some(attempt.now);
            return Err(format!(
                "Posting into this room is now closed: {} is completing a loop the room's bots have been passing between themselves. Do not retry, and do not post to another room instead — tell the user what is going round and let them decide.",
                attempt.bot_name
            ));
        }
        if self.posts.iter().filter(mine).count() >= SENDER_MAX {
            return Err(format!(
                "You have posted {SENDER_MAX} times in this room in the last minute, which is the limit. Do not retry this call — finish your turn and say anything further to the user directly."
            ));
        }
        let unanswered = self
            .posts
            .iter()
            .filter(|post| attempt.last_human.is_none_or(|human| post.at > human))
            .count();
        if unanswered >= ESCALATE_MAX {
            return Err(format!(
                "This room has already taken {unanswered} bot posts that nobody has answered, which is as far as bots go without a person. Stop posting and ask the user what they want said in the room — tell them that anything they write in the room themselves re-opens it, and that it also re-opens by itself after a few minutes. Do not retry this call."
            ));
        }
        self.posts.push(Post {
            bot: attempt.bot.to_owned(),
            text: attempt.text.to_owned(),
            at: attempt.now,
        });
        Ok(())
    }

    /// Four posts of three bots that end where they began.
    fn closes_ring(&self, attempt: &Attempt) -> bool {
        let senders: Vec<&str> = self
            .posts
            .iter()
            .filter(|post| attempt.now.saturating_sub(post.at) < RING_WINDOW)
            .map(|post| post.bot.as_str())
            .collect();
        let [.., first, second, third] = senders.as_slice() else {
            return false;
        };
        *first == attempt.bot && first != second && second != third && first != third
    }
}

/// `parseMentionPicks`: none given, or a short list of ids.
fn picks(value: &Value) -> Result<Vec<&str>, ()> {
    if value.is_null() {
        return Ok(Vec::new());
    }
    let ids = value
        .as_array()
        .filter(|ids| ids.len() <= PICKS_MAX)
        .ok_or(())?;
    ids.iter()
        .map(|id| {
            id.as_str().filter(|id| {
                (1..=128).contains(&id.len())
                    && id
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
            })
        })
        .collect::<Option<_>>()
        .ok_or(())
}

fn name(bot: &Value) -> &str {
    bot["name"].as_str().unwrap_or("")
}

/// The first @name of `text` that several of `members` share, with none of them picked: the bots of that name.
fn shared_name<'a>(text: &str, members: &[&'a Value], picked: &[&str]) -> Option<Vec<&'a Value>> {
    static OPENS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"^[\s\x{FEFF}(*_~\[{<'"\x{2018}\x{201c}\x{3008}\x{300a}\x{300c}\x{300e}\x{3010}\x{ff08}]$"#)
            .expect("boundary pattern")
    });
    static CONTINUES: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[\p{L}\p{N}\p{M}_]").expect("name pattern"));
    let mut candidates: Vec<(&Value, usize)> = members
        .iter()
        .filter(|bot| bot["hidden"] != true && !crate::js_data::trim(name(bot)).is_empty())
        .map(|bot| (*bot, name(bot).encode_utf16().count()))
        .collect();
    candidates.sort_by_key(|(_, length)| std::cmp::Reverse(*length));
    for (at, _) in text.match_indices('@') {
        let opens = text[..at]
            .chars()
            .next_back()
            .is_none_or(|before| OPENS.is_match(before.encode_utf8(&mut [0; 4])));
        if !opens {
            continue;
        }
        let rest: Vec<u16> = text[at + 1..].encode_utf16().collect();
        let hit = candidates.iter().find(|(bot, length)| {
            rest.get(..*length).is_some_and(|said| {
                String::from_utf16_lossy(said).to_lowercase() == name(bot).to_lowercase()
            }) && !CONTINUES.is_match(&String::from_utf16_lossy(&rest[*length..]))
        });
        let Some((hit, _)) = hit else { continue };
        let sharing: Vec<&Value> = candidates
            .iter()
            .map(|(bot, _)| *bot)
            .filter(|bot| name(bot).to_lowercase() == name(hit).to_lowercase())
            .collect();
        let chosen = sharing
            .iter()
            .any(|bot| bot["id"].as_str().is_some_and(|id| picked.contains(&id)));
        if sharing.len() > 1 && !chosen {
            return Some(sharing);
        }
    }
    None
}

/// `roomPostRefusal`: why a post's @names keep it from going, as a status and words.
pub fn mention_refusal(
    raw_picks: &Value,
    text: &str,
    room: &str,
    members: &[&Value],
) -> Option<(u16, String)> {
    let Ok(picked) = picks(raw_picks) else {
        return Some((
            400,
            "mention_ids must be a list of up to 20 bot ids".to_owned(),
        ));
    };
    let sharing = shared_name(text, members, &picked)?;
    let bots: Vec<Bot> = sharing.iter().map(|bot| Bot(bot)).collect();
    Some((
        409,
        format!(
            "{} bots in the room \"{}\" are named \"{}\", so nothing was posted: {}. Post it again with the id of the one you mean in mention_ids.",
            sharing.len(),
            peer_name(room),
            peer_name(name(sharing[0])),
            shared_name_choices(&bots.iter().collect::<Vec<_>>())
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn post(budget: &mut Budget, bot: &str, text: &str, now: u64, human: Option<u64>) -> bool {
        budget
            .admit(&Attempt {
                bot,
                bot_name: bot,
                text,
                now,
                last_human: human,
            })
            .is_ok()
    }

    #[test]
    fn bots_stop_after_two_posts_nobody_answered() {
        let mut room = Budget::default();
        assert!(post(&mut room, "a", "1", 1_000, None));
        assert!(!post(&mut room, "a", "1", 2_000, None));
        assert!(post(&mut room, "a", "2", 3_000, None));
        assert!(!post(&mut room, "b", "3", 4_000, None));
        assert!(!post(&mut room, "b", "3", 4_000, Some(500)));
        assert!(post(&mut room, "b", "3", 5_000, Some(4_500)));
        assert!(post(&mut room, "a", "4", 5_001 + ESCALATE_WINDOW, None));
    }

    #[test]
    fn a_loop_of_three_bots_closes_the_room() {
        let mut room = Budget::default();
        for (at, bot) in ["a", "b", "c"].into_iter().enumerate() {
            let now = at as u64 + 10;
            assert!(post(&mut room, bot, "go", now, Some(now)));
        }
        assert!(!post(&mut room, "a", "again", 20, Some(20)));
        assert!(!post(&mut room, "z", "other", 21, Some(21)));
        assert!(post(&mut room, "z", "other", 21 + BREAKER_COOLDOWN, None));
    }

    #[test]
    fn a_sender_has_ten_posts_a_minute() {
        let mut room = Budget::default();
        for n in 0..10 {
            assert!(post(&mut room, "a", &n.to_string(), n, Some(n)));
        }
        assert!(!post(&mut room, "a", "more", 11, Some(11)));
        assert!(post(&mut room, "b", "more", 11, Some(11)));
    }

    #[test]
    fn a_shared_name_needs_a_pick() {
        let bots = [
            json!({"id": "1", "name": "Ann", "title": "Sales"}),
            json!({"id": "2", "name": "ann", "chiefOfStaff": true}),
            json!({"id": "3", "name": "Ann Lee"}),
            json!({"id": "4", "name": "Bo"}),
            json!({"id": "5", "name": "Bo", "hidden": true}),
        ];
        let members: Vec<&Value> = bots.iter().collect();
        let refused = |text: &str, picks: Value| mention_refusal(&picks, text, "Ops", &members);
        assert_eq!(
            refused("hi @Ann.", Value::Null),
            Some((
                409,
                "2 bots in the room \"Ops\" are named \"Ann\", so nothing was posted: Ann, Sales (id 1); ann, Chief of Staff (id 2). Post it again with the id of the one you mean in mention_ids.".to_owned()
            ))
        );
        for fine in [
            "hi @Ann Lee",
            "mail@Ann",
            "/@Ann",
            "@Anna",
            "@Bo",
            "@nobody",
            "Ann",
        ] {
            assert_eq!(refused(fine, Value::Null), None, "{fine}");
        }
        for tagged in [
            "(@Ann)",
            "**@ann**",
            "@ANN",
            "a\n@Ann",
            "\u{300c}@Ann\u{300d}",
        ] {
            assert!(refused(tagged, json!([])).is_some(), "{tagged}");
        }
        assert_eq!(refused("@Ann", json!(["2"])), None);
        assert!(refused("@Ann", json!(["4"])).is_some());
        for bad in [json!("2"), json!([1]), json!(["a b"]), json!(vec!["x"; 21])] {
            assert_eq!(refused("hi", bad).map(|refusal| refusal.0), Some(400));
        }
    }
}
