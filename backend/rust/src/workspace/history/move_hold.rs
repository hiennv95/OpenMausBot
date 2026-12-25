use super::super::projection::truthy;
use super::cloud_send::automations::{self, Switched};
use super::move_body::{Place, personal_team};
use super::move_mcp::{self, Mounted};
use super::move_off;
use crate::workspace::{Workspace, folder, own_home};
use omb_backend::registry;
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Map, Value, json};
use std::fs::File;
use std::io;

const MAX_ROSTER_BYTES: usize = 8 * 1024 * 1024;
const MAX_ARRIVALS_BYTES: usize = 8 * 1024 * 1024;
const MAX_AUTOMATION_BYTES: usize = 64 * 1024 * 1024;
const ARRIVALS_KEPT: usize = 50;
const ARRIVALS: &str = "bot-arrivals.json";
const ROUTINES: [&str; 2] = ["routines.json", "routines-events.json"];
const WAITS: [&str; 2] = ["waits.json", "waits-events.json"];
const WEBHOOKS: [&str; 2] = ["webhooks.json", "webhooks-events.json"];
const APP_EVENTS: [&str; 2] = ["app-triggers.json", "app-triggers-events.json"];
const HISTORY_ROWS: [&str; 3] = ["runs", "routineRequestReceipts", "webhookRunReceipts"];

/// What Rust has no way to do the way Node does, so the move stops where it is instead of pretending.
pub(super) enum Stop {
    Io(io::Error),
    Cannot(&'static str),
    /// A routine whose time passed during the move stays off, as Node leaves it, with Node's own refusal.
    Passed(String),
}

impl From<io::Error> for Stop {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

type Step<T> = Result<T, Stop>;
type Refusal<T> = Result<T, String>;

pub(super) enum Held {
    Moved(Value),
    Busy(String),
    Refused { error: String, here: bool },
}

pub(super) struct Moves<'a> {
    pub lease: &'a WorkspaceLease,
    pub workspace: &'a Workspace,
    pub self_team: String,
    pub now: u64,
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or("")
}

fn js_text(value: &Value) -> &str {
    value.as_str().unwrap_or("undefined")
}

fn held_of(bot: &Value) -> Option<&Value> {
    bot.get("movedTo").filter(|held| held.is_object())
}

fn lapsed(held: Option<&Value>, now: u64) -> bool {
    held.is_some_and(|held| {
        held["state"] == "moving"
            && match held.get("lapseAt") {
                None => false,
                Some(Value::Null) => true,
                Some(Value::Number(at)) => at.as_f64().is_some_and(|at| at <= now as f64),
                Some(_) => false,
            }
    })
}

pub(super) fn holding(held: Option<&Value>, now: u64) -> bool {
    held.is_some() && !lapsed(held, now)
}

fn held_keys(held: &Value) -> &[Value] {
    held["held"].as_array().map_or(&[], Vec::as_slice)
}

/// Why this bot takes no turn here, or none.
pub(super) fn turn_refusal(bot: &Value) -> Option<String> {
    let name = text(bot, "name");
    if truthy(bot.get("home")) {
        return Some(format!(
            "{name} lives on {}: its turns run there, not here.",
            js_text(&bot["home"]["placeName"])
        ));
    }
    let moved = held_of(bot)?;
    let place = js_text(&moved["team"]["name"]);
    Some(if truthy(moved.get("back")) {
        format!("{name} is coming here from {place}. It's ready here in a moment.")
    } else if moved["state"] == "moved" {
        format!("{name} lives in {place} now.")
    } else {
        format!("{name} is moving to {place}. It's ready there in a moment.")
    })
}

fn refusal(bot: &Value) -> String {
    turn_refusal(bot).unwrap_or_default()
}

/// Read from the roster, which keeps what a phone never sees.
pub(in crate::workspace) fn bot_turn_refusal(
    lease: &WorkspaceLease,
    bot: &str,
) -> io::Result<Option<String>> {
    let root = lease.open_root()?;
    if let Some(words) = super::move_freeze::frozen_words(&root) {
        return Ok(Some(words));
    }
    let roster: Vec<Value> = parse(&folder::read(&root, "bots.json", MAX_ROSTER_BYTES)?)?;
    Ok(roster
        .iter()
        .find(|record| record["id"] == bot)
        .and_then(turn_refusal))
}

fn parse<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> serde_json::Result<T> {
    serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))
}

