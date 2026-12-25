//! What an engine's usage limit or sign-out holds, and which of the backups the person chose carries on meanwhile (pinned Node
//! server/host/limit-takeover.ts and server/limit-failover.ts). Nothing here reads a clock or a disk: the caller hands in the
//! time and the saved bytes, and writes what `text` gives back.
use serde_json::{Map, Value, json};
use std::collections::HashSet;

/// How long an engine is held after a refusal that named no reset.
pub const UNNAMED_LIMIT_MS: u64 = 60 * 60_000;
/// A model's own limit holds it at most this long before it is tried again, in case its window ended early.
pub const MODEL_HOLD_MS: u64 = 6 * 60 * 60_000;
const SIGNED_OUT_STRETCH_MS: u64 = 30 * 24 * 60 * 60_000;
const FAILOVERS_KEPT: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// The account on that engine.
    Engine,
    /// One model's own window.
    Model,
    /// One model's extra usage credits.
    Credits,
    SignedOut,
}

/// A model on an engine, by the ids a `ModelSelection` names.
pub fn named(selection: &Value) -> Option<(&str, &str)> {
    Some((
        selection["instanceId"].as_str()?,
        selection["model"].as_str()?,
    ))
}

fn same_model(a: &Value, b: &Value) -> bool {
    named(a).is_some() && named(a) == named(b)
}

/// `sameModelSelection`: its reasoning level and variant count too.
fn same_selection(a: &Value, b: &Value) -> bool {
    same_model(a, b) && a.get("effort") == b.get("effort") && a.get("variant") == b.get("variant")
}

fn model_key(instance: &str, model: &str) -> String {
    format!("{instance}\u{0}{model}")
}

/// Whole milliseconds of a saved time; a time Node wrote is a JSON number.
fn millis(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_f64().filter(|at| *at >= 0.0).map(|at| at as u64))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelHold {
    pub until: u64,
    pub resets_at: Option<u64>,
    pub scope: Scope,
    /// One refusal holds every id of one allowance, and a turn that works frees those ids and no others.
    refusal: String,
}

/// `limit-takeover-holds.json`.
#[derive(Debug, Default)]
pub struct Holds {
    models: Vec<(String, ModelHold)>,
    /// Each signed-out engine and when it last refused a turn for that.
    signed_out: Vec<(String, u64)>,
}

impl Holds {
    /// What a restart left held; a file that can't be read holds nothing.
    pub fn parse(bytes: &[u8], now: u64) -> Self {
        let saved: Value = crate::json_input::from_slice(bytes).unwrap_or(Value::Null);
        let models = saved["models"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(key, hold)| {
                let scope = match hold["scope"].as_str()? {
                    "model" => Scope::Model,
                    "credits" => Scope::Credits,
                    _ => return None,
                };
                let hold = ModelHold {
                    until: millis(&hold["until"])?,
                    resets_at: millis(&hold["resetsAt"]),
                    scope,
                    refusal: hold["refusal"]
                        .as_str()
                        .map_or_else(|| uuid::Uuid::new_v4().to_string(), str::to_owned),
                };
                Some((key.clone(), hold))
            })
            .collect();
        let signed_out = saved["signedOut"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(instance, at)| Some((instance.clone(), millis(at)?)))
            .filter(|(_, at)| *at > now.saturating_sub(SIGNED_OUT_STRETCH_MS))
            .collect();
        let mut holds = Self { models, signed_out };
        holds.prune(now);
        holds
    }

    pub fn text(&self) -> String {
        let models: Map<String, Value> = self
            .models
            .iter()
            .map(|(key, hold)| {
                let mut saved = json!({ "until": hold.until });
                if let Some(at) = hold.resets_at {
                    saved["resetsAt"] = json!(at);
                }
                saved["scope"] = json!(if hold.scope == Scope::Credits {
                    "credits"
                } else {
                    "model"
                });
                saved["refusal"] = json!(hold.refusal);
                (key.clone(), saved)
            })
            .collect();
        let signed_out: Map<String, Value> = self
            .signed_out
            .iter()
            .map(|(instance, at)| (instance.clone(), json!(at)))
            .collect();
        json!({ "models": models, "signedOut": signed_out }).to_string()
    }

