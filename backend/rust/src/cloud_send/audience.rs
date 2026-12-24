//! Who may see a room: pinned Node's `storedVisibility`, `audienceWithin`, `intersectAudience`, `narrowestAudience` and
//! `audienceEquals` (server/bot-visibility.ts), and `entryMatches` (packages/phone-protocol/src/bot-access.ts).

use serde_json::{Value, json};

const PEOPLE_MAX: usize = 500;
const ENTRY_UNITS_MAX: usize = 320;

#[derive(Clone, Debug, PartialEq)]
pub enum Visibility {
    Everyone,
    Admins,
    People(Vec<String>),
}

impl Visibility {
    pub fn to_value(&self) -> Value {
        match self {
            Self::Everyone => json!("everyone"),
            Self::Admins => json!("admins"),
            Self::People(people) => json!({ "people": people }),
        }
    }
}

/// JavaScript's `\s` and `trim()`, which are not Rust's `char::is_whitespace`: U+FEFF counts and U+0085 does not.
fn space(character: char) -> bool {
    matches!(
        character,
        '\u{9}'..='\u{d}' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}'
            | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
    )
}

pub(crate) fn js_trim(text: &str) -> &str {
    text.trim_matches(space)
}

fn address_character(character: char) -> bool {
    !(space(character) || matches!(character, '@' | ',' | ';' | '<' | '>' | '"'))
}

/// `^(?:[^\s@,;<>"]+@[^\s@,;<>"]+\.[^\s@,;<>"]+|@[^\s@,;<>"]+\.[^\s@,;<>"]+)$`
fn is_entry(text: &str) -> bool {
    let Some((name, host)) = text.split_once('@') else {
        return false;
    };
    let host: Vec<char> = host.chars().collect();
    name.chars().all(address_character)
        && host.iter().all(|character| address_character(*character))
        && host
            .iter()
            .enumerate()
            .any(|(at, character)| *character == '.' && at >= 1 && at + 2 <= host.len())
}

/// `parseVisibility` of a value that is not null, `"everyone"` or `"admins"`: `None` where Node says it is not valid.
fn people_of(value: &Value) -> Option<Visibility> {
    let object = value.as_object().filter(|object| object.len() == 1)?;
    let list = object
        .get("people")?
        .as_array()
        .filter(|list| list.len() <= PEOPLE_MAX)?;
    let mut people: Vec<String> = Vec::new();
    for raw in list {
        let raw = raw
            .as_str()
            .filter(|raw| raw.encode_utf16().count() <= ENTRY_UNITS_MAX)?;
        let entry = raw.trim_matches(space).to_lowercase();
        if entry.is_empty() {
            continue;
        }
        if !is_entry(&entry) {
            return None;
        }
        if !people.contains(&entry) {
            people.push(entry);
        }
    }
    Some(if people.is_empty() {
        Visibility::Admins
    } else {
        Visibility::People(people)
    })
}

/// Anything unrecognised fails closed to admins only.
pub fn stored(value: &Value) -> Visibility {
    match value {
        Value::Null => Visibility::Everyone,
        Value::String(text) if text == "everyone" => Visibility::Everyone,
        Value::String(text) if text == "admins" => Visibility::Admins,
        other => people_of(other).unwrap_or(Visibility::Admins),
    }
}

fn entry_matches(entry: &str, address: &str) -> bool {
    if entry.starts_with('@') {
        address.ends_with(entry) && address.len() > entry.len()
    } else {
        entry == address
    }
}

fn within_stored(inner: &Visibility, outer: &Visibility) -> bool {
    match (inner, outer) {
        (_, Visibility::Everyone) | (Visibility::Admins, _) => true,
        (Visibility::Everyone, _) | (_, Visibility::Admins) => false,
        (Visibility::People(small), Visibility::People(large)) => small.iter().all(|entry| {
            large.contains(entry)
                || (!entry.starts_with('@')
                    && large
                        .iter()
                        .any(|other| other.starts_with('@') && entry_matches(other, entry)))
        }),
    }
}

