//! The runs `routines.json` keeps, and the receipts that answer a retried delivery with the run it went to (pinned Node
//! server/routines.ts and server/routine-event-receipts.ts).
use super::super::schedule::Refused;
use super::Routines;
use serde_json::{Map, Value, json};

const RETRY_WINDOW_MS: f64 = 7.0 * 24.0 * 60.0 * 60_000.0;
const MAX_RECEIPTS: usize = 20_000;
const LIVE: [&str; 3] = ["queued", "running", "waiting"];
const KNOWN: [&str; 32] = [
    "sameConversation",
    "id",
    "routineId",
    "routineName",
    "prompt",
    "target",
    "botId",
    "runOn",
    "scheduledFor",
    "status",
    "manual",
    "triggerSource",
    "webhookId",
    "deliveryId",
    "attachments",
    "createdAt",
    "resultsThreadId",
    "byPerson",
    "threadId",
    "startedAt",
    "workedMs",
    "output",
    "cost",
    "finishedAt",
    "report",
    "error",
    "attention",
    "durationMinutes",
    "timeoutMinutes",
    "pushLine",
    "sourceThreadId",
    "seenAt",
];

/// A run that is over is kept as it was written; one that is not must hold only what this backend runs.
pub(super) fn load_runs(saved: Option<&Value>) -> Result<Vec<Value>, Refused> {
    let unsupported = |what| Refused::Unsupported(what);
    let rows = match saved {
        None => return Ok(Vec::new()),
        Some(Value::Array(rows)) => rows,
        Some(_) => return Err(unsupported("a routines.json that cannot be read")),
    };
    for row in rows {
        let Some(run) = row.as_object() else {
            return Err(unsupported("a routine run that is not an object"));
        };
        let status = run.get("status").and_then(Value::as_str).unwrap_or("");
        if !["id", "routineId", "botId"]
            .iter()
            .all(|key| run.get(*key).is_some_and(Value::is_string))
            || run.get("target").is_some_and(|target| target != "bot")
            || run.get("runOn").is_some_and(|run_on| run_on != "maus")
        {
            return Err(unsupported("room, cloud or unreadable routine runs"));
        }
        let live = LIVE.contains(&status);
        if live
            && (run.keys().any(|key| !KNOWN.contains(&key.as_str()))
                || run.get("triggerSource").is_some_and(|source| {
                    !matches!(
                        source.as_str(),
                        Some("webhook" | "schedule" | "manual" | "startup")
                    )
                }))
        {
            return Err(unsupported(
                "unfinished routine runs of a kind this backend does not run",
            ));
        }
    }
    Ok(rows.clone())
}

/// What a delivery that cleared its checks asks of the run book.
pub struct WebhookRun<'a> {
    pub webhook: &'a str,
    pub name: &'a str,
    pub prompt: &'a str,
    pub bot: &'a str,
    pub delivery: &'a str,
    pub received_at: f64,
    pub results_thread: Option<&'a str>,
    pub by_person: bool,
}

impl Routines {
    fn live(run: &Value) -> bool {
        LIVE.contains(&run["status"].as_str().unwrap_or(""))
    }

    /// The run a delivery already went to: its receipt within a week, else an unfinished run that names it.
    pub fn receipt_of(&self, webhook: &str, delivery: &str, now: f64) -> Option<String> {
        self.receipts
            .iter()
            .find(|receipt| {
                receipt["webhookId"] == webhook
                    && receipt["deliveryId"] == delivery
                    && receipt["acceptedAt"].as_f64().unwrap_or(0.0) >= now - RETRY_WINDOW_MS
            })
            .and_then(|receipt| receipt["runId"].as_str().map(str::to_owned))
            .or_else(|| {
                self.runs
                    .iter()
                    .find(|run| {
                        run["webhookId"] == webhook
                            && run["deliveryId"] == delivery
                            && Self::live(run)
                    })
                    .and_then(|run| run["id"].as_str().map(str::to_owned))
            })
    }