    /// Drops a hold that ran out, unless another id of its refusal is still held: a turn that works on the id that ran out
    /// still knows the refusal that frees its siblings.
    fn prune(&mut self, now: u64) {
        let live: HashSet<String> = self
            .models
            .iter()
            .filter(|(_, hold)| hold.until > now)
            .map(|(_, hold)| hold.refusal.clone())
            .collect();
        self.models
            .retain(|(_, hold)| hold.until > now || live.contains(&hold.refusal));
    }

    fn entry(&self, key: &str) -> Option<&ModelHold> {
        self.models
            .iter()
            .find(|(held, _)| held == key)
            .map(|(_, hold)| hold)
    }

    /// This model alone, held by its own limit.
    pub fn model(&self, instance: &str, model: &str, now: u64) -> Option<&ModelHold> {
        self.entry(&model_key(instance, model))
            .filter(|hold| hold.until > now)
    }

    /// A model's own limit refused a turn: every id of that allowance is held until the reset it named, an hour when it named
    /// none, and at most `MODEL_HOLD_MS`.
    pub fn hold_models(
        &mut self,
        instance: &str,
        models: &[&str],
        scope: Scope,
        resets_at: Option<u64>,
        now: u64,
    ) {
        let named = resets_at.filter(|at| *at > now);
        self.prune(now);
        let keys: Vec<String> = models
            .iter()
            .map(|model| model_key(instance, model))
            .collect();
        let refusal = keys
            .iter()
            .find_map(|key| self.entry(key).map(|hold| hold.refusal.clone()))
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        for key in keys {
            let before = self.entry(&key).filter(|hold| hold.until > now);
            // A refusal that names no reset never shortens one that an earlier refusal named.
            let hold = match (
                named,
                before.and_then(|hold| Some((hold.until, hold.resets_at?))),
            ) {
                (None, Some((until, reset))) => ModelHold {
                    until: until.max(reset.min(now + UNNAMED_LIMIT_MS)),
                    resets_at: Some(reset),
                    scope,
                    refusal: refusal.clone(),
                },
                _ => ModelHold {
                    until: named
                        .unwrap_or(now + UNNAMED_LIMIT_MS)
                        .min(now + MODEL_HOLD_MS),
                    resets_at: named,
                    scope,
                    refusal: refusal.clone(),
                },
            };
            match self.models.iter_mut().find(|(held, _)| *held == key) {
                Some((_, kept)) => *kept = hold,
                None => self.models.push((key, hold)),
            }
        }
    }

    /// The engine refused a turn because it is signed out; whether that is news.
    pub fn note_signed_out(&mut self, instance: &str, now: u64) -> bool {
        match self.signed_out.iter_mut().find(|(id, _)| id == instance) {
            Some((_, at)) => {
                *at = now;
                false
            }
            None => {
                self.signed_out.push((instance.to_owned(), now));
                true
            }
        }
    }

    /// A new turn on this engine goes elsewhere: it refused a sign-in within the hour, or its status says it is still signed out.
    pub fn signed_out(&self, instance: &str, signed_out_now: bool, now: u64) -> bool {
        self.signed_out
            .iter()
            .any(|(id, at)| id == instance && (now < at + UNNAMED_LIMIT_MS || signed_out_now))
    }

    /// Whether a conversation moved off this engine waits: until it is signed in again or a turn on it works.
    pub fn still_signed_out(&self, instance: &str) -> bool {
        self.signed_out.iter().any(|(id, _)| id == instance)
    }

    /// Whether it was held as signed out until now.
    pub fn signed_in(&mut self, instance: &str) -> bool {
        let before = self.signed_out.len();
        self.signed_out.retain(|(id, _)| id != instance);
        self.signed_out.len() != before
    }