/// An intersection that names nobody is admins only.
pub fn intersect(a: &Value, b: &Value) -> Visibility {
    let (left, right) = (stored(a), stored(b));
    match (&left, &right) {
        (Visibility::Everyone, _) => right,
        (_, Visibility::Everyone) => left,
        (Visibility::Admins, _) | (_, Visibility::Admins) => Visibility::Admins,
        (Visibility::People(from_left), Visibility::People(from_right)) => {
            let mut kept: Vec<String> = Vec::new();
            let one = |entry: &String| Visibility::People(vec![entry.clone()]);
            for entry in from_left
                .iter()
                .filter(|entry| within_stored(&one(entry), &right))
            {
                if !kept.contains(entry) {
                    kept.push(entry.clone());
                }
            }
            for entry in from_right
                .iter()
                .filter(|entry| within_stored(&one(entry), &left))
            {
                if !kept.contains(entry) {
                    kept.push(entry.clone());
                }
            }
            if kept.is_empty() {
                Visibility::Admins
            } else {
                Visibility::People(kept)
            }
        }
    }
}

pub fn narrowest(values: &[&Value]) -> Visibility {
    values.iter().fold(Visibility::Everyone, |floor, value| {
        intersect(&floor.to_value(), value)
    })
}

/// `sameAudience`: the same people in any order.
pub fn same(a: &Value, b: &Value) -> bool {
    match (stored(a), stored(b)) {
        (Visibility::People(left), Visibility::People(right)) => {
            left.len() == right.len() && right.iter().all(|entry| left.contains(entry))
        }
        (left, right) => !matches!(left, Visibility::People(_)) && left == right,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_is_what_node_s_pattern_takes() {
        for good in ["a@x.test", "@x.test", "a@b.c", "\u{e9}@x.test", "a.b@x.y.z"] {
            assert!(is_entry(good), "{good}");
        }
        for bad in [
            "",
            "@",
            "a@x",
            "a@@x.test",
            "a@.test",
            "a@b.",
            "x@y",
            "a b@x.test",
            "a@x.test\u{a0}",
            "a,b@x.test",
            "a@x.te<st",
        ] {
            assert!(!is_entry(bad), "{bad}");
        }
        assert!(
            is_entry("a@x.test\u{85}"),
            "U+0085 is not a space to JavaScript"
        );
    }

    #[test]
    fn a_stored_value_is_read_as_node_reads_it() {
        assert_eq!(stored(&json!(null)), Visibility::Everyone);
        assert_eq!(stored(&json!("bogus")), Visibility::Admins);
        assert_eq!(stored(&json!(5)), Visibility::Admins);
        assert_eq!(stored(&json!({"people": []})), Visibility::Admins);
        assert_eq!(
            stored(&json!({"people": ["a@x.test"], "x": 1})),
            Visibility::Admins
        );
        assert_eq!(
            stored(&json!({"people": [" ", "b@y.test"]})),
            Visibility::People(vec!["b@y.test".into()])
        );
        assert_eq!(
            stored(&json!({"people": ["  A@X.test\u{feff}", "a@x.test"]})),
            Visibility::People(vec!["a@x.test".into()])
        );
        assert_eq!(stored(&json!({"people": ["nope"]})), Visibility::Admins);
        assert_eq!(
            stored(&json!({"people": vec!["a@x.test"; 501]})),
            Visibility::Admins
        );
    }

    #[test]
    fn a_domain_covers_its_addresses_and_an_intersection_keeps_the_narrower() {
        let domain = json!({"people": ["@corp.test"]});
        let one = json!({"people": ["a@corp.test", "b@x.test"]});
        assert_eq!(
            intersect(&domain, &one),
            Visibility::People(vec!["a@corp.test".into()])
        );
        assert_eq!(intersect(&json!("admins"), &one), Visibility::Admins);
        assert_eq!(
            narrowest(&[&json!(null), &domain]),
            Visibility::People(vec!["@corp.test".into()])
        );
        assert!(same(
            &json!({"people": ["b@x.test", "a@x.test"]}),
            &json!({"people": ["a@x.test", "b@x.test"]})
        ));
        assert!(!same(&json!("admins"), &json!({"people": ["a@x.test"]})));
    }
}
