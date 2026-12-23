//! The two request bodies of the read-only chat routes, shaped as pinned Node's zod schemas shape them.

use serde_json::Value;

/// Row ids a request may carry for one conversation, and in all.
pub const VERIFY_IDS: usize = 5_000;
const NAMES_MAX: usize = 2_000;
const CONVERSATIONS_MAX: usize = 200;
const ID_UNITS: usize = 200;

pub struct PathCheck {
    pub after: Option<String>,
    pub ids: Vec<String>,
    pub last: bool,
}

pub struct Verify {
    pub thread: String,
    pub ids: Vec<String>,
    pub path: Option<PathCheck>,
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

fn thread_id(value: &Value) -> Option<String> {
    let text = value.as_str()?;
    (1..=200)
        .contains(&text.len())
        .then_some(text)
        .filter(|text| {
            text.bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        })
        .map(str::to_owned)
}

fn ids(value: &Value) -> Option<Vec<String>> {
    let list = value.as_array().filter(|list| list.len() <= VERIFY_IDS)?;
    list.iter()
        .map(|id| {
            id.as_str()
                .filter(|id| units(id) <= ID_UNITS)
                .map(str::to_owned)
        })
        .collect()
}

/// `{ v: 1, conversations: [{ threadId, ids?, path?: { after, ids, last } }] }`; None when Node's schema refuses it.
pub fn verify(body: &Value) -> Option<Vec<Verify>> {
    let object = body.as_object()?;
    (object.get("v")?.as_f64() == Some(1.0)).then_some(())?;
    let list = object
        .get("conversations")?
        .as_array()
        .filter(|list| list.len() <= CONVERSATIONS_MAX)?;
    let mut total = 0;
    let mut out = Vec::new();
    for entry in list {
        let entry = entry.as_object()?;
        let held = match entry.get("ids") {
            None => Vec::new(),
            Some(value) => ids(value)?,
        };
        let path = match entry.get("path") {
            None => None,
            Some(value) => {
                let value = value.as_object()?;
                let after = match value.get("after")? {
                    Value::Null => None,
                    Value::String(text) if units(text) <= ID_UNITS => Some(text.clone()),
                    _ => return None,
                };
                Some(PathCheck {
                    after,
                    ids: ids(value.get("ids")?)?,
                    last: value.get("last")?.as_bool()?,
                })
            }
        };
        total += held.len() + path.as_ref().map_or(0, |path| path.ids.len());
        out.push(Verify {
            thread: thread_id(entry.get("threadId")?)?,
            ids: held,
            path,
        });
    }
    (total <= 2 * VERIFY_IDS).then_some(out)
}

/// `{ names: [string] }`, at most 2000.
pub fn names(body: &Value) -> Option<Vec<String>> {
    body.as_object()?
        .get("names")?
        .as_array()
        .filter(|list| list.len() <= NAMES_MAX)?
        .iter()
        .map(|name| name.as_str().map(str::to_owned))
        .collect()
}

fn sha(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn whole(last: &std::collections::HashMap<String, String>, key: &str, most: f64) -> Option<u64> {
    let number = crate::js_data::number(last.get(key)?);
    (number.fract() == 0.0 && (0.0..=most).contains(&number)).then_some(number as u64)
}

/// The query of `POST /api/cloud-send/files`: `path`, `size`, `sha256`, `offset`, `mode` and `expect?`, the last of
/// a repeated name winning, numbers read as JavaScript's `Number` reads them.
pub fn put(
    last: &std::collections::HashMap<String, String>,
) -> Option<crate::cloud_send::file_writes::Put> {
    const SAFE: f64 = 9_007_199_254_740_991.0;
    let path = last
        .get("path")
        .filter(|path| path.chars().count() <= 4096)?;
    let sha256 = last.get("sha256").filter(|text| sha(text))?;
    let expect = match last.get("expect") {
        None => None,
        Some(text) if sha(text) => Some(text.clone()),
        Some(_) => return None,
    };
    let replace = match last.get("mode")?.as_str() {
        "new" => false,
        "replace" => true,
        _ => return None,
    };
    Some(crate::cloud_send::file_writes::Put {
        path: path.clone(),
        size: whole(last, "size", SAFE)?,
        sha256: sha256.clone(),
        offset: whole(last, "offset", SAFE)?,
        replace,
        expect,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_check_holds_to_the_limits_of_the_schema() {
        let one = json!({"v": 1, "conversations": [{"threadId": "t-1", "ids": ["a"], "path": {"after": null, "ids": ["a"], "last": true}}]});
        let found = verify(&one).expect("valid");
        assert_eq!(found[0].thread, "t-1");
        assert!(
            found[0]
                .path
                .as_ref()
                .is_some_and(|path| path.last && path.after.is_none())
        );
        for refused in [
            json!({"v": 2, "conversations": []}),
            json!({"conversations": []}),
            json!({"v": 1, "conversations": [{"threadId": "../x", "ids": []}]}),
            json!({"v": 1, "conversations": [{"threadId": "t", "ids": ["x".repeat(201)]}]}),
            json!({"v": 1, "conversations": [{"threadId": "t", "ids": vec!["a"; VERIFY_IDS + 1]}]}),
            json!({"v": 1, "conversations": vec![json!({"threadId": "t"}); 201]}),
            json!({"v": 1, "conversations": vec![json!({"threadId": "t", "ids": vec!["a"; 4000]}); 3]}),
        ] {
            assert!(verify(&refused).is_none(), "{refused}");
        }
    }

    #[test]
    fn ids_are_counted_in_utf16_units() {
        let two_units = "\u{1F600}".repeat(100);
        assert!(
            verify(&json!({"v": 1, "conversations": [{"threadId": "t", "ids": [two_units]}]}))
                .is_some()
        );
        let over = "\u{1F600}".repeat(101);
        assert!(
            verify(&json!({"v": 1, "conversations": [{"threadId": "t", "ids": [over]}]})).is_none()
        );
    }

    #[test]
    fn names_take_at_most_two_thousand_strings() {
        assert_eq!(
            names(&json!({"names": ["a-1.txt"]})),
            Some(vec!["a-1.txt".to_owned()])
        );
        assert!(names(&json!({"names": vec!["a"; 2001]})).is_none());
        assert!(names(&json!({"names": [1]})).is_none());
        assert!(names(&json!({})).is_none());
    }

    #[test]
    fn a_part_query_reads_numbers_as_javascript_does_and_keeps_the_last_of_a_name() {
        let ok = |pairs: &[(&str, &str)]| {
            let mut query: std::collections::HashMap<String, String> = [
                ("path", "workspaces/b/f"),
                ("size", "3"),
                ("sha256", &"a".repeat(64)),
                ("offset", "0"),
                ("mode", "new"),
            ]
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
            for (name, value) in pairs {
                query.insert((*name).to_owned(), (*value).to_owned());
            }
            put(&query)
        };
        assert!(ok(&[]).is_some());
        assert_eq!(ok(&[("size", " 0x10 ")]).map(|part| part.size), Some(16));
        assert_eq!(ok(&[("size", "")]).map(|part| part.size), Some(0));
        assert!(
            ok(&[("mode", "replace"), ("expect", &"b".repeat(64))])
                .is_some_and(|part| part.replace)
        );
        for refused in [
            ("size", "-1"),
            ("size", "1.5"),
            ("size", "9007199254740992"),
            ("offset", "abc"),
            ("sha256", "A"),
            ("mode", "other"),
            ("expect", ""),
        ] {
            assert!(ok(&[refused]).is_none(), "{refused:?}");
        }
    }
}