    /// A turn on this model worked: every id its refusal held is free, and so is a sign-out. The models freed, for the
    /// conversations that wait on them.
    pub fn worked(&mut self, instance: &str, model: &str) -> Vec<(String, String)> {
        self.signed_in(instance);
        let Some(refusal) = self
            .entry(&model_key(instance, model))
            .map(|hold| hold.refusal.clone())
        else {
            return Vec::new();
        };
        let mut freed = Vec::new();
        self.models.retain(|(key, hold)| {
            if hold.refusal != refusal {
                return true;
            }
            freed.extend(
                key.split_once('\u{0}')
                    .map(|(instance, model)| (instance.to_owned(), model.to_owned())),
            );
            false
        });
        freed
    }
}

/// An engine as a backup is weighed against it.
#[derive(Debug, Clone, Default)]
pub struct Engine {
    pub instance: String,
    pub driver: String,
    /// It can start a turn now: switched on, installed, signed in.
    pub ready: bool,
    /// Its account is held by a usage limit.
    pub limited: bool,
    pub signed_out_now: bool,
    /// It bills each use (a key, as its access or in its environment) instead of drawing on a plan's limit.
    pub bills_each_use: bool,
    /// It works in the bot's folder with its tools. A conversation never moves between one that does and one that does not.
    pub works_in_folder: bool,
    pub default_model: String,
    pub models: Vec<String>,
}

/// `billsEachUse` of an engine's saved settings.
pub fn bills_each_use(config: &Value) -> bool {
    config["access"] == "api"
        || [
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "OPENAI_API_KEY",
            "CODEX_API_KEY",
            "XAI_API_KEY",
        ]
        .iter()
        .any(|key| {
            config["environment"][key]
                .as_str()
                .is_some_and(|value| !crate::js_data::trim(value).is_empty())
        })
}

/// Whether `to` may take a turn that `from`'s usage limit refused. Never another sign-in to the same plan: rotating accounts to
/// get past a provider's limit breaks its terms and can get the accounts closed.
fn may_carry_a_limit(from: &Engine, to: &Engine) -> bool {
    let same_plan = from.driver == to.driver
        && [
            "claudeAgent",
            "codex",
            "grokBuild",
            "grokAgent",
            "antigravityAgent",
        ]
        .contains(&from.driver.as_str());
    !same_plan || (to.driver != "antigravityAgent" && (to.bills_each_use || from.bills_each_use))
}

/// The backups that may carry on while `from` is held, best first: the person's own picks in their order, then for one model's
/// limit the same engine's default model. A bot with no backup chosen gets none.
pub fn backups(
    engines: &[Engine],
    holds: &Holds,
    from: &Value,
    scope: Scope,
    chosen: &[Value],
    now: u64,
) -> Vec<Value> {
    let Some((held, _)) = named(from) else {
        return Vec::new();
    };
    let Some(current) = engines.iter().find(|engine| engine.instance == held) else {
        return Vec::new();
    };
    let own_model = matches!(scope, Scope::Model | Scope::Credits);
    let fallback = (own_model && !chosen.is_empty())
        .then(|| json!({ "instanceId": current.instance, "model": current.default_model }));
    let mut out: Vec<Value> = Vec::new();
    for pick in chosen.iter().chain(&fallback) {
        let Some((instance, model)) = named(pick) else {
            continue;
        };
        if same_model(pick, from) || out.iter().any(|known| same_model(known, pick)) {
            continue;
        }
        let Some(engine) = engines.iter().find(|engine| engine.instance == instance) else {
            continue;
        };
        let elsewhere = engine.instance != current.instance;
        let usable = engine.ready
            && !engine.limited
            && holds.model(instance, model, now).is_none()
            && (engine.default_model == model || engine.models.iter().any(|id| id == model))
            && if elsewhere {
                engine.works_in_folder == current.works_in_folder
                    && !holds.signed_out(instance, engine.signed_out_now, now)
                    && (scope == Scope::SignedOut || may_carry_a_limit(current, engine))
            } else {
                own_model
            };
        if usable {
            out.push(pick.clone());
        }
    }
    out
}

