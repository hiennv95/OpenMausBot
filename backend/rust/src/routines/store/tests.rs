use super::*;

const NOW: f64 = 1_798_000_000_000.0;

fn zone() -> TimeZone {
    TimeZone::get("America/New_York").expect("zone")
}

fn present(id: &str) -> bool {
    id == "b1"
}

#[test]
fn a_created_routine_is_saved_and_listed_with_nodes_key_order() {
    let mut routines = load(None, NOW).expect("empty");
    let body = json!({ "name": " Daily ", "prompt": "Say hi", "botId": "b1", "schedule": { "type": "daily", "time": "09:00" }, "pushLine": "  ", "overlap": "queue" });
    let routine = routines
        .create(&body, "r1".into(), NOW, &zone(), &present)
        .expect("created");
    let keys: Vec<&str> = routine.keys().collect();
    assert_eq!(
        keys,
        [
            "id",
            "name",
            "prompt",
            "target",
            "botId",
            "groupId",
            "runOn",
            "enabled",
            "schedule",
            "durationMinutes",
            "attachments",
            "sameConversation",
            "overlap",
            "pushLine",
            "sourceThreadId",
            "nextRunAt",
            "createdAt",
            "updatedAt"
        ]
    );
    let file = routines.file_text();
    assert!(file.starts_with(r#"{"version":1,"frozenResultsCleared":true,"routines":[{"id":"r1","name":"Daily","prompt":"Say hi","target":"bot","botId":"b1","runOn":"maus","enabled":true,"#));
    assert!(file.ends_with(r#""runs":[],"routineRequestReceipts":[],"webhookRunReceipts":[],"oneConversationDefaulted":true}"#));
    let reloaded = load(Some(&file), NOW).expect("reload");
    assert_eq!(
        reloaded.file_text(),
        file.replace(
            r#""oneConversationDefaulted""#,
            r#""noStartOffsChecked":true,"oneConversationDefaulted""#
        )
    );
}

#[test]
fn an_update_keeps_places_and_refuses_like_node() {
    let mut routines = load(None, NOW).expect("empty");
    let body = json!({ "name": "R", "prompt": "p", "botId": "b1", "enabled": false, "schedule": { "type": "once", "at": NOW + 60_000.0 } });
    routines
        .create(&body, "r1".into(), NOW, &zone(), &present)
        .expect("created");
    let changed = routines
        .update(
            "r1",
            &json!({ "continuity": true, "enabled": true }),
            NOW + 1.0,
            &zone(),
            &present,
        )
        .expect("ok")
        .expect("there");
    let keys: Vec<&str> = changed.keys().collect();
    assert_eq!(keys.last().copied(), Some("resultsThreadId"));
    assert!(
        keys.iter().position(|k| *k == "continuity") > keys.iter().position(|k| *k == "updatedAt")
    );
    assert_eq!(
        changed.get("nextRunAt"),
        Some(&json!((NOW + 60_000.0) as i64))
    );
    assert!(
        routines
            .update(
                "r1",
                &json!({ "enabled": false }),
                NOW + 2.0,
                &zone(),
                &present
            )
            .is_ok()
    );
    let late = routines.update(
        "r1",
        &json!({ "enabled": true }),
        NOW + 120_000.0,
        &zone(),
        &present,
    );
    assert_eq!(
        late.err(),
        Some(Refused::Status(
            400,
            "Its time has passed. Edit it to pick a new time.".into()
        ))
    );
    assert_eq!(
        routines.update("nope", &json!({}), NOW, &zone(), &present),
        Ok(None)
    );
    let gone = routines.update("r1", &json!({ "botId": "b2" }), NOW, &zone(), &present);
    assert_eq!(
        gone.err(),
        Some(Refused::Status(
            500,
            "The assigned bot no longer exists".into()
        ))
    );
    assert!(routines.remove("r1") && !routines.remove("r1"));
}

#[test]
fn the_ledger_counts_one_line_per_change_and_keeps_its_mark() {
    let first = ledger_write(None, None, NOW).expect("write");
    assert_eq!(first.append, "{\"s\":1}\n");
    assert_eq!(
        first.mark,
        format!("{{\"v\":1,\"seq\":1,\"at\":{}}}", NOW as i64)
    );
    let lost = ledger_write(None, Some(&first.mark), NOW).expect("write");
    assert_eq!(lost.append, "{\"s\":3}\n");
    let many = "{\"s\":1}\n".repeat(500);
    assert_eq!(
        ledger_write(Some(&many), None, NOW)
            .expect("write")
            .rewrite
            .as_deref(),
        Some("{\"v\":1,\"s\":2}\n")
    );
    assert!(ledger_write(Some("{\"s\":1}"), None, NOW).is_err());
    assert!(ledger_write(Some("{\"s\":1}\n"), Some("{\"seq\":5,\"at\":1}"), NOW).is_err());
}

#[test]
fn the_owner_record_reads_a_damaged_file_as_none() {
    let mut owners = Owners::read(Some(r#"{"version":1,"routines":{"x":"bad"}}"#));
    let fields = json!({ "prompt": "p", "target": "bot", "botId": "b1", "schedule": { "type": "event" }, "runOn": "maus" });
    let routine = JsObject::from_map(fields.as_object().expect("map"));
    owners.record("r1", &routine);
    assert!(owners.authored("r1", &routine));
    assert!(
        owners
            .text()
            .starts_with(r#"{"version":1,"routines":{"r1":""#)
    );
    assert!(owners.remove("r1") && !owners.remove("r1"));
}
