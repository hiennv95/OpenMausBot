//! The bot's side of running and changing Skill Burgers (`skill-burger/runs.ts` of pinned Node): the run and resume
//! behind the run_workflow tool, and the edit and its Undo behind workflow_edit. Each step shows in the chat as it starts and ends, and each run's outcome goes in the burger's
//! history.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::data::js_len;
use crate::skill_burger::edit::{EditUndo, apply_edit, parse_edit};
use crate::skill_burger::runner::{self, RunDeps, StepEvents, StepExecutors, Stop};
use crate::skill_burger::state::{RunHistory, RunStates};
use crate::skill_burger::store::{
    Refused, find_workflow_skill, replace_workflow_skill, workflow_skill_listed,
};
use crate::skills::library::Library;
use crate::skills::own::OwnSkills;

pub const RUN_PATH: &str = "/api/internal/skill-burgers/run";
pub const RESUME_PATH: &str = "/api/internal/skill-burgers/resume";
pub const EDIT_PATH: &str = "/api/internal/skill-burgers/edit";
pub const UNDO_PATH: &str = "/api/internal/skill-burgers/undo";
const CANT_EDIT: &str =
    "On a Team Cloud a bot can't change a saved Skill Burger: whoever saved it, or an admin, can.";
const RUN_STEP_MARK: &str = "skillBurgerRun";
const DETAIL_MAX: usize = 6_000;

/// The turn a run belongs to: its bot and conversation, where its steps happen, and where its step rows go.
pub trait BurgerTurn: Send + Sync {
    fn bot_id(&self) -> String;
    fn thread_id(&self) -> String;
    fn executors(&self) -> Arc<dyn StepExecutors>;
    /// A chat tool event: `{type: "item.started" | "item.completed", itemId, title?, input?, ok?, output?}`.
    fn publish(&self, event: Value);
    /// Whether this bot's turn may change a saved burger: not on a Team Cloud, where only whoever saved it, or an admin,
    /// does.
    fn may_edit_burgers(&self) -> bool;
}

pub struct SkillBurgerRuns {
    own: OwnSkills,
    library: Library,
    undo: EditUndo,
    states: RunStates,
    history: RunHistory,
    open: Mutex<HashMap<String, HashSet<String>>>,
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
}

fn bounded_detail(detail: &Value) -> Value {
    let Some(replies) = detail["replies"].as_array() else {
        return detail.clone();
    };
    let each = DETAIL_MAX / replies.len().max(1);
    let mut out = detail.clone();
    out["replies"] = Value::Array(
        replies
            .iter()
            .take(8)
            .map(|reply| {
                let mut reply = reply.clone();
                reply["text"] = json!(crate::data::js_slice(
                    reply["text"].as_str().unwrap_or_default(),
                    each.min(600)
                ));
                reply
            })
            .collect(),
    );
    out
}

struct Rows<'a> {
    turn: &'a dyn BurgerTurn,
    open: &'a Mutex<HashMap<String, HashSet<String>>>,
}

impl Rows<'_> {
    fn first(&self, run: &str, id: &str) -> bool {
        let mut open = self
            .open
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        open.entry(run.to_owned())
            .or_default()
            .insert(id.to_owned())
    }

    fn item(run: &str, step: &Value) -> String {
        format!("burger-{run}-{}", step["id"].as_str().unwrap_or_default())
    }
}

impl StepEvents for Rows<'_> {
    fn started(&self, run: &str, name: &str, step: &Value) {
        if !self.first(run, step["id"].as_str().unwrap_or_default()) {
            return;
        }
        let input = json!({ RUN_STEP_MARK: run, "name": name, "step": step["id"] }).to_string();
        self.turn.publish(json!({ "type": "item.started", "itemId": Self::item(run, step), "title": step["label"], "input": input }));
    }

    fn action(&self, run: &str, name: &str, step: &Value, index: usize, update: &Value) {
        let id = format!("{}-a{index}", Self::item(run, step));
        let line = update.get("line");
        let first = self.first(run, &id);
        if line.is_some() || first {
            let input =
                json!({ RUN_STEP_MARK: run, "name": name, "step": step["id"], "action": index })
                    .to_string();
            self.turn.publish(json!({ "type": "item.started", "itemId": id, "title": line.unwrap_or(&step["label"]), "input": input }));
        }
        if line.is_none() {
            let ok = update["ok"].as_bool().unwrap_or(false);
            let output = if ok {
                json!({ "state": "done" })
            } else {
                json!({ "state": "failed", "error": update["output"] })
            };
            self.turn.publish(json!({ "type": "item.completed", "itemId": id, "ok": ok, "output": output.to_string() }));
        }
    }

    fn ended(&self, run: &str, name: &str, step: &Value, result: &Value) {
        self.started(run, name, step);
        let mut output = json!({ "state": result["state"] });
        for key in ["case", "error"] {
            if result[key].as_str().is_some_and(|text| !text.is_empty()) {
                output[key] = result[key].clone();
            }
        }
        if let Some(detail) = result.get("detail").filter(|detail| !detail.is_null()) {
            output["detail"] = bounded_detail(detail);
        }
        self.turn.publish(json!({ "type": "item.completed", "itemId": Self::item(run, step), "ok": result["state"] != "failed", "output": output.to_string() }));
    }
}