/// Every backup a held bot may be moved to: its own list, then the installation's one while Automatic recovery is on. A
/// signed-out engine's turns go to the installation's only when the bot has no list.
pub fn chosen(bot: &Value, recovery: &Value, scope: Scope) -> Vec<Value> {
    let mut list = bot["fallback"].as_array().cloned().unwrap_or_default();
    if recovery["enabled"] == true
        && recovery["backup"].is_object()
        && (scope != Scope::SignedOut || list.is_empty())
    {
        list.push(recovery["backup"].clone());
    }
    list
}

/// `limit-failovers.json`: each conversation that runs on a backup, and what its own engine waits for.
#[derive(Debug, Default)]
pub struct Failovers(Vec<Value>);

/// What `restore` found for a conversation.
#[derive(Debug, PartialEq)]
pub enum Restore {
    /// It isn't on a backup, or its own engine is still held.
    Stay,
    /// The person moved it to another model since, so the row is over.
    Forget,
    /// Its own engine works again: the selection to go back to, and whether it had been signed out.
    Back { to: Value, signed_out: bool },
}

impl Failovers {
    pub fn parse(bytes: &[u8]) -> Self {
        let rows: Value = crate::json_input::from_slice(bytes).unwrap_or(Value::Null);
        let text = |value: &Value| value.is_string();
        Self(
            rows.as_array()
                .into_iter()
                .flatten()
                .filter(|row| {
                    text(&row["botId"])
                        && text(&row["threadId"])
                        && text(&row["from"]["instanceId"])
                        && text(&row["to"]["instanceId"])
                        && row
                            .get("resetsAt")
                            .is_some_and(|at| at.is_null() || at.is_number())
                        && row["at"].is_number()
                        && row.get("why").is_none_or(|why| why == "signed-out")
                        && row.get("meter").is_none_or(|meter| meter == true)
                })
                .cloned()
                .collect(),
        )
    }

    pub fn text(&self) -> String {
        serde_json::to_string_pretty(&self.0).expect("plain JSON")
    }

    fn row(&self, thread: &str) -> Option<&Value> {
        self.0.iter().find(|row| row["threadId"] == thread)
    }

    /// A conversation moved from `from` to `to`. A second move keeps the engine the conversation started on, with the reason
    /// and the reset that engine has to clear.
    pub fn record(
        &mut self,
        (bot, thread): (&str, &str),
        from: &Value,
        to: &Value,
        scope: Scope,
        resets_at: Option<u64>,
        now: u64,
    ) {
        let earlier = self
            .row(thread)
            .filter(|row| same_selection(&row["to"], from))
            .cloned();
        let mut row = json!({
            "botId": bot, "threadId": thread, "from": from, "to": to,
            "resetsAt": resets_at.filter(|at| *at > now), "at": now,
        });
        if scope == Scope::SignedOut {
            row["why"] = json!("signed-out");
        }
        if let Some(earlier) = earlier {
            for key in ["from", "resetsAt", "at"] {
                row[key] = earlier[key].clone();
            }
            let fields = row.as_object_mut().expect("row");
            fields.shift_remove("why");
            for key in ["why", "meter"] {
                if let Some(kept) = earlier.get(key) {
                    fields.insert(key.to_owned(), kept.clone());
                }
            }
        }
        self.forget(thread);
        self.0.push(row);
        let extra = self.0.len().saturating_sub(FAILOVERS_KEPT);
        self.0.drain(..extra);
    }

    pub fn forget(&mut self, thread: &str) -> bool {
        let before = self.0.len();
        self.0.retain(|row| row["threadId"] != thread);
        self.0.len() != before
    }