fn place_json(team: &Place) -> Value {
    json!({"id": team.id, "name": team.name})
}

fn without(held: &Value, keys: &[&str]) -> Map<String, Value> {
    let mut kept = held.as_object().cloned().unwrap_or_default();
    for key in keys {
        kept.shift_remove(*key);
    }
    kept
}

impl Moves<'_> {
    fn roster(&self) -> io::Result<Vec<Value>> {
        let root = self.lease.open_root()?;
        Ok(parse(&folder::read(&root, "bots.json", MAX_ROSTER_BYTES)?)?)
    }

    fn bot(&self, id: &str) -> io::Result<Option<Value>> {
        Ok(self.roster()?.into_iter().find(|bot| bot["id"] == id))
    }

    fn set(
        &self,
        bot: &Value,
        moved_to: Option<Value>,
        more: &[(&str, Option<Value>)],
    ) -> io::Result<()> {
        let mut patch = vec![("movedTo", moved_to)];
        patch.extend(more.iter().cloned());
        self.patch(bot, patch)
    }

    fn patch(&self, bot: &Value, patch: Vec<(&str, Option<Value>)>) -> io::Result<()> {
        let id = text(bot, "id");
        let thread = bot["threadId"]
            .as_str()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bot without a thread"))?;
        registry::patch_bot_fields(self.lease, id, thread, &patch)?;
        let mut state = self.workspace.state.lock().expect("workspace lock");
        let Some(shown) = state.snapshot["bots"]
            .as_array_mut()
            .expect("projected bots")
            .iter_mut()
            .find(|shown| shown["id"] == id)
        else {
            return Ok(());
        };
        let fields = shown.as_object_mut().expect("projected bot");
        for (key, value) in patch {
            match value {
                Some(value) => {
                    fields.insert(key.to_owned(), value);
                }
                None => {
                    fields.shift_remove(key);
                }
            }
        }
        let changed = shown.clone();
        self.workspace.publish(&mut state, changed);
        Ok(())
    }

    /// A file that cannot be read or is not an object is no arrivals at all, as Node reads it.
    fn arrivals(&self, root: &File) -> io::Result<Map<String, Value>> {
        Ok(folder::read(root, ARRIVALS, MAX_ARRIVALS_BYTES)
            .ok()
            .and_then(|bytes| parse::<Value>(&bytes).ok())
            .and_then(|value| value.as_object().cloned())
            .unwrap_or_default())
    }

    pub(super) fn arrival(&self, id: &str) -> io::Result<Option<Value>> {
        let root = self.lease.open_root()?;
        Ok(self
            .arrivals(&root)?
            .remove(id)
            .filter(|facts| !facts.is_null()))
    }

    fn keep_arrival(&self, id: &str, facts: &Value) -> io::Result<()> {
        let root = self.lease.open_root()?;
        let mut all = self.arrivals(&root)?;
        all.insert(id.to_owned(), facts.clone());
        let mut entries: Vec<_> = all.into_iter().collect();
        let at = |entry: &(String, Value)| entry.1["at"].as_f64().unwrap_or(f64::NAN);
        entries.sort_by(|a, b| {
            at(b)
                .partial_cmp(&at(a))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        entries.truncate(ARRIVALS_KEPT);
        let kept: Map<String, Value> = entries.into_iter().collect();
        folder::write_private_atomic(
            &root,
            ARRIVALS,
            ".bot-arrivals-",
            &serde_json::to_vec(&kept)?,
        )
    }

    /// Whether one of these files names a routine, webhook, app event or wait of this bot. Rust runs none of them and
    /// cannot switch one off or back on, so a move that would have to touch one stops.
    fn names(&self, id: &str, files: &[&str], enabled_only: bool) -> Step<bool> {
        let root = self.lease.open_root()?;
        for name in files {
            let bytes = match folder::read(&root, *name, MAX_AUTOMATION_BYTES) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            let rows: Value = parse(&bytes)
                .map_err(|_| Stop::Cannot("This bot's automations could not be read here."))?;
            if names_bot(&rows, id, enabled_only) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// This bot's app events by key and whether each is on. It stops the move, before anything is written, where one
    /// that is on cannot be switched off here.
    fn events_of(&self, id: &str) -> Step<Vec<(String, bool)>> {
        const CANNOT: Stop =
            Stop::Cannot("This bot's app events cannot be switched off by this server.");
        if !self.names(id, &APP_EVENTS, true)? {
            return Ok(Vec::new());
        }
        let rows = move_off::app_events(self.lease)?.ok_or(CANNOT)?;
        let mut keys = Vec::new();
        for row in rows.iter().filter(|row| row["botId"] == id) {
            let on = row["enabled"] == true;
            if on && !move_off::app_event_switches(self.lease, row, false)? {
                return Err(CANNOT);
            }
            keys.push((format!("app-event:{}", text(row, "id")), on));
        }
        Ok(keys)
    }

    /// Whether this bot has waits to cancel. It stops the move, before anything is written, where they cannot be here.
    fn waits_of(&self, id: &str) -> Step<bool> {
        const CANNOT: Stop = Stop::Cannot("This bot's waits cannot be cancelled by this server.");
        if !self.names(id, &WAITS, false)? {
            return Ok(false);
        }
        let rows = move_off::waits(self.lease)?.ok_or(CANNOT)?;
        let mine: Vec<&Value> = rows.iter().filter(|row| row["botId"] == id).collect();
        if !move_off::waits_cancel(self.workspace, &mine) {
            return Err(CANNOT);
        }
        Ok(!mine.is_empty())
    }

    fn cancel_waits(&self, id: &str) -> Step<()> {
        if !move_off::cancel_waits(self.workspace, self.lease, &|wait| wait["botId"] == id)? {
            return Err(Stop::Cannot(
                "This bot's waits cannot be cancelled by this server.",
            ));
        }
        Ok(())
    }

    /// Whether every app event the hold switched off can be switched on again here, so none is dropped unswitched.
    fn ready(&self, held: Option<&Value>) -> Step<bool> {
        let Some(held) = held else { return Ok(false) };
        let kept: Vec<&str> = held_keys(held)
            .iter()
            .filter_map(|key| key.as_str()?.strip_prefix("app-event:"))
            .collect();
        if kept.is_empty() {
            return Ok(true);
        }
        let Some(rows) = move_off::app_events(self.lease)? else {
            return Ok(false);
        };
        for row in rows.iter().filter(|row| kept.contains(&text(row, "id"))) {
            if !move_off::app_event_switches(self.lease, row, true)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Switches one kept key; a key of another kind is not this server's to switch.
    fn switch(&self, key: &str, on: bool) -> Step<()> {
        const CANNOT: Stop =
            Stop::Cannot("This bot's routines or webhooks could not be switched here.");
        if let Some(id) = key.strip_prefix("app-event:") {
            return if move_off::switch_app_event(self.lease, id, on)? {
                Ok(())
            } else {
                Err(CANNOT)
            };
        }
        if !(key.starts_with("routine:") || key.starts_with("webhook:")) {
            return Ok(());
        }
        match automations::switch(self.lease, key, on)? {
            Switched::Done => Ok(()),
            Switched::Passed(message) => Err(Stop::Passed(message)),
            Switched::Cannot => Err(CANNOT),
        }
    }

    fn mounted(&self, bot: &str) -> Step<Mounted> {
        let root = self.lease.open_root()?;
        let bytes = crate::workspace::provider_settings::read_config(&root)?;
        Ok(move_mcp::mounted(
            &parse::<Value>(&bytes).unwrap_or(Value::Null),
            bot,
        ))
    }

    /// Takes the command servers it did not use before off the bot's own list.
    fn switch_off_servers(&self, bot: &Value, off: &[&str]) -> Step<()> {
        if off.is_empty() {
            return Ok(());
        }
        let here = self.mounted(text(bot, "id"))?;
        let kept = move_mcp::without_servers(&here, bot, off);
        self.patch(bot, vec![("mcpServers", Some(kept))])?;
        Ok(())
    }

    pub(super) fn one_owner(&self) -> io::Result<bool> {
        own_home::one_owner(&self.lease.open_root()?)
    }

    pub(super) fn owns(&self, email: Option<&str>) -> io::Result<bool> {
        own_home::owns(&self.lease.open_root()?, email)
    }

    pub(super) fn takes_move(&self) -> io::Result<bool> {
        own_home::takes_move(&self.lease.open_root()?, self.now)
    }

    fn busy(&self, id: &str) -> bool {
        let state = self.workspace.state.lock().expect("workspace lock");
        let in_bots = state.snapshot["bots"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|bot| bot["id"] == id && bot["busy"] == true);
        in_bots
            || state.snapshot["groups"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|group| group["busyBotId"] == id)
    }

    pub(super) fn state(&self, id: &str) -> io::Result<Option<Value>> {
        let Some(bot) = self.bot(id)? else {
            return Ok(None);
        };
        let held = held_of(&bot);
        Ok(Some(json!({
            "movedTo": held.cloned().unwrap_or(Value::Null),
            "holding": holding(held, self.now),
            "arrived": self.arrival(id)?,
        })))
    }

    pub(super) fn is_holding(&self, id: &str) -> bool {
        self.bot(id)
            .ok()
            .flatten()
            .is_some_and(|bot| holding(held_of(&bot), self.now))
    }

    pub(super) fn hold(&self, id: &str, team: &Place, back: bool) -> Step<Held> {
        let Some(mut bot) = self.bot(id)? else {
            return Ok(Held::Refused {
                error: "This bot is no longer here.".into(),
                here: false,
            });
        };
        let name = text(&bot, "name").to_owned();
        if truthy(bot.get("defaultBot")) {
            return Ok(Held::Refused {
                error: format!("{name} stays here: everyone on a team gets their own."),
                here: false,
            });
        }
        if team.id == self.self_team {
            return Ok(Held::Refused {
                error: "A bot does not move to the place it is in.".into(),
                here: false,
            });
        }
        if lapsed(held_of(&bot), self.now) && self.ready(held_of(&bot))? {
            self.release(id)?.ok();
            bot = self.bot(id)?.unwrap_or(bot);
        }
        let held = held_of(&bot).cloned();
        if back {
            return self.hold_returning(&bot, held.as_ref(), team);
        }
        let stuck = |error: String| Ok(Held::Refused { error, here: false });
        if let Some(held) = &held {
            if truthy(held.get("back")) {
                return stuck(refusal(&bot));
            }
            if held["state"] == "moved" {
                return if held["team"]["id"] == team.id.as_str() {
                    Ok(Held::Moved(held.clone()))
                } else {
                    stuck(refusal(&bot))
                };
            }
            if held["team"]["id"] != team.id.as_str() {
                return stuck(refusal(&bot));
            }
        } else if self.busy(id) {
            return Ok(Held::Busy(name));
        }
        let events = self.events_of(id)?;
        let waiting = self.waits_of(id)?;
        // A store this server cannot load only stops a bot it names.
        let stores = if self.names(id, &[&ROUTINES[..], &WEBHOOKS].concat(), true)? {
            let read = automations::read(&self.lease.open_root()?)?;
            Some(read.ok_or(Stop::Cannot(
                "This bot's automations could not be read here.",
            ))?)
        } else {
            None
        };
        let mut off = held.as_ref().map(held_keys).unwrap_or_default().to_vec();
        let at = held
            .as_ref()
            .map_or(Value::from(self.now), |held| held["at"].clone());
        let mut next = json!({"team": place_json(team), "state": "moving", "at": at, "held": off});
        self.set(&bot, Some(next.clone()), &[])?;
        let keys = stores.iter().flat_map(|held| automations::of_bot(held, id));
        for (key, on) in keys.chain(events) {
            if !on {
                continue;
            }
            if !off.iter().any(|kept| kept == key.as_str()) {
                off.push(Value::from(key.as_str()));
            }
            next["held"] = Value::Array(off.clone());
            self.set(&bot, Some(next.clone()), &[])?;
            self.switch(&key, false)?;
        }
        if waiting {
            self.cancel_waits(id)?;
        }
        Ok(Held::Moved(next))
    }

    fn hold_returning(&self, bot: &Value, held: Option<&Value>, team: &Place) -> Step<Held> {
        let stuck = |error: String| Ok(Held::Refused { error, here: false });
        let Some(held) = held else {
            return Ok(Held::Refused {
                error: format!("{} is already here.", text(bot, "name")),
                here: true,
            });
        };
        if truthy(held.get("back")) {
            return if held["team"]["id"] == team.id.as_str() {
                Ok(Held::Moved(held.clone()))
            } else {
                stuck(refusal(bot))
            };
        }
        if held["state"] != "moved" || held["team"]["id"] != team.id.as_str() {
            return stuck(refusal(bot));
        }
        let mut next = without(held, &["lapseAt"]);
        next.insert("state".into(), json!("moving"));
        next.insert("at".into(), json!(self.now));
        next.insert("back".into(), json!(true));
        if held.get("had").is_none_or(Value::is_null) {
            let mcp = bot
                .get("mcpServers")
                .filter(|list| truthy(Some(list)))
                .cloned();
            next.insert("had".into(), json!({"mcp": mcp.unwrap_or(Value::Null)}));
        }
        let next = Value::Object(next);
        self.set(bot, Some(next.clone()), &[("hidden", Some(json!(true)))])?;
        Ok(Held::Moved(next))
    }

    pub(super) fn release(&self, id: &str) -> Step<Refusal<()>> {
        let Some(bot) = self.bot(id)? else {
            return Ok(Ok(()));
        };
        let Some(held) = held_of(&bot) else {
            return Ok(Ok(()));
        };
        if held["state"] == "moved" {
            return Ok(Err(refusal(&bot)));
        }
        if truthy(held.get("back")) {
            let mut kept = without(held, &["back", "arrival", "archived", "lapseAt"]);
            kept.insert("state".into(), json!("moved"));
            self.set(
                &bot,
                Some(Value::Object(kept)),
                &[("hidden", Some(json!(true)))],
            )?;
        } else {
            if !self.ready(Some(held))? {
                return Err(Stop::Cannot(
                    "This bot's app events were switched off for the move, and this server cannot switch them back on.",
                ));
            }
            for key in held_keys(held) {
                self.switch(key.as_str().unwrap_or_default(), true)?;
            }
            self.set(&bot, None, &[])?;
        }
        Ok(Ok(()))
    }

    pub(super) fn moved(&self, id: &str, team: &Place) -> Step<Refusal<Value>> {
        let nothing = || Ok(Err("This bot is not moving to that team.".to_owned()));
        let Some(bot) = self.bot(id)? else {
            return nothing();
        };
        let Some(held) = held_of(&bot).cloned() else {
            return nothing();
        };
        if truthy(held.get("back"))
            || held["team"]["id"] != team.id.as_str()
            || lapsed(Some(&held), self.now)
        {
            return nothing();
        }
        if team.id.starts_with("computer-") {
            return Err(Stop::Cannot(
                "What My Cloud keeps of the person's logins and secrets is not known here.",
            ));
        }
        if held["state"] != "moved" {
            let waiting = self.waits_of(id)?;
            if personal_team(&team.id) {
                self.leave_rooms(id)?;
            } else if self.names(id, &ROUTINES, false)?
                && matches!(
                    automations::remove_for_bot(self.lease, id)?,
                    Switched::Cannot
                )
            {
                return Err(Stop::Cannot(
                    "This bot's routines could not be removed here.",
                ));
            }
            if waiting {
                self.cancel_waits(id)?;
            }
            let mut next = without(&held, &["lapseAt"]);
            next.insert("state".into(), json!("moved"));
            next.insert("at".into(), json!(self.now));
            self.set(
                &bot,
                Some(Value::Object(next)),
                &[("hidden", Some(json!(true)))],
            )?;
        }
        let moved = self.bot(id)?.and_then(|bot| held_of(&bot).cloned());
        Ok(Ok(moved.unwrap_or(Value::Null)))
    }

    fn leave_rooms(&self, id: &str) -> Step<()> {
        let roster = self.roster()?;
        let gone = |member: &str| {
            member == id
                || roster
                    .iter()
                    .find(|bot| bot["id"] == member)
                    .is_some_and(|bot| held_of(bot).is_some() || truthy(bot.get("defaultBot")))
        };
        let mut changed = Vec::new();
        {
            let state = self.workspace.state.lock().expect("workspace lock");
            for group in state.snapshot["groups"].as_array().into_iter().flatten() {
                let mut room = group.clone();
                if registry::leave_room(&mut room, id, gone) {
                    changed.push(room);
                }
            }
        }
        if changed.is_empty() {
            return Ok(());
        }
        registry::leave_rooms(self.lease, id, gone)?;
        let mut state = self.workspace.state.lock().expect("workspace lock");
        for room in changed {
            let at = state.snapshot["groups"]
                .as_array()
                .and_then(|groups| groups.iter().position(|group| group["id"] == room["id"]));
            if let Some(at) = at {
                let shown = &mut state.snapshot["groups"].as_array_mut().expect("rooms")[at];
                registry::leave_room(shown, id, gone);
                let group = shown.clone();
                self.workspace
                    .publish_frame(&mut state, "group", json!({"group": group}));
            }
        }
        Ok(())
    }

    pub(super) fn arrived(&self, id: &str, team: &Place, on: &[String]) -> Step<Refusal<Value>> {
        let Some(bot) = self.bot(id)? else {
            return Ok(Err("This bot is no longer here.".into()));
        };
        let held = held_of(&bot).cloned();
        let kept = self.arrival(id)?;
        let from_here = |facts: &Value| facts["from"]["id"] == team.id.as_str();
        let Some(held) = held else {
            return Ok(match kept {
                Some(facts) if from_here(&facts) => Ok(facts),
                _ => Err("This bot is not coming here.".into()),
            });
        };
        if !truthy(held.get("back"))
            || held["team"]["id"] != team.id.as_str()
            || lapsed(Some(&held), self.now)
        {
            return Ok(Err("This bot is not coming here from there.".into()));
        }
        let facts = match kept {
            Some(facts) if from_here(&facts) && facts["hold"] == held["at"] => facts,
            _ => {
                let facts = self.arrival_facts(&bot, &held, on)?;
                self.keep_arrival(id, &facts)?;
                facts
            }
        };
        if ["webhooks", "appEvents"].iter().any(|list| {
            facts["on"][*list]
                .as_array()
                .is_none_or(|list| !list.is_empty())
        }) {
            return Err(Stop::Cannot(
                "This bot has webhooks or app events that only the app's server can switch on.",
            ));
        }
        let off: Vec<&str> = facts["offHere"]["mcpServers"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        self.switch_off_servers(&bot, &off)?;
        for routine in facts["on"]["routines"].as_array().into_iter().flatten() {
            self.switch(&format!("routine:{}", text(routine, "id")), true)?;
        }
        let hidden = held
            .get("archived")
            .filter(|flag| !flag.is_null())
            .cloned()
            .unwrap_or(json!(false));
        self.set(&bot, None, &[("hidden", Some(hidden))])?;
        Ok(Ok(facts))
    }

    /// The entries of one automation kind that this bot had on where it came from (`on`), by id and name.
    fn named(
        &self,
        files: &[&str; 2],
        list: &str,
        kind: &str,
        bot: &str,
        on: &[String],
    ) -> Step<Vec<Value>> {
        let root = self.lease.open_root()?;
        let unreadable = || Stop::Cannot("This bot's automations could not be read here.");
        let mut named = Vec::new();
        for name in files {
            let bytes = match folder::read(&root, *name, MAX_AUTOMATION_BYTES) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            let file: Value = parse(&bytes).map_err(|_| unreadable())?;
            for row in file[list].as_array().into_iter().flatten() {
                if row["botId"] != bot {
                    continue;
                }
                let (Some(id), Some(label)) = (row["id"].as_str(), row["name"].as_str()) else {
                    return Err(unreadable());
                };
                if on.iter().any(|key| {
                    key.strip_prefix(kind)
                        .and_then(|rest| rest.strip_prefix(':'))
                        == Some(id)
                }) {
                    named.push(json!({"id": id, "name": label}));
                }
            }
        }
        Ok(named)
    }

    fn arrival_facts(&self, bot: &Value, held: &Value, on: &[String]) -> Step<Value> {
        let id = text(bot, "id");
        let routines = self.named(&ROUTINES, "routines", "routine", id, on)?;
        if !routines.is_empty() && automations::read(&self.lease.open_root()?)?.is_none() {
            return Err(Stop::Cannot(
                "This bot's routines or webhooks could not be switched here.",
            ));
        }
        let webhooks = self.named(&WEBHOOKS, "webhooks", "webhook", id, on)?;
        let app_events = self.named(&APP_EVENTS, "triggers", "app-event", id, on)?;
        let mcp = match held.get("had").filter(|_| truthy(held.get("had"))) {
            Some(had) => move_mcp::new_command_servers(&self.mounted(id)?, bot, had),
            None => Vec::new(),
        };
        Ok(json!({
            "v": 1, "from": held["team"], "hold": held["at"], "at": self.now, "place": "computer",
            "on": {"routines": routines, "webhooks": [], "appEvents": []},
            "offHere": {"webhooks": webhooks, "appEvents": app_events, "mcpServers": mcp},
        }))
    }

    pub(super) fn back(&self, id: &str, team: &Place) -> Step<Refusal<()>> {
        let Some(bot) = self.bot(id)? else {
            return Ok(Ok(()));
        };
        let Some(held) = held_of(&bot) else {
            return Ok(Ok(()));
        };
        if !personal_team(text(&held["team"], "id")) || held["team"]["id"] != team.id.as_str() {
            return Ok(Err(refusal(&bot)));
        }
        if truthy(held.get("had")) {
            let off =
                move_mcp::new_command_servers(&self.mounted(text(&bot, "id"))?, &bot, &held["had"]);
            self.switch_off_servers(&bot, &off.iter().map(String::as_str).collect::<Vec<_>>())?;
        }
        self.set(&bot, None, &[("hidden", Some(json!(false)))])?;
        Ok(Ok(()))
    }

    pub(super) fn repoint(&self, id: &str, from: &str, team: &Place) -> Step<Refusal<Value>> {
        let Some(bot) = self.bot(id)? else {
            return Ok(Err("This bot is no longer here.".into()));
        };
        let name = text(&bot, "name");
        let Some(held) =
            held_of(&bot).filter(|held| held["state"] == "moved" && !truthy(held.get("back")))
        else {
            return Ok(Err(format!(
                "{name} is not a line that says where it lives."
            )));
        };
        if !personal_team(text(&held["team"], "id"))
            || !personal_team(&team.id)
            || team.id == self.self_team
        {
            return Ok(Err(
                "A line is pointed only at another place of your own.".into()
            ));
        }
        if held["team"]["id"] == team.id.as_str() {
            return Ok(Ok(held.clone()));
        }
        if held["team"]["id"] != from {
            return Ok(Err(refusal(&bot)));
        }
        let mut next = held.clone();
        next["team"] = place_json(team);
        self.set(&bot, Some(next.clone()), &[])?;
        Ok(Ok(next))
    }

    /// Lapsing holds not renewed in time let their bots go on, as a stopped move does.
    pub(super) fn sweep(&self) -> Step<()> {
        for bot in self.roster()? {
            let held = held_of(&bot);
            if lapsed(held, self.now) && self.ready(held)? {
                self.release(text(&bot, "id"))?.ok();
            }
        }
        Ok(())
    }
}

fn names_bot(rows: &Value, id: &str, enabled_only: bool) -> bool {
    match rows {
        Value::Array(rows) => rows.iter().any(|row| names_bot(row, id, enabled_only)),
        Value::Object(fields) => {
            (fields.get("botId").is_some_and(|bot| bot == id)
                && !(enabled_only && fields.get("enabled") == Some(&Value::Bool(false))))
                || fields.iter().any(|(key, row)| {
                    !HISTORY_ROWS.contains(&key.as_str()) && names_bot(row, id, enabled_only)
                })
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hold_lapses_only_while_moving_and_only_with_a_time() {
        let at = |hold: Value| lapsed(Some(&hold), 100);
        assert!(at(json!({"state": "moving", "lapseAt": 100})));
        assert!(at(json!({"state": "moving", "lapseAt": null})));
        assert!(!at(json!({"state": "moving", "lapseAt": 101})));
        assert!(!at(json!({"state": "moving"})));
        assert!(!at(json!({"state": "moved", "lapseAt": 1})));
        assert!(holding(Some(&json!({"state": "moved"})), 100));
        assert!(!holding(
            Some(&json!({"state": "moving", "lapseAt": 1})),
            100
        ));
        assert!(!holding(None, 100));
    }

    #[test]
    fn no_turn_starts_in_a_folder_whose_bots_moved_away() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("bots.json"), r#"[{"id":"b","name":"Ada"}]"#).unwrap();
        let lease = WorkspaceLease::acquire(dir.path()).unwrap();
        assert_eq!(bot_turn_refusal(&lease, "b").unwrap(), None);
        std::fs::write(dir.path().join("moved.json"), r#"{"v":1,"place":"Desk"}"#).unwrap();
        assert_eq!(
            bot_turn_refusal(&lease, "b").unwrap().as_deref(),
            Some("This bot lives on Desk now.")
        );
    }

    #[test]
    fn a_moving_bot_says_where_it_is_going() {
        let bot = |held: Value| json!({"name": "Ada", "movedTo": held});
        let team = json!({"id": "t", "name": "Acme"});
        assert_eq!(
            turn_refusal(&bot(json!({"team": team, "state": "moving"}))).as_deref(),
            Some("Ada is moving to Acme. It's ready there in a moment.")
        );
        assert_eq!(
            turn_refusal(&bot(json!({"team": team, "state": "moved"}))).as_deref(),
            Some("Ada lives in Acme now.")
        );
        assert_eq!(
            turn_refusal(&bot(json!({"team": team, "state": "moving", "back": true}))).as_deref(),
            Some("Ada is coming here from Acme. It's ready here in a moment.")
        );
        assert_eq!(
            turn_refusal(&json!({"name": "Ada", "home": {"placeName": "Garage"}})).as_deref(),
            Some("Ada lives on Garage: its turns run there, not here.")
        );
        assert_eq!(turn_refusal(&json!({"name": "Ada"})), None);
    }

    #[test]
    fn automations_of_a_bot_are_found_but_not_their_history() {
        let rows = json!({"routines": [{"botId": "b", "enabled": true}, {"botId": "c"}],
            "runs": [{"botId": "d"}]});
        assert!(names_bot(&rows, "b", true));
        assert!(!names_bot(&rows, "d", true));
        assert!(!names_bot(
            &json!([{"botId": "b", "enabled": false}]),
            "b",
            true
        ));
        assert!(names_bot(
            &json!([{"botId": "b", "enabled": false}]),
            "b",
            false
        ));
    }
}