    /// `activeWebhookRunCount`.
    pub fn unfinished(&self, webhook: &str) -> usize {
        self.runs
            .iter()
            .filter(|run| run["webhookId"] == webhook && Self::live(run))
            .count()
    }

    /// `enqueueWebhook`: the run is queued, or the one this delivery already made is named.
    pub fn enqueue_webhook(
        &mut self,
        asked: &WebhookRun<'_>,
        id: String,
        now: f64,
    ) -> Result<String, Refused> {
        if let Some(existing) = self.receipt_of(asked.webhook, asked.delivery, now) {
            return Ok(existing);
        }
        let mut receipts: Vec<Value> = self
            .receipts
            .iter()
            .filter(|receipt| {
                receipt["acceptedAt"].as_f64().unwrap_or(0.0) >= now - RETRY_WINDOW_MS
            })
            .cloned()
            .collect();
        if receipts.len() >= MAX_RECEIPTS {
            return Err(Refused::Status(
                429,
                "Webhook retry history is full; try again later".into(),
            ));
        }
        receipts.push(json!({
            "webhookId": asked.webhook, "deliveryId": asked.delivery, "runId": id,
            "acceptedAt": super::js_json_number(now),
        }));
        let mut run = Map::new();
        let text = |value: &str| Value::from(value);
        run.insert("id".into(), text(&id));
        run.insert("routineId".into(), text(asked.webhook));
        run.insert("routineName".into(), text(asked.name));
        run.insert("prompt".into(), text(asked.prompt));
        run.insert("target".into(), "bot".into());
        run.insert("botId".into(), text(asked.bot));
        run.insert("runOn".into(), "maus".into());
        run.insert(
            "scheduledFor".into(),
            super::js_json_number(asked.received_at),
        );
        run.insert("status".into(), "queued".into());
        run.insert("manual".into(), false.into());
        run.insert("triggerSource".into(), "webhook".into());
        run.insert("webhookId".into(), text(asked.webhook));
        run.insert("deliveryId".into(), text(asked.delivery));
        run.insert("attachments".into(), json!([]));
        run.insert("createdAt".into(), super::js_json_number(now));
        if let Some(thread) = asked.results_thread {
            run.insert("resultsThreadId".into(), text(thread));
        }
        if asked.by_person {
            run.insert("byPerson".into(), true.into());
        }
        self.runs.push(Value::Object(run));
        self.receipts = receipts;
        Ok(id)
    }

    /// `runNow`: a queued run of a routine, started by a person.
    pub fn enqueue_manual(
        &mut self,
        routine: &str,
        id: String,
        results: Option<&str>,
        now: f64,
    ) -> Option<Value> {
        self.enqueue_routine(routine, id, results, (now, now, true))
    }

    /// Whether a run of this routine is one this backend starts: a bot's, on this computer, with nothing more than a prompt.
    pub fn runs_here(routine: &super::JsObject) -> bool {
        let truthy = |key| super::super::object::truthy(routine.get(key));
        routine.get("target").and_then(Value::as_str) == Some("bot")
            && routine
                .get("runOn")
                .and_then(Value::as_str)
                .is_none_or(|on| on == "maus")
            && ![
                "continuity",
                "access",
                "deliver",
                "computer",
                "useLentComputer",
                "script",
                "groupId",
            ]
            .iter()
            .any(|key| truthy(key))
            && routine
                .get("attachments")
                .and_then(Value::as_array)
                .is_none_or(Vec::is_empty)
    }

