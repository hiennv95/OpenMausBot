//! Which teammate a name means and whether a bot may hand it work, on a personal one-owner server: pinned Node's
//! `peer-roster.ts` (`resolveTeammate`, `reachRefusal`), `department-wall.ts` `refusal` and `host/room-access.ts`
//! `roomHandoffProblem` for a direct hand-off, with no team rules and one audience.

use super::roster::{Bot, Reach, Roster, Unsupported, Wall, js_trim, reach_of, wall};
use crate::engine::prompt::peer_name;
use crate::js_data::is_whitespace;
use serde_json::Value;

const ID_PREFIX_MIN: usize = 8;
const CHOICES_MAX: usize = 12;
const PEER_ACCESS_HELP: &str = "Every bot can reach every other bot, in any department, and list_bots shows each one with its exact id. A bot it does not show is archived or shared with different people, so it cannot be reached. Never use computer control to get around this.";
const WALLED_ACCESS_HELP: &str = "Bots reach the bots in their own department, and other departments through their Chiefs; list_bots shows each bot you can reach with its exact id. A bot it does not show is archived, shared with different people or in a department you reach through its Chief. Never use computer control to get around this.";

const BRING_TOGETHER: &str = "choose \"Bring them together\", or turn off \"Keep this computer's bots on this computer\" in Settings → Import & export → Move to My Cloud";

pub struct Resolved {
    pub id: String,
    pub by_name: bool,
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

fn lower(text: &str) -> String {
    text.to_lowercase()
}

/// `foldedName`: no leading `@`, runs of whitespace as one space, trimmed, lower case.
fn folded(text: &str) -> String {
    let text = text.strip_prefix('@').unwrap_or(text);
    let mut out = String::new();
    let mut gap = false;
    for character in text.chars() {
        if is_whitespace(character) {
            gap = true;
        } else {
            if gap {
                out.push(' ');
            }
            gap = false;
            out.push(character);
        }
    }
    lower(js_trim(&out))
}

/// `looseName`: models slug names they saw ("Reviewer 2" is "reviewer-2").
fn loose(text: &str) -> String {
    let mut spaced = String::new();
    let mut dash = false;
    for character in text.chars() {
        if character == '-' || character == '_' {
            dash = true;
        } else {
            if dash {
                spaced.push(' ');
            }
            dash = false;
            spaced.push(character);
        }
    }
    if dash {
        spaced.push(' ');
    }
    folded(&spaced)
}

fn starts_id(id: &str, raw: &str) -> bool {
    units(raw) >= ID_PREFIX_MIN
        && !raw.chars().any(is_whitespace)
        && lower(id).starts_with(&lower(raw))
}

enum ById<'a> {
    Ambiguous,
    One(&'a Bot<'a>),
}

fn by_id<'a>(bots: &'a [Bot<'a>], raw: &str) -> Option<ById<'a>> {
    let wanted = js_trim(raw);
    let same: Vec<&Bot> = bots
        .iter()
        .filter(|bot| lower(bot.id()) == lower(wanted))
        .collect();
    let found = if same.is_empty() {
        bots.iter()
            .filter(|bot| starts_id(bot.id(), wanted))
            .collect()
    } else {
        same
    };
    match found.len() {
        0 => None,
        1 => Some(ById::One(found[0])),
        _ => Some(ById::Ambiguous),
    }
}

fn name_of<'a>(bot: &'a Bot) -> &'a str {
    bot.text("name")
}

fn department_name(bot: &Bot) -> String {
    let name = peer_name(js_trim(bot.text("section")));
    if name.is_empty() {
        "General".to_owned()
    } else {
        name
    }
}

fn chief_of(bots: &[Bot], department: &str) -> Option<String> {
    let mut chiefs: Vec<&Bot> = bots
        .iter()
        .filter(|bot| !bot.hidden() && bot.in_charge_of(department))
        .collect();
    chiefs.sort_by_key(|bot| std::cmp::Reverse(bot.department() == department));
    chiefs.first().map(|bot| peer_name(name_of(bot)))
}

fn team_chief(bots: &[Bot]) -> Option<String> {
    bots.iter()
        .find(|bot| !bot.hidden() && bot.chief() && bot.department().is_empty())
        .map(|bot| peer_name(name_of(bot)))
}

