//! A JavaScript object as pinned Node holds a routine in memory: its keys keep the order they were made in, and a key
//! set to `undefined` keeps its place without being written.

use serde_json::{Map, Value};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct JsObject(Vec<(String, Option<Value>)>);

impl JsObject {
    pub fn from_map(map: &Map<String, Value>) -> Self {
        Self(
            map.iter()
                .map(|(key, value)| (key.clone(), Some(value.clone())))
                .collect(),
        )
    }

    /// The value, or None when the key is missing or `undefined`.
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.0
            .iter()
            .find(|(name, _)| name == key)
            .and_then(|(_, value)| value.as_ref())
    }

    pub fn has(&self, key: &str) -> bool {
        self.0.iter().any(|(name, _)| name == key)
    }

    /// Assignment: a key already there keeps its place.
    pub fn set(&mut self, key: &str, value: Option<Value>) {
        match self.0.iter_mut().find(|(name, _)| name == key) {
            Some(slot) => slot.1 = value,
            None => self.0.push((key.to_owned(), value)),
        }
    }

    pub fn delete(&mut self, key: &str) {
        self.0.retain(|(name, _)| name != key);
    }

    /// `Object.assign(this, other)`.
    pub fn assign(&mut self, other: &JsObject) {
        for (key, value) in &other.0 {
            self.set(key, value.clone());
        }
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(|(name, _)| name.as_str())
    }

    /// `JSON.stringify`'s view: `undefined` keys are left out.
    pub fn to_value(&self) -> Value {
        Value::Object(
            self.0
                .iter()
                .filter_map(|(key, value)| value.clone().map(|value| (key.clone(), value)))
                .collect(),
        )
    }
}

/// Whether a value is truthy in JavaScript.
pub fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Some(Value::String(text)) => !text.is_empty(),
        Some(_) => true,
    }
}