    /// The routines that are due: on, with an occurrence that has come, of a kind this backend runs.
    pub fn due(&self, now: f64) -> Vec<(String, f64)> {
        self.routines
            .iter()
            .filter(|routine| {
                routine.get("enabled") == Some(&Value::Bool(true)) && Self::runs_here(routine)
            })
            .filter(|routine| {
                matches!(
                    routine
                        .get("schedule")
                        .and_then(|schedule| schedule["type"].as_str()),
                    Some("once" | "daily")
                )
            })
            .filter_map(|routine| {
                let at = routine.get("nextRunAt")?.as_f64().filter(|at| *at <= now)?;
                Some((routine.get("id")?.as_str()?.to_owned(), at))
            })
            .collect()
    }

    /// The occurrence at `at` is used up: a routine that runs once turns itself off, any other waits for `next`.
    pub fn used_up(&mut self, routine: &str, next: Option<f64>, now: f64) {
        let Some(found) = self
            .routines
            .iter_mut()
            .find(|candidate| candidate.get("id") == Some(&Value::from(routine)))
        else {
            return;
        };
        if found
            .get("schedule")
            .is_some_and(|schedule| schedule["type"] == "once")
        {
            found.set("enabled", Some(false.into()));
            found.set("nextRunAt", Some(Value::Null));
        } else {
            found.set(
                "nextRunAt",
                Some(next.map_or(Value::Null, super::js_json_number)),
            );
        }
        let updated = found
            .get("updatedAt")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        found.set(
            "updatedAt",
            Some(super::js_json_number(now.max(updated + 1.0))),
        );
    }

    pub fn enqueue_routine(
        &mut self,
        routine: &str,
        id: String,
        results: Option<&str>,
        (scheduled_for, now, manual): (f64, f64, bool),
    ) -> Option<Value> {
        let routine = self.find(routine)?.clone();
        let mut run = Map::new();
        let mut put = |key: &str, value: Option<Value>| {
            if let Some(value) = value {
                run.insert(key.into(), value);
            }
        };
        put("id", Some(id.into()));
        put("routineId", routine.get("id").cloned());
        put("routineName", routine.get("name").cloned());
        put("prompt", routine.get("prompt").cloned());
        put("durationMinutes", routine.get("durationMinutes").cloned());
        put("timeoutMinutes", routine.get("timeoutMinutes").cloned());
        put("attachments", Some(json!([])));
        put("target", routine.get("target").cloned());
        put("botId", routine.get("botId").cloned());
        put(
            "runOn",
            Some(
                routine
                    .get("runOn")
                    .cloned()
                    .unwrap_or_else(|| "maus".into()),
            ),
        );
        put("pushLine", routine.get("pushLine").cloned());
        put(
            "sameConversation",
            super::super::object::truthy(routine.get("sameConversation")).then(|| true.into()),
        );
        put("scheduledFor", Some(super::js_json_number(scheduled_for)));
        put("status", Some("queued".into()));
        put("manual", Some(manual.into()));
        put(
            "triggerSource",
            Some(if manual { "manual" } else { "schedule" }.into()),
        );
        put("resultsThreadId", results.map(Value::from));
        put("createdAt", Some(super::js_json_number(now)));
        let run = Value::Object(run);
        self.runs.push(run.clone());
        Some(run)
    }

    /// `cancelUnfinishedRuns`: switching a routine off or deleting it ends its runs that have not started.
    pub fn cancel_queued(&mut self, routine: &str, paused: bool, now: f64) {
        for run in &mut self.runs {
            if run["routineId"] != routine || run["status"] != "queued" {
                continue;
            }
            if paused {
                run["error"] = "The routine was paused before this run started".into();
            }
            run["status"] = "cancelled".into();
            run["finishedAt"] = super::js_json_number(now);
        }
    }

    /// `rememberReport`: where the routine last reported.
    pub fn remember_report(&mut self, routine: &str, thread: &str) {
        if let Some(found) = self
            .routines
            .iter_mut()
            .find(|candidate| candidate.get("id") == Some(&Value::from(routine)))
        {
            found.set("lastReportedThreadId", Some(thread.into()));
        }
    }

    pub fn run(&self, id: &str) -> Option<&Value> {
        self.runs.iter().find(|run| run["id"] == id)
    }