fn chief_for(bots: &[Bot], from: &Bot) -> Option<String> {
    chief_of(bots, from.department())
        .or_else(|| team_chief(bots))
        .or_else(|| {
            let mut any: Vec<&Bot> = bots
                .iter()
                .filter(|bot| !bot.hidden() && bot.id() != from.id() && bot.coordinates())
                .collect();
            any.sort_by_key(|bot| std::cmp::Reverse(bot.chief()));
            any.first().map(|bot| peer_name(name_of(bot)))
        })
}

struct Rules<'a> {
    bots: Vec<Bot<'a>>,
    reach: Reach,
    coordinator: bool,
}

impl<'a> Rules<'a> {
    fn new(roster: &'a Roster) -> Self {
        Self {
            bots: roster.bots.iter().map(Bot).collect(),
            reach: reach_of(&roster.coordination),
            coordinator: roster.coordination.get("coordinator") == Some(&Value::Bool(true)),
        }
    }

    fn bot(&self, id: &str) -> Option<&Bot<'a>> {
        self.bots.iter().find(|bot| bot.id() == id)
    }

    fn past_chief(&self, from: &Bot, target: &Bot) -> bool {
        self.coordinator && !from.coordinates() && !target.coordinates()
    }

    fn can_reach(&self, from: &Bot, target: &Bot) -> bool {
        from.id() != target.id()
            && !target.hidden()
            && !self.past_chief(from, target)
            && wall(from, target, self.reach, &self.bots).is_none()
    }

    /// `departmentWall.refusal`: why the department rule stopped this hand-off, in words for the bot.
    fn wall_refusal(&self, from: &Bot, target: &Bot) -> Option<String> {
        let wall = wall(from, target, self.reach, &self.bots);
        let Some(wall) = wall else {
            return self
                .past_chief(from, target)
                .then(|| self.past_chief_refusal(from, target));
        };
        let name = peer_name(name_of(target));
        let (theirs, mine) = (department_name(target), department_name(from));
        Some(match wall {
            Wall::Closed => format!(
                "{name} is in {theirs}, and this team's departments don't hand work to each other, so nothing was sent. Tell the person in one plain sentence: \"{name} is in {theirs}, which {mine}'s bots can't reach; an admin can change that in the Team map.\""
            ),
            Wall::NoChief => {
                let hub = team_chief(&self.bots);
                let tail = match hub {
                    Some(hub) => format!(
                        " Hand it to {hub} instead, the Chief of Staff, and say what you need from {theirs}."
                    ),
                    None => format!(
                        " Tell the person in one plain sentence: \"{theirs} has no Chief, so {mine}'s bots can't hand it work; an admin can make one in the Team map.\""
                    ),
                };
                format!(
                    "{name} is in {theirs}, and departments on this team reach each other through their Chiefs, but neither {mine} nor {theirs} has one, so nothing was sent.{tail}"
                )
            }
            Wall::ThroughOwnChief | Wall::ThroughTheirChief => {
                let own = wall == Wall::ThroughOwnChief;
                let via = if own { &mine } else { &theirs };
                let section = if own {
                    from.department()
                } else {
                    target.department()
                };
                let instead = chief_of(&self.bots, section).map_or_else(String::new, |chief| {
                    format!(
                        " Hand it to {chief} instead, who is in charge of {via}, and say what you need from {theirs}."
                    )
                });
                format!(
                    "{name} is in {theirs}, and departments on this team reach each other through their Chiefs, so nothing was sent.{instead}"
                )
            }
        })
    }

    fn past_chief_refusal(&self, from: &Bot, target: &Bot) -> String {
        let name = peer_name(name_of(target));
        let tail = match chief_for(&self.bots, from) {
            Some(chief) => format!(
                " Hand it to {chief} instead and say what you need from {name}; {chief} assigns it."
            ),
            None => " Tell the person in one plain sentence: \"This team has no Chief of Staff to pass work through; an admin can make one in the Team map.\"".to_owned(),
        };
        format!(
            "{name} isn't a Chief, and on this team bots hand work only to a Chief, so nothing was sent.{tail}"
        )
    }

    fn access_help(&self) -> &'static str {
        if self.reach == Reach::Open {
            PEER_ACCESS_HELP
        } else {
            WALLED_ACCESS_HELP
        }
    }

    fn reach_refusal(&self, from: &Bot, target: &Bot) -> String {
        if !target.hidden()
            && from.id() != target.id()
            && let Some(words) = self.wall_refusal(from, target)
        {
            return words;
        }
        format!(
            "{} cannot be reached from {}. {}",
            peer_name(name_of(target)),
            peer_name(name_of(from)),
            self.access_help()
        )
    }

    /// `reachablePeers`: the bots `from` may reach, its own department first.
    fn reachable(&self, from: &Bot) -> Vec<&Bot<'a>> {
        let own = from.department();
        let key = |bot: &Bot| -> Vec<u16> {
            if bot.department() == own {
                Vec::new()
            } else {
                format!(" {}", lower(bot.department()))
                    .encode_utf16()
                    .collect()
            }
        };
        let mut reachable: Vec<&Bot> = self
            .bots
            .iter()
            .filter(|bot| self.can_reach(from, bot))
            .collect();
        reachable.sort_by_key(|bot| key(bot));
        reachable
    }
}