fn error(status: u16, message: String) -> (u16, Value) {
    (status, json!({ "error": message }))
}

impl SkillBurgerRuns {
    pub fn new(data_dir: PathBuf, now: impl Fn() -> i64 + Send + Sync + 'static) -> Self {
        let now: Arc<dyn Fn() -> i64 + Send + Sync> = Arc::new(now);
        let runs = data_dir.join("skill-burger-runs");
        let (for_states, for_history) = (now.clone(), now.clone());
        Self {
            own: OwnSkills::new(data_dir.clone()),
            library: Library::new(data_dir.clone()),
            undo: EditUndo::default(),
            states: RunStates::new(runs.clone(), move || for_states()),
            history: RunHistory::new(runs, move || for_history()),
            open: Mutex::new(HashMap::new()),
            now,
        }
    }

    pub fn history(&self) -> &RunHistory {
        &self.history
    }

    pub fn own(&self) -> &OwnSkills {
        &self.own
    }

    pub fn library(&self) -> &Library {
        &self.library
    }

    /// The changes that can still be undone, a bot's and the app's alike.
    pub fn edits(&self) -> &EditUndo {
        &self.undo
    }

    fn finished(&self, turn: &dyn BurgerTurn, name: &str, envelope: Value) -> (u16, Value) {
        if envelope["status"] != "needs_input"
            && let Some(run) = envelope["run"].as_str()
        {
            self.open
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(run);
        }
        self.history
            .record(name, &turn.bot_id(), &turn.thread_id(), &envelope);
        (200, envelope)
    }

    fn with_deps<T>(&self, turn: &dyn BurgerTurn, stop: Stop, go: impl FnOnce(&RunDeps) -> T) -> T {
        let rows = Rows {
            turn,
            open: &self.open,
        };
        let save = |state: &Value| {
            let _ = self.states.save(state);
        };
        let now = || (self.now)();
        go(&RunDeps {
            exec: turn.executors(),
            events: &rows,
            save: &save,
            now: &now,
            stop,
        })
    }