    /// Before a turn: whether a conversation on a backup goes back to its own engine. `limited`: that engine's account is held
    /// now.
    pub fn restore(
        &self,
        (bot, thread): (&str, &str),
        current: Option<&Value>,
        holds: &Holds,
        limited: impl Fn(&str) -> bool,
        now: u64,
    ) -> Restore {
        let Some(row) = self.row(thread).filter(|row| row["botId"] == bot) else {
            return Restore::Stay;
        };
        if !current.is_some_and(|current| same_selection(current, &row["to"])) {
            return Restore::Forget;
        }
        let instance = row["from"]["instanceId"].as_str().unwrap_or_default();
        let model = row["from"]["model"].as_str().unwrap_or_default();
        let signed_out = row["why"] == "signed-out";
        let at = millis(&row["at"]).unwrap_or(0);
        let wait = if signed_out || row["meter"] == true {
            at
        } else {
            millis(&row["resetsAt"]).unwrap_or(at + UNNAMED_LIMIT_MS)
        };
        let held = if signed_out {
            holds.still_signed_out(instance)
        } else {
            holds.model(instance, model, now).is_some()
        };
        if wait > now || limited(instance) || held {
            return Restore::Stay;
        }
        Restore::Back {
            to: row["from"].clone(),
            signed_out,
        }
    }

    /// A model's hold ended before its reset, because a turn on it worked: conversations that wait on it go back at their next
    /// turn. Whether any did wait.
    pub fn released(&mut self, instance: &str, model: &str, now: u64) -> bool {
        let mut changed = false;
        for row in &mut self.0 {
            if row["from"]["instanceId"] != instance
                || row["from"]["model"] != model
                || row["why"] == "signed-out"
                || row["meter"] == true
            {
                continue;
            }
            let wait = millis(&row["resetsAt"])
                .unwrap_or(millis(&row["at"]).unwrap_or(0) + UNNAMED_LIMIT_MS);
            if wait > now {
                row["resetsAt"] = json!(now);
                changed = true;
            }
        }
        changed
    }
}

/// The line a conversation shows when a backup takes its turn. `clock`: when the limit resets, as the person reads it.
pub fn took_over(from: &str, to: &str, scope: Scope, clock: Option<&str>) -> String {
    if scope == Scope::SignedOut {
        return format!("{from} is signed out, so {to} took over.");
    }
    let resets = clock.map_or_else(String::new, |clock| format!(" (resets {clock})"));
    format!("{from} hit its limit{resets}, so {to} took over.")
}