pub(super) fn shared_name_choices(matches: &[&Bot]) -> String {
    let listed: Vec<String> = matches
        .iter()
        .take(CHOICES_MAX)
        .map(|bot| {
            let role = if bot.chief() {
                "Chief of Staff".to_owned()
            } else {
                peer_name(bot.text("title"))
            };
            let role = if role.is_empty() {
                String::new()
            } else {
                format!(", {role}")
            };
            format!("{}{role} (id {})", peer_name(name_of(bot)), bot.id())
        })
        .collect();
    let more = if matches.len() > CHOICES_MAX {
        format!("; and {} more", matches.len() - CHOICES_MAX)
    } else {
        String::new()
    };
    format!("{}{more}", listed.join("; "))
}

/// `onePlace` of pinned Node's `places-elsewhere.ts`, said while the person's app has told nothing of their other places.
fn one_place(on_computer: bool) -> String {
    let how = if on_computer {
        format!(
            " To bring them together, with a My Cloud of their own, in the desktop app {BRING_TOGETHER}, or right-click their own server's icon on the left of the desktop app and choose \"Make … my home\"."
        )
    } else {
        " To bring them together here, in the desktop app, right-click this server's icon on the left of the app and choose \"Make … my home\".".to_owned()
    };
    format!(
        "Bots work together only within one place, so a bot on another of the person's places (their computer, a server or My Cloud) can't be reached from here; if it may live there, tell the person plainly.{how}"
    )
}

fn teammate_choices(reachable: &[&Bot]) -> String {
    if reachable.is_empty() {
        return String::new();
    }
    let listed: Vec<String> = reachable
        .iter()
        .take(CHOICES_MAX)
        .map(|bot| format!("{} (id {})", peer_name(name_of(bot)), bot.id()))
        .collect();
    let more = if reachable.len() > CHOICES_MAX {
        format!(", and {} more", reachable.len() - CHOICES_MAX)
    } else {
        String::new()
    };
    format!(" You can reach: {}{more}.", listed.join(", "))
}

