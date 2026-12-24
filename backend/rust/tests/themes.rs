//! Theme routes against pinned Node's recorded answers (`verification/themes-oracle.mjs`).

use omb_backend::themes::{Themes, handle};
use serde_json::{Value, json};
use std::fs;

const GOLDEN: &str =
    include_str!("../../../verification/baselines/2026-12-24-e10-themes/node.json");

fn mask(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, inner) in map.iter_mut() {
                if key == "at" && inner.is_string() {
                    *inner = json!("<time>");
                } else {
                    mask(inner);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(mask),
        _ => (),
    }
}

fn stored(home: &std::path::Path) -> Value {
    let mut names: Vec<_> = fs::read_dir(home)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().into_string().unwrap())
        .collect();
    names.sort();
    let mut out = serde_json::Map::new();
    for name in names {
        let path = home.join(&name);
        let file = if path.is_dir() {
            path.join("theme.json")
        } else {
            path
        };
        out.insert(
            name,
            serde_json::from_slice(&fs::read(file).unwrap()).unwrap(),
        );
    }
    Value::Object(out)
}

#[test]
fn theme_routes_answer_like_pinned_node_and_survive_a_restart() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut failures = Vec::new();
    for outcome in golden["outcomes"].as_array().unwrap() {
        let body = outcome["sent"]
            .as_str()
            .map_or(Value::Null, |sent| serde_json::from_str(sent).unwrap());
        let themes = Themes::new(dir.path(), "owner");
        let method = outcome["method"].as_str().unwrap();
        let path = outcome["path"].as_str().unwrap();
        let reply = handle(&themes, method, path, &body).unwrap();
        let frames: Vec<Value> = reply
            .changed
            .into_iter()
            .map(|skin| match skin {
                Some(skin) => json!({ "person": "owner", "skin": skin }),
                None => json!({ "person": "owner" }),
            })
            .collect();
        let mut got = json!({ "status": reply.status, "answer": reply.body, "frames": frames });
        let mut want = json!({ "status": outcome["status"], "answer": outcome["answer"], "frames": outcome["frames"] });
        mask(&mut got);
        mask(&mut want);
        if got != want {
            failures.push(format!("{}: want {want} got {got}", outcome["label"]));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    let mut got = stored(&dir.path().join("themes/owner"));
    let mut want = golden["stored"].clone();
    mask(&mut got);
    mask(&mut want);
    assert_eq!(got, want);

    let reopened = Themes::new(dir.path(), "owner");
    let list = handle(&reopened, "GET", "/api/themes", &Value::Null).unwrap();
    let mut recorded = golden["outcomes"].as_array().unwrap().iter().rev();
    let last_list = recorded
        .find(|outcome| outcome["label"] == "list at the end")
        .unwrap();
    assert_eq!(list.body, last_list["answer"]);
}

#[test]
fn a_theme_saved_by_pinned_node_is_read_and_worn() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("themes/owner");
    for (name, value) in golden["stored"].as_object().unwrap() {
        if name.ends_with(".json") {
            fs::create_dir_all(&home).unwrap();
            fs::write(home.join(name), format!("{value}\n")).unwrap();
        } else {
            fs::create_dir_all(home.join(name)).unwrap();
            fs::write(home.join(name).join("theme.json"), value.to_string()).unwrap();
        }
    }
    let themes = Themes::new(dir.path(), "owner");
    let history = handle(&themes, "GET", "/api/themes/history", &Value::Null).unwrap();
    assert_eq!(
        history.body["items"].as_array().unwrap().len(),
        golden["stored"]["history.json"]["entries"]
            .as_array()
            .unwrap()
            .len()
    );
    let worn = handle(
        &themes,
        "PUT",
        "/api/themes/active",
        &json!({ "id": "ocean" }),
    )
    .unwrap();
    assert_eq!((worn.status, worn.changed), (200, Some(None)));
    let active = handle(&themes, "GET", "/api/themes/active", &Value::Null).unwrap();
    assert_eq!(active.body["theme"], golden["stored"]["ocean"]);
}
