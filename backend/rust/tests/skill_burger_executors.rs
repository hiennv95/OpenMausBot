//! A saved step's file and page executors against pinned Node (`verification/skill-burger-executors-oracle.mjs`): each
//! file step's answer and the folders after it, and what each page step asks its route and says back.
#![cfg(unix)]

use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use omb_backend::skill_burger::executors::{Answer, Executors, InternalRoutes, write_inside};
use omb_backend::skill_burger::runner::{Exec, StepExecutors, Stop};
use serde_json::{Value, json};

const GOLDEN: &str = include_str!(
    "../../../verification/baselines/2026-12-24-e4-skills-memory/skill-burger-executors-node.json"
);

fn shown(exec: Exec) -> Value {
    match exec {
        Exec::Ok(output) => json!({ "ok": true, "output": output }),
        Exec::Failed { error, too_large } => {
            let mut out = json!({ "ok": false, "error": error });
            if too_large {
                out["tooLarge"] = json!(true);
            }
            out
        }
    }
}

fn tree(data: &Path, dir: &Path, out: &mut Vec<Value>) {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    let shown = data.to_string_lossy().into_owned();
    for name in names {
        let full = dir.join(&name);
        let meta = fs::symlink_metadata(&full).unwrap();
        let path = full.to_string_lossy().replace(&shown, "<DATA>");
        if meta.file_type().is_symlink() {
            out.push(json!({ "path": path, "kind": "link", "target": fs::read_link(&full).unwrap().to_string_lossy().replace(&shown, "<DATA>") }));
        } else if meta.is_dir() {
            out.push(json!({ "path": path, "kind": "dir" }));
            tree(data, &full, out);
        } else {
            out.push(
                json!({ "path": path, "kind": "file", "text": fs::read_to_string(&full).unwrap() }),
            );
        }
    }
}

#[derive(Default)]
struct Route {
    answer: Mutex<Option<Value>>,
    calls: Mutex<Vec<Value>>,
}

impl InternalRoutes for Route {
    fn call(&self, kind: &str, path: &str, body: Option<&Value>, _: &Stop) -> Answer {
        let mut frame = body.cloned().unwrap_or(json!({}));
        frame.as_object_mut().unwrap().shift_remove("id");
        self.calls
            .lock()
            .unwrap()
            .push(json!({ "kind": kind, "path": path, "body": frame }));
        let answer = self.answer.lock().unwrap().take().unwrap();
        Answer {
            ok: answer["ok"] == true,
            body: answer["body"].clone(),
            status: answer["status"].as_u64().map(|status| status as u16),
        }
    }
}

#[test]
fn file_and_page_steps_run_as_pinned_node_runs_them() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let given = dir.path().to_path_buf();
    let data = given.canonicalize().unwrap();
    let real = data.to_string_lossy().into_owned();
    let unresolved = given.to_string_lossy().into_owned();
    for entry in golden["fixture"].as_array().unwrap() {
        let path = data.join(
            entry["path"]
                .as_str()
                .unwrap()
                .trim_start_matches("<DATA>/"),
        );
        match entry["kind"].as_str().unwrap() {
            "dir" => fs::create_dir_all(&path).unwrap(),
            "link" => std::os::unix::fs::symlink(
                entry["target"].as_str().unwrap().replace("<DATA>", &real),
                &path,
            )
            .unwrap(),
            _ => fs::write(&path, entry["text"].as_str().unwrap()).unwrap(),
        }
    }
    let route = Arc::new(Route::default());
    let exec = Executors {
        bot_id: "bot-a".into(),
        cwd: given.join("conversation"),
        internal: route.clone(),
    };
    let stop = Stop::default();
    let mut checked = 0;
    for step in golden["steps"].as_array().unwrap() {
        if step["op"] == "file" {
            let path = step["path"]
                .as_str()
                .unwrap()
                .replace("<DATA>", &real)
                .replace("<GIVEN>", &unresolved);
            let content = step["content"].as_str().unwrap();
            let result = shown(exec.file(&path, content, &stop));
            assert_eq!(result, step["result"], "{path}");
            let mut files = Vec::new();
            tree(&data, &data, &mut files);
            assert_eq!(Value::Array(files), step["tree"], "{path}");
            assert_eq!(
                shown(write_inside(&given.join("conversation"), &path, content)),
                step["result"]
            );
        } else {
            *route.answer.lock().unwrap() = Some(step["answer"].clone());
            route.calls.lock().unwrap().clear();
            let result = shown(exec.browser(
                "https://example.com/page?q=1",
                step["where"].as_str().unwrap(),
                &stop,
            ));
            assert_eq!(result, step["result"], "{}", step["answer"]);
            assert_eq!(
                Value::Array(route.calls.lock().unwrap().clone()),
                step["calls"]
            );
        }
        checked += 1;
    }
    assert_eq!(checked, 41);
}
