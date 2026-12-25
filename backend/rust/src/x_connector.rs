//! The Apps page's X card (pinned Node shared/x-connector.ts, server/routes/x-connector.ts): which credential the X tools
//! use, and the relay's count of this month's included calls.
use serde_json::{Map, Value, json};

fn count(value: Option<&Value>) -> Option<u64> {
    let number = value?.as_f64()?;
    (number.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(&number))
        .then_some(number as u64)
}

/// `!Number.isNaN(Date.parse(value))` for the forms the relay writes: an RFC 3339 instant or a calendar date. Node also
/// takes looser forms (`"Dec 25 2026"`), which read here as not a time.
fn iso_time(value: Option<&Value>) -> Option<&str> {
    let text = value?.as_str()?;
    if text.encode_utf16().count() > 40 {
        return None;
    }
    let parsed = text.parse::<jiff::Timestamp>().is_ok()
        || text.parse::<jiff::civil::Date>().is_ok()
        || text.parse::<jiff::civil::DateTime>().is_ok();
    parsed.then_some(text)
}

/// `parseXIncludedUsage`: the relay's answer as the card shows it, or None for anything else.
pub fn parse_included_usage(value: &Value) -> Option<Value> {
    let record = value.as_object()?;
    let calls = count(record.get("calls"))?;
    let max = count(record.get("max"))?;
    let resets_at = iso_time(record.get("resetsAt"))?;
    let trial_ends_at = match record.get("trialEndsAt") {
        None => None,
        Some(value) => Some(iso_time(Some(value))?),
    };
    let mut usage = Map::new();
    usage.insert("calls".into(), json!(calls.min(max)));
    usage.insert("max".into(), json!(max));
    if record.get("usedUp") == Some(&Value::Bool(true)) || calls >= max {
        usage.insert("usedUp".into(), json!(true));
    }
    usage.insert("resetsAt".into(), json!(resets_at));
    if let Some(trial) = trial_ends_at {
        usage.insert("trialEndsAt".into(), json!(trial));
    }
    Some(Value::Object(usage))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Using {
    Own,
    Included,
}

/// `XConnectorStatus`, without a desktop's refused paid sign-in (this backend gets no parent-port X access).
pub fn status(using: Option<Using>, included: bool, usage: Option<Value>) -> Value {
    let mut status = Map::new();
    status.insert(
        "using".into(),
        match using {
            Some(Using::Own) => json!("own"),
            Some(Using::Included) => json!("included"),
            None => Value::Null,
        },
    );
    status.insert("ownKey".into(), json!(using == Some(Using::Own)));
    status.insert("included".into(), json!(included));
    if let Some(usage) = usage {
        status.insert("usage".into(), usage);
    }
    Value::Object(status)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_is_read_as_node_reads_it() {
        let read = |value: Value| parse_included_usage(&value);
        assert_eq!(
            read(
                json!({ "calls": 12, "max": 10, "resetsAt": "2027-01-01T00:00:00.000Z", "extra": 1 })
            ),
            Some(
                json!({ "calls": 10, "max": 10, "usedUp": true, "resetsAt": "2027-01-01T00:00:00.000Z" })
            )
        );
        assert_eq!(
            read(
                json!({ "calls": 1.0, "max": 300, "resetsAt": "2027-01-01", "trialEndsAt": "2026-12-31T12:00:00Z" })
            ),
            Some(
                json!({ "calls": 1, "max": 300, "resetsAt": "2027-01-01", "trialEndsAt": "2026-12-31T12:00:00Z" })
            )
        );
        assert_eq!(
            read(json!({ "calls": -1, "max": 3, "resetsAt": "2027-01-01" })),
            None
        );
        assert_eq!(
            read(json!({ "calls": 1.5, "max": 3, "resetsAt": "2027-01-01" })),
            None
        );
        assert_eq!(
            read(json!({ "calls": 1, "max": 3, "resetsAt": "soon" })),
            None
        );
        assert_eq!(
            read(json!({ "calls": 1, "max": 3, "resetsAt": "2027-01-01", "trialEndsAt": null })),
            None
        );
        assert_eq!(read(json!([1, 2])), None);
    }

    #[test]
    fn status_keys_follow_node() {
        assert_eq!(
            status(None, false, None).to_string(),
            r#"{"using":null,"ownKey":false,"included":false}"#
        );
        assert_eq!(
            status(Some(Using::Own), true, Some(json!({ "calls": 0 }))).to_string(),
            r#"{"using":"own","ownKey":true,"included":true,"usage":{"calls":0}}"#
        );
    }
}
