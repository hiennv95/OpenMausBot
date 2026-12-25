//! A local model that is stuck repeats itself. Pinned Node: `chat-repeat-guard.ts`.
use serde_json::{Map, Value};
use std::collections::HashMap;

struct Seen {
    ok: bool,
    answer: String,
    streak: u32,
}

#[derive(Default)]
pub(super) struct RepeatGuard {
    seen: HashMap<String, Seen>,
    refusals: u32,
    pub stopped: Option<String>,
}

fn canonical(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(canonical).collect()),
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let sorted: Map<String, Value> = keys
                .into_iter()
                .map(|key| (key.clone(), canonical(&map[key])))
                .collect();
            Value::Object(sorted)
        }
        other => other.clone(),
    }
}

fn key(name: &str, args: &str) -> String {
    match crate::json_input::from_str::<Value>(args) {
        Ok(args) => format!("{name}:{}", canonical(&args)),
        Err(_) => format!("{name}:{args}"),
    }
}

impl RepeatGuard {
    /// Why this call must not run again. Asked before it runs.
    pub fn refuses(&mut self, name: &str, args: &str) -> Option<String> {
        let seen = self.seen.get(&key(name, args))?;
        if seen.ok || seen.streak < 3 {
            return None;
        }
        let streak = seen.streak;
        self.refusals += 1;
        if self.refusals >= 2 {
            self.stopped = Some(format!(
                "The model kept repeating a call to {name} that had already failed {streak} times the same way, so the turn was stopped. Try again with a clearer request, or choose a stronger model."
            ));
        }
        Some(format!(
            "[OpenMausBot: this exact call was not run. It already failed {streak} times the same way. Use different inputs, try another approach, or say what is blocking.]"
        ))
    }

    /// The note a result the model has seen before gets.
    pub fn note(&mut self, name: &str, args: &str, ok: bool, text: &str) -> Option<String> {
        let key = key(name, args);
        let streak = match self.seen.get(&key) {
            Some(before) if before.ok == ok && before.answer == text => before.streak + 1,
            _ => 1,
        };
        self.seen.insert(
            key,
            Seen {
                ok,
                answer: text.to_owned(),
                streak,
            },
        );
        if !ok {
            return (streak == 3).then(|| format!(
                "[OpenMausBot: this exact call has now failed {streak} times the same way, so it will not run again this turn. Change approach, or say what is blocking.]"
            ));
        }
        if streak >= 10 {
            self.stopped = Some(format!(
                "The model made the same call to {name} {streak} times and got the same answer each time, so the turn was stopped. Try again with a clearer request, or choose a stronger model."
            ));
        }
        (streak >= 3).then(|| format!(
            "[OpenMausBot: this call has returned this same result {streak} times. If that was expected, carry on. Otherwise use the result, try something else, or give your answer.]"
        ))
    }
}