/// `resolveTeammate`: the one bot `raw` names for `from`, by id first and then by name among the bots it may reach.
pub fn resolve(roster: &Roster, from_id: &str, raw: &str) -> Result<Resolved, String> {
    let rules = Rules::new(roster);
    let Some(from) = rules.bot(from_id) else {
        return Err(format!(
            "No bot with id \"{}\" — call list_bots and copy the exact id from the result",
            peer_name(raw)
        ));
    };
    let wanted = js_trim(raw);
    if rules.bots.iter().any(|bot| bot.id() == wanted) {
        return Ok(Resolved {
            id: wanted.to_owned(),
            by_name: false,
        });
    }
    let name = folded(wanted);
    let shown = {
        let shown = peer_name(wanted);
        if shown.is_empty() {
            wanted.to_owned()
        } else {
            shown
        }
    };
    if name.is_empty() {
        return Err(format!(
            "No bot with id \"{shown}\" — call list_bots and copy the exact id from the result"
        ));
    }
    match by_id(&rules.bots, wanted) {
        Some(ById::Ambiguous) => {
            return Err(format!(
                "More than one bot's id starts with \"{shown}\", so nothing was sent — call list_bots and copy the exact id from the result"
            ));
        }
        Some(ById::One(bot)) => {
            return Ok(Resolved {
                id: bot.id().to_owned(),
                by_name: false,
            });
        }
        None => {}
    }
    let reachable = rules.reachable(from);
    let matches: Vec<&Bot> = reachable
        .iter()
        .copied()
        .filter(|bot| folded(name_of(bot)) == name)
        .collect();
    if matches.len() == 1 {
        return Ok(Resolved {
            id: matches[0].id().to_owned(),
            by_name: true,
        });
    }
    if matches.len() > 1 {
        return Err(format!(
            "{} teammates you can reach are named \"{shown}\", so nothing was sent: {}. Send it again with the id of the one you mean.",
            matches.len(),
            shared_name_choices(&matches)
        ));
    }
    let near: Vec<&Bot> = reachable
        .iter()
        .copied()
        .filter(|bot| loose(name_of(bot)) == loose(wanted))
        .collect();
    if near.len() == 1 {
        return Ok(Resolved {
            id: near[0].id().to_owned(),
            by_name: true,
        });
    }
    let apart = rules.bots.iter().find(|bot| {
        bot.id() != from.id()
            && !bot.hidden()
            && !bot.default_bot()
            && !rules.can_reach(from, bot)
            && (folded(name_of(bot)) == name || loose(name_of(bot)) == loose(wanted))
    });
    if let Some(apart) = apart {
        return Err(rules.reach_refusal(from, apart));
    }
    let kept_here = rules.bots.iter().any(|bot| {
        bot.0["movedTo"]["state"] != "moved"
            && (folded(name_of(bot)) == name || loose(name_of(bot)) == loose(wanted))
    });
    let away = if kept_here {
        String::new()
    } else {
        format!(" {}", one_place(roster.on_computer))
    };
    Err(format!(
        "No bot with id or name \"{shown}\" — call list_bots and copy the exact id from the result.{}{away} {}",
        teammate_choices(&reachable),
        rules.access_help()
    ))
}

/// Why `from` may not hand work to `target_id` now, in words for the bot; `None` when it may. `to_self`: the call
/// steers its own bot's thread.
pub fn handoff_problem(
    roster: &Roster,
    from_id: &str,
    target_id: &str,
    to_self: bool,
) -> Option<String> {
    let rules = Rules::new(roster);
    let target = rules.bot(target_id);
    if target_id == from_id && !to_self {
        return Some("Choose a teammate, not yourself".to_owned());
    }
    let Some(target) = target else {
        return Some(format!(
            "No bot with id \"{target_id}\" — call list_bots and copy the exact id from the result"
        ));
    };
    if target.hidden() {
        return Some(format!(
            "The bot with id \"{target_id}\" is no longer available — call list_bots for the ones you can reach"
        ));
    }
    let from = rules.bot(from_id)?;
    if target.id() != from.id() {
        return rules.wall_refusal(from, target);
    }
    None
}

/// `reachablePeers`: the ids of the bots `from_id` may reach, its own department first.
pub fn reachable_ids(roster: &Roster, from_id: &str) -> Vec<String> {
    let rules = Rules::new(roster);
    rules.bot(from_id).map_or_else(Vec::new, |from| {
        rules
            .reachable(from)
            .into_iter()
            .map(|bot| bot.id().to_owned())
            .collect()
    })
}

/// `chiefTidies`' two `canManage` checks: whether `from_id` is a Chief that manages both the bot that opened a thread and
/// the bot whose thread it is. Owned Chiefs never reach here: `supported` refuses their roster.
pub fn chief_manages(roster: &Roster, from_id: &str, opener_id: &str, owner_id: &str) -> bool {
    let rules = Rules::new(roster);
    let Some(from) = rules.bot(from_id).filter(|bot| bot.coordinates()) else {
        return false;
    };
    [opener_id, owner_id].into_iter().all(|id| {
        rules.bot(id).is_some_and(|target| {
            rules.can_reach(from, target)
                && (target.department() == from.department()
                    || from.in_charge_of(target.department()))
        })
    })
}

/// `chiefLevel`: whether the bot has a Chief's powers. Owned Chiefs never reach here, as for `chief_manages`.
pub fn is_chief(roster: &Roster, id: &str) -> bool {
    Rules::new(roster)
        .bot(id)
        .is_some_and(|bot| bot.coordinates())
}

/// The bots of the person's other places make a name's meaning depend on a record this backend does not read.
pub fn supported(roster: &Roster) -> Result<(), Unsupported> {
    super::roster::peers(roster, "").map(drop)
}
