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

/// A model switch's one write: the thread's fields and the bot's, `None` removing one. Never one without the other,
/// so a new provider is never stored before its approval downgrade.
pub fn pick_bot_thread_model(
    lease: &WorkspaceLease,
    bot: &str,
    thread: &str,
    (of_task, of_bot): (&[(&str, Option<Value>)], &[(&str, Option<Value>)]),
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
            set_fields(task, of_task);
            set_fields(record, of_bot);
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

/// Sets each named field, or removes it where no value is given.
pub fn set_fields(target: &mut serde_json::Map<String, Value>, fields: &[(&str, Option<Value>)]) {
    for (key, value) in fields {
        match value {
            Some(value) => target.insert((*key).to_owned(), value.clone()),
            None => target.shift_remove(*key),
        };
    }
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
        let own = [("modelSelection", Some(pick.clone()))];
        let starts = [("newThreadModel", Some(pick.clone()))];
        pick_bot_thread_model(&lease, "bot", "thread", (&own, &starts), None).unwrap();
        let bots = saved();
        assert_eq!(bots[0]["tasks"][0]["modelSelection"], pick);
        assert_eq!(bots[0]["newThreadModel"], pick);
        assert_eq!(bots[0]["modelSelection"]["model"], "a");
        assert!(bots[0]["tasks"][0].get("pinned").is_none());
        let own = [
            ("modelSelection", None),
            ("approvalMode", Some(json!("ask"))),
        ];
        pick_bot_thread_model(
            &lease,
            "bot",
            "thread",
            (&own, &[("newThreadModel", None)]),
            None,
        )
        .unwrap();
        let bots = saved();
        assert!(bots[0]["tasks"][0].get("modelSelection").is_none());
        assert!(bots[0].get("newThreadModel").is_none());
        assert_eq!(bots[0]["tasks"][0]["approvalMode"], "ask");
        assert!(bots[0].get("approvalMode").is_none());
    }
}