    pub fn run_of_thread(&self, thread: &str) -> Option<&Value> {
        self.runs.iter().find(|run| {
            run["threadId"] == thread
                && matches!(run["status"].as_str(), Some("running" | "waiting"))
        })
    }

    /// The run begins in `thread`, reporting in `results`; the keys keep the order Node gives them.
    pub fn start_run(&mut self, id: &str, results: &str, thread: &str, started: f64) {
        let Some(run) = self.runs.iter_mut().find(|run| run["id"] == id) else {
            return;
        };
        let Some(row) = run.as_object_mut() else {
            return;
        };
        let mut ordered = Map::new();
        for (key, value) in std::mem::take(row) {
            if key == "byPerson" && !ordered.contains_key("resultsThreadId") {
                ordered.insert("resultsThreadId".into(), results.into());
            }
            ordered.insert(key, value);
        }
        ordered.insert("resultsThreadId".into(), results.into());
        ordered.insert("threadId".into(), thread.into());
        ordered.insert("startedAt".into(), super::js_json_number(started));
        ordered.insert("status".into(), "running".into());
        *row = ordered;
    }

    /// Sets fields of a run (a null removes one); the run as it now stands.
    pub fn patch_run(&mut self, id: &str, fields: Value) -> Option<&Value> {
        let run = self.runs.iter_mut().find(|run| run["id"] == id)?;
        let row = run.as_object_mut()?;
        for (key, value) in fields.as_object()? {
            if value.is_null() {
                row.shift_remove(key);
            } else {
                row.insert(key.clone(), value.clone());
            }
        }
        Some(&*run)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn book() -> Routines {
        super::super::load(None, 0.0).expect("an empty book")
    }

    #[test]
    fn a_delivery_is_queued_once_and_its_receipt_answers_a_retry_for_a_week() {
        let mut routines = book();
        let asked = WebhookRun {
            webhook: "w",
            name: "Deploys",
            prompt: "p",
            bot: "b",
            delivery: "d",
            received_at: 1.0,
            results_thread: None,
            by_person: false,
        };
        let first = routines
            .enqueue_webhook(&asked, "r1".into(), 10.0)
            .expect("queued");
        let again = routines
            .enqueue_webhook(&asked, "r2".into(), 20.0)
            .expect("retried");
        assert_eq!((first.as_str(), again.as_str()), ("r1", "r1"));
        assert_eq!((routines.runs.len(), routines.unfinished("w")), (1, 1));
        routines.patch_run("r1", json!({"status": "completed"}));
        assert_eq!(routines.unfinished("w"), 0);
        assert_eq!(
            routines
                .receipt_of("w", "d", 10.0 + RETRY_WINDOW_MS)
                .as_deref(),
            Some("r1")
        );
        assert_eq!(routines.receipt_of("w", "d", 11.0 + RETRY_WINDOW_MS), None);
        assert!(routines.file_text().contains("webhookRunReceipts"));
    }

    #[test]
    fn switching_off_ends_only_the_runs_that_have_not_started() {
        let mut routines = book();
        routines.runs = vec![
            json!({"id": "a", "routineId": "x", "status": "queued"}),
            json!({"id": "b", "routineId": "x", "status": "running"}),
        ];
        routines.cancel_queued("x", true, 5.0);
        assert_eq!(routines.runs[0]["status"], "cancelled");
        assert_eq!(routines.runs[1]["status"], "running");
    }

    #[test]
    fn an_unfinished_run_of_another_kind_is_not_taken_up() {
        let other =
            json!([{"id": "r", "routineId": "x", "botId": "b", "status": "queued", "unknown": 1}]);
        assert!(load_runs(Some(&other)).is_err());
        let over =
            json!([{"id": "r", "routineId": "x", "botId": "b", "status": "failed", "unknown": 1}]);
        assert_eq!(load_runs(Some(&over)).expect("kept").len(), 1);
    }
}