    /// POST /api/internal/skill-burgers/run.
    pub fn run(&self, turn: &dyn BurgerTurn, body: &Value, stop: Stop) -> (u16, Value) {
        let parsed = body.as_object().filter(|body| {
            body.keys().all(|key| key == "name" || key == "args")
                && body
                    .get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|name| (1..=64).contains(&js_len(name)))
                && body.get("args").is_none_or(Value::is_object)
        });
        let Some(parsed) = parsed else {
            return error(400, "run_workflow needs the Skill Burger's name.".into());
        };
        let name = parsed["name"].as_str().unwrap_or_default();
        let Some(found) = find_workflow_skill(&self.own, &self.library, &turn.bot_id(), name)
        else {
            return error(
                404,
                format!(
                    "No Skill Burger named \"{name}\" here. Check the names in your skills index."
                ),
            );
        };
        let args = parsed
            .get("args")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let (bot_id, thread_id) = (turn.bot_id(), turn.thread_id());
        let envelope = self.with_deps(turn, stop, |deps| {
            runner::start_run(
                runner::StartRun {
                    name,
                    bot_id: &bot_id,
                    thread_id: &thread_id,
                    sha256: &found.sha256,
                    workflow: &found.workflow,
                    args,
                },
                deps,
            )
        });
        self.finished(turn, name, envelope)
    }

    /// POST /api/internal/skill-burgers/resume.
    pub fn resume(&self, turn: &dyn BurgerTurn, body: &Value, stop: Stop) -> (u16, Value) {
        let parsed = body.as_object().filter(|body| {
            body.keys().all(|key| key == "run" || key == "response")
                && body
                    .get("run")
                    .and_then(Value::as_str)
                    .is_some_and(|run| (1..=64).contains(&js_len(run)))
                && body
                    .get("response")
                    .and_then(Value::as_str)
                    .is_some_and(|response| js_len(response) <= 20_000)
        });
        let Some(parsed) = parsed else {
            return error(
                400,
                "Resume needs the run's token and your response.".into(),
            );
        };
        let bot_id = turn.bot_id();
        let Some(Value::Object(mut state)) = self
            .states
            .take(parsed["run"].as_str().unwrap_or_default(), &bot_id)
        else {
            return error(404, "That run can't be resumed: it finished, was resumed already, or is too old (a day, or a week when it stopped at a failed step).".into());
        };
        let name = state["name"].as_str().unwrap_or_default().to_owned();
        if find_workflow_skill(&self.own, &self.library, &bot_id, &name).is_none() {
            if workflow_skill_listed(&self.own, &self.library, &bot_id, &name) == Some(false) {
                return error(
                    404,
                    format!(
                        "No Skill Burger named \"{name}\" here any more, so this run has ended."
                    ),
                );
            }
            let _ = self.states.save(&Value::Object(state));
            return error(
                422,
                format!(
                    "The Skill Burger \"{name}\" couldn't be read just now. The run still waits: resume it again once that is fixed."
                ),
            );
        }
        state.insert("threadId".into(), json!(turn.thread_id()));
        let response = parsed["response"].as_str().unwrap_or_default();
        let envelope = self.with_deps(turn, stop, |deps| runner::resume_run(state, response, deps));
        self.finished(turn, &name, envelope)
    }

    /// POST /api/internal/skill-burgers/edit: workflow_edit's change, applied at once with an Undo.
    pub fn edit(&self, turn: &dyn BurgerTurn, body: &Value) -> (u16, Value) {
        let raw = body.as_object().cloned().unwrap_or_default();
        let name = raw
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let mut rest = raw.clone();
        rest.shift_remove("name");
        let edit = parse_edit(&rest);
        if name.is_empty() || edit.is_err() {
            let why = edit.err().unwrap_or_else(|| "name".to_owned());
            return error(400, format!("workflow_edit needs name and a change: {why}"));
        }
        let edit = edit.expect("checked");
        let Some(found) = find_workflow_skill(&self.own, &self.library, &turn.bot_id(), &name)
        else {
            return error(404, format!("No Skill Burger named \"{name}\" here."));
        };
        if !turn.may_edit_burgers() {
            return error(403, CANT_EDIT.into());
        }
        let next = match apply_edit(&found.workflow, &edit) {
            Ok(next) => next,
            Err(why) => return (422, json!({ "error": why })),
        };
        match replace_workflow_skill(&self.library, &name, &next, &found.sha256) {
            Err(Refused::Stale) => error(
                409,
                "The Skill Burger changed meanwhile; read it again and retry.".into(),
            ),
            Err(Refused::Error(why)) => (422, json!({ "error": crate::data::js_slice(&why, 300) })),
            Ok(saved) => {
                let undo = self.undo.keep(
                    &name,
                    found.workflow,
                    saved["sha256"].as_str().unwrap_or_default(),
                    (self.now)(),
                );
                (200, json!({ "skill": saved, "undo": undo }))
            }
        }
    }

    /// POST /api/internal/skill-burgers/undo: puts back the copy a change replaced, while nothing changed it since.
    pub fn undo(&self, turn: &dyn BurgerTurn, body: &Value) -> (u16, Value) {
        let kept = body
            .as_object()
            .filter(|body| body.keys().all(|key| key == "undo"))
            .and_then(|body| body.get("undo"))
            .and_then(Value::as_str)
            .filter(|id| (1..=64).contains(&js_len(id)))
            .and_then(|id| self.undo.take(id));
        let Some(kept) = kept else {
            return error(404, "There is nothing to undo with that id.".into());
        };
        if find_workflow_skill(&self.own, &self.library, &turn.bot_id(), &kept.name).is_none() {
            return error(404, "That Skill Burger is gone.".into());
        }
        if !turn.may_edit_burgers() {
            return error(403, CANT_EDIT.into());
        }
        match replace_workflow_skill(&self.library, &kept.name, &kept.previous, &kept.sha256) {
            Err(Refused::Stale) => error(
                409,
                "The Skill Burger changed since; undo isn't safe now.".into(),
            ),
            Err(Refused::Error(why)) => (422, json!({ "error": crate::data::js_slice(&why, 300) })),
            Ok(restored) => (200, json!({ "skill": restored })),
        }
    }

    /// `waitingNote`: for a turn the teammates' replies resume, the line that sends it back into the run it paused for them.
    pub fn waiting_note(&self, thread_id: &str, handoffs: &[String]) -> Option<String> {
        let waiting = self.states.waiting_in(thread_id, handoffs)?;
        Some(format!(
            "These replies are for the Skill Burger \"{}\": first call run_workflow with resume {} and response \"back\", then do what it says.",
            waiting["name"].as_str().unwrap_or_default(),
            waiting["id"]
        ))
    }
}
