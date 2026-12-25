use super::*;

/// Save a change to the roster record itself, through the same recoverable transaction as a profile edit.
/// A `None` value removes the key.
pub fn patch_bot_fields(
    lease: &WorkspaceLease,
    bot: &str,
    thread: &str,
    patch: &[(&str, Option<Value>)],
) -> io::Result<()> {
    update_bot_turn_record(
        lease,
        bot,
        thread,
        |_| {},
        |_, record| {
            let record = record
                .as_object_mut()
                .ok_or_else(|| invalid("invalid bot"))?;
            for (key, value) in patch {
                match value {
                    Some(value) => {
                        record.insert((*key).to_owned(), value.clone());
                    }
                    None => {
                        record.shift_remove(*key);
                    }
                }
            }
            Ok(true)
        },
    )
}

/// Node's `switchTaskModel` without a default change: the thread's own pick, or none where it
/// matches the bot's, which is also what the bot's new threads start on.
pub fn pick_bot_thread_model(
    lease: &WorkspaceLease,
    bot: &str,
    thread: &str,
    own: Option<&Value>,
    main: Option<&str>,
) -> io::Result<()> {
    update_bot_turn_record(
        lease,
        bot,
        thread,
        |_| {},
        |task, record| {
            let (Some(task), Some(record)) = (task.as_object_mut(), record.as_object_mut()) else {
                return Err(invalid("invalid bot"));
            };
            match own {
                Some(own) => {
                    task.insert("modelSelection".into(), own.clone());
                    record.insert("newThreadModel".into(), own.clone());
                }
                None => {
                    task.shift_remove("modelSelection");
                    record.shift_remove("newThreadModel");
                }
            }
            if task.get("pinned") != Some(&Value::Bool(true)) {
                task.shift_remove("pinned");
            }
            if let Some(main) = main {
                let mut kept = json!({ "id": main });
                if let Some(choice) = record.get("mainThreadChoice") {
                    kept["under"] = choice.clone();
                }
                record.insert("mainThreadKept".into(), kept);
            }
            Ok(true)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picked_model_is_kept_only_where_it_differs_from_the_bot() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("data-format.json"), r#"{"format":2}"#).unwrap();
        fs::write(dir.path().join("bots.json"), r#"[{"id":"bot","threadId":"thread","modelSelection":{"instanceId":"claude","model":"a"},"tasks":[{"threadId":"thread","title":"New thread","createdAt":1,"updatedAt":1,"resumeCursors":{},"unread":false,"pinned":false}]}]"#).unwrap();
        let lease = WorkspaceLease::acquire(dir.path()).unwrap();
        let saved = || -> Value {
            serde_json::from_slice(&fs::read(dir.path().join("bots.json")).unwrap()).unwrap()
        };
        let pick = json!({"instanceId": "codex", "model": "b"});
        pick_bot_thread_model(&lease, "bot", "thread", Some(&pick), None).unwrap();
        let bots = saved();
        assert_eq!(bots[0]["tasks"][0]["modelSelection"], pick);
        assert_eq!(bots[0]["newThreadModel"], pick);
        assert_eq!(bots[0]["modelSelection"]["model"], "a");
        assert!(bots[0]["tasks"][0].get("pinned").is_none());
        pick_bot_thread_model(&lease, "bot", "thread", None, None).unwrap();
        let bots = saved();
        assert!(bots[0]["tasks"][0].get("modelSelection").is_none());
        assert!(bots[0].get("newThreadModel").is_none());
    }
}
