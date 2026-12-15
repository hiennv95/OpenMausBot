use serde_json::{Map, Value};

/// Projects registry-generated engine descriptions for a client-scoped session.
pub fn member_instances(described: &[Map<String, Value>]) -> Vec<Map<String, Value>> {
    described
        .iter()
        .map(|source| {
            let mut row = Map::from_iter([("readOnly".to_owned(), Value::Bool(true))]);
            for key in ["instanceId", "driverKind", "displayName", "models"] {
                if let Some(value) = source.get(key) {
                    row.insert(key.to_owned(), value.clone());
                }
            }
            for key in ["icon", "access", "capabilities"] {
                if let Some(value) = source.get(key).filter(|value| present(value)) {
                    row.insert(key.to_owned(), value.clone());
                }
            }
            if source.get("ownSignIn").is_some_and(present) {
                row.insert("ownSignIn".to_owned(), Value::Bool(true));
                if let Some(auth) = source.get("authentication").filter(|value| present(value)) {
                    row.insert("authentication".to_owned(), auth.clone());
                }
            }
            let mut snapshot = Map::new();
            if let Some(saved) = source.get("snapshot") {
                if let Some(state) = saved.get("state") {
                    snapshot.insert("state".to_owned(), state.clone());
                }
                if let Some(authenticated) = saved.get("authenticated").and_then(Value::as_bool) {
                    snapshot.insert("authenticated".to_owned(), Value::Bool(authenticated));
                }
            }
            row.insert("snapshot".to_owned(), Value::Object(snapshot));
            row
        })
        .collect()
}

fn present(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => false,
        Value::String(value) => !value.is_empty(),
        Value::Number(value) => value.as_f64().is_some_and(|number| number != 0.0),
        _ => true,
    }
}