pub fn back_on(engine: &str, signed_out: bool) -> String {
    if signed_out {
        format!("{engine} is signed in again, so this conversation is back on {engine}.")
    } else {
        format!("{engine}'s limit has reset, so this conversation is back on {engine}.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: u64 = 60 * 60_000;
    const NOW: u64 = 1_000 * HOUR;

    fn pick(instance: &str, model: &str) -> Value {
        json!({ "instanceId": instance, "model": model })
    }

    fn engine(instance: &str, driver: &str) -> Engine {
        Engine {
            instance: instance.into(),
            driver: driver.into(),
            ready: true,
            works_in_folder: true,
            default_model: "base".into(),
            models: vec!["base".into(), "big".into()],
            ..Engine::default()
        }
    }

    #[test]
    fn one_refusal_holds_an_allowance_and_a_turn_that_works_frees_it_whole() {
        let mut holds = Holds::default();
        holds.hold_models(
            "c",
            &["big", "alias"],
            Scope::Model,
            Some(NOW + 9 * HOUR),
            NOW,
        );
        holds.hold_models("c", &["other"], Scope::Credits, None, NOW);
        assert_eq!(holds.model("c", "big", NOW).unwrap().until, NOW + 6 * HOUR);
        assert!(holds.model("c", "other", NOW + HOUR).is_none());
        // Later words with no reset keep the one that was named.
        holds.hold_models("c", &["big"], Scope::Model, None, NOW + HOUR - 1);
        assert_eq!(
            holds.model("c", "big", NOW + HOUR).unwrap().resets_at,
            Some(NOW + 9 * HOUR)
        );
        let mut again = Holds::parse(holds.text().as_bytes(), NOW + 1);
        assert_eq!(again.models, holds.models);
        assert_eq!(again.worked("c", "alias").len(), 2);
        assert!(again.model("c", "big", NOW + 1).is_none());
        assert!(again.model("c", "other", NOW + 1).is_some());
    }

    #[test]
    fn a_plans_other_sign_in_stands_in_for_a_sign_out_and_never_for_a_limit() {
        let mut engines = vec![engine("a", "codex"), engine("b", "codex")];
        let holds = Holds::default();
        let chosen = [pick("b", "base")];
        let weigh = |engines: &[Engine], scope| {
            backups(engines, &holds, &pick("a", "base"), scope, &chosen, NOW)
        };
        assert!(weigh(&engines, Scope::Engine).is_empty());
        assert_eq!(weigh(&engines, Scope::SignedOut), chosen);
        engines[1].bills_each_use = true;
        assert_eq!(weigh(&engines, Scope::Engine), chosen);
    }

    #[test]
    fn only_a_backup_the_person_chose_and_that_can_work_carries_on() {
        let mut engines = vec![engine("a", "codex"), engine("g", "geminiAgent")];
        let mut holds = Holds::default();
        let from = pick("a", "big");
        let to = [pick("g", "big")];
        assert!(backups(&engines, &holds, &from, Scope::Model, &[], NOW).is_empty());
        assert_eq!(
            backups(&engines, &holds, &from, Scope::Model, &to, NOW),
            [to[0].clone(), pick("a", "base")]
        );
        assert_eq!(
            backups(&engines, &holds, &from, Scope::Engine, &to, NOW),
            to
        );
        assert!(
            backups(
                &engines,
                &holds,
                &from,
                Scope::Engine,
                &[pick("g", "gone")],
                NOW
            )
            .is_empty()
        );
        holds.note_signed_out("g", NOW);
        assert!(backups(&engines, &holds, &from, Scope::Engine, &to, NOW).is_empty());
        assert!(holds.signed_in("g"));
        engines[1].works_in_folder = false;
        assert!(backups(&engines, &holds, &from, Scope::Engine, &to, NOW).is_empty());
    }

    #[test]
    fn a_conversation_goes_back_to_the_engine_it_started_on() {
        let (a, b, c) = (pick("a", "x"), pick("b", "x"), pick("c", "x"));
        let at = ("bot", "t");
        let mut rows = Failovers::default();
        rows.record(at, &a, &b, Scope::Engine, Some(NOW + HOUR), NOW);
        rows.record(at, &b, &c, Scope::SignedOut, None, NOW + 1);
        let rows = Failovers::parse(rows.text().as_bytes());
        let holds = Holds::default();
        let free = |_: &str| false;
        assert_eq!(
            rows.restore(at, Some(&c), &holds, free, NOW + 2),
            Restore::Stay
        );
        assert_eq!(
            rows.restore(at, Some(&c), &holds, |_| true, NOW + 2 * HOUR),
            Restore::Stay
        );
        assert_eq!(
            rows.restore(at, Some(&c), &holds, free, NOW + 2 * HOUR),
            Restore::Back {
                to: a,
                signed_out: false
            }
        );
        assert_eq!(
            rows.restore(at, Some(&b), &holds, free, NOW + 2 * HOUR),
            Restore::Forget
        );
        assert_eq!(
            rows.restore(("other", "t"), Some(&c), &holds, free, NOW),
            Restore::Stay
        );
    }

    #[test]
    fn a_freed_model_ends_the_wait_of_the_conversations_moved_off_it() {
        let (a, b) = (pick("a", "x"), pick("b", "x"));
        let mut rows = Failovers::default();
        rows.record(("bot", "t"), &a, &b, Scope::Model, None, NOW);
        assert!(!rows.released("a", "y", NOW + 1));
        assert!(rows.released("a", "x", NOW + 1));
        assert!(matches!(
            rows.restore(
                ("bot", "t"),
                Some(&b),
                &Holds::default(),
                |_| false,
                NOW + 1
            ),
            Restore::Back { .. }
        ));
    }

    #[test]
    fn damaged_files_hold_nothing() {
        for bytes in [
            &b""[..],
            b"[]",
            b"{\"models\":[1],\"signedOut\":\"x\"}",
            b"\xff",
        ] {
            let holds = Holds::parse(bytes, NOW);
            assert!(holds.models.is_empty() && holds.signed_out.is_empty());
            assert!(Failovers::parse(bytes).0.is_empty());
        }
    }
}
