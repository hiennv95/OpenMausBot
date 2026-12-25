use super::*;

/// Remove an owner before its conversation data, using Node's recoverable registry journal.
pub fn delete_bot(lease: &mut WorkspaceLease, bot: &str) -> io::Result<()> {
    delete(lease, bot, |_| {})?;
    if let Err(cause) = prune_groups(lease, bot) {
        eprintln!("store: room cleanup will retry on restart: {cause}");
    }
    Ok(())
}

pub fn prune_bot_from_group(group: &mut Value, bot: &str) -> bool {
    if group["dm"] == true
        || !group["memberIds"]
            .as_array()
            .is_some_and(|ids| ids.iter().any(|id| id == bot))
    {
        return false;
    }
    let ids = group["memberIds"].as_array_mut().expect("group members");
    ids.retain(|id| id != bot);
    let ids = ids.clone();
    if group["busyBotId"] == bot {
        group["busyBotId"] = Value::Null;
        group
            .as_object_mut()
            .expect("group")
            .shift_remove("turnStartedAt");
    }
    let previous = &group["defaultResponder"];
    group["defaultResponder"] = match previous["kind"].as_str() {
        Some("everyone") => json!({"kind": "everyone"}),
        Some("mentions") => json!({"kind": "mentions"}),
        Some("auto") if ids.contains(&previous["fallbackBotId"]) => {
            json!({"kind": "auto", "fallbackBotId": previous["fallbackBotId"]})
        }
        Some("auto") => json!({"kind": "auto"}),
        Some("member") if ids.contains(&previous["botId"]) => {
            json!({"kind": "member", "botId": previous["botId"]})
        }
        _ if ids.is_empty() => json!({"kind": "mentions"}),
        _ => json!({"kind": "member", "botId": ids[0]}),
    };
    true
}

fn prune_groups(lease: &WorkspaceLease, bot: &str) -> io::Result<()> {
    edit_groups(lease, |group| prune_bot_from_group(group, bot))
}

/// One room's record edited in place; `edit` says whether it changed anything.
pub fn patch_room(
    lease: &WorkspaceLease,
    room: &str,
    mut edit: impl FnMut(&mut Value) -> bool,
) -> io::Result<()> {
    edit_groups(lease, |group| group["id"] == room && edit(group))
}

/// Take a bot that moved out of the rooms that go on without it. `gone` says which members have left or never leave.
pub fn leave_rooms(
    lease: &WorkspaceLease,
    bot: &str,
    gone: impl Fn(&str) -> bool,
) -> io::Result<()> {
    edit_groups(lease, |group| leave_room(group, bot, &gone))
}

/// A room some of whose bots stay goes on here without this one; one all of whose bots left is kept as it was.
pub fn leave_room(group: &mut Value, bot: &str, gone: impl Fn(&str) -> bool) -> bool {
    let members = group["memberIds"].as_array();
    if group["dm"] == true || members.is_none_or(|ids| !ids.iter().any(|id| id == bot)) {
        return false;
    }
    let staying: Vec<Value> = members
        .into_iter()
        .flatten()
        .filter(|id| id.as_str() != Some(bot))
        .cloned()
        .collect();
    if staying.iter().all(|id| id.as_str().is_some_and(&gone)) {
        return false;
    }
    let previous = group["defaultResponder"].clone();
    let has = |id: &Value| {
        id.as_str()
            .is_some_and(|id| staying.iter().any(|member| member == id))
    };
    group["defaultResponder"] = match previous["kind"].as_str() {
        Some("everyone") => json!({"kind": "everyone"}),
        Some("mentions") => json!({"kind": "mentions"}),
        Some("auto") if has(&previous["fallbackBotId"]) => {
            json!({"kind": "auto", "fallbackBotId": previous["fallbackBotId"]})
        }
        Some("auto") => json!({"kind": "auto"}),
        Some("member") if has(&previous["botId"]) => {
            json!({"kind": "member", "botId": previous["botId"]})
        }
        _ => json!({"kind": "member", "botId": staying[0]}),
    };
    for key in ["holds", "heldMessages"] {
        if let Some(map) = group[key].as_object_mut() {
            map.retain(|id, _| staying.iter().any(|member| member == id));
        }
    }
    group["memberIds"] = Value::Array(staying);
    true
}

/// A room at the front of a format-2 folder's `groups.json`, the whole file written at once.
pub(super) fn insert_group(lease: &WorkspaceLease, id: &str, group: Value) -> io::Result<()> {
    let directory = lease.directory();
    let mut groups: Vec<Value> = serde_json::from_slice(&fs::read(directory.join("groups.json"))?)?;
    if groups.iter().any(|known| known["id"] == id) {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "room exists"));
    }
    groups.insert(0, group);
    let mut staged = NamedTempFile::new_in(directory)?;
    staged.write_all(&serde_json::to_vec(&groups)?)?;
    staged.as_file().sync_all()?;
    lease.ensure_current()?;
    publish(staged, directory, "groups.json")
}

pub(super) fn edit_groups(
    lease: &WorkspaceLease,
    mut edit: impl FnMut(&mut Value) -> bool,
) -> io::Result<()> {
    let directory = lease.directory();
    if inline::is_inline(directory)? {
        let mut groups: Vec<Value> =
            serde_json::from_slice(&fs::read(directory.join("groups.json"))?)?;
        let mut changed = false;
        for group in &mut groups {
            changed |= edit(group);
        }
        if changed {
            let mut staged = NamedTempFile::new_in(directory)?;
            staged.write_all(&serde_json::to_vec(&groups)?)?;
            staged.as_file().sync_all()?;
            publish(staged, directory, "groups.json")?;
        }
        return Ok(());
    }
    let mut db = open_settled_registry(directory)?;
    let groups: Vec<Value> =
        serde_json::from_str(&fs::read_to_string(directory.join("groups.json"))?)?;
    for (index, mut group) in groups.into_iter().enumerate() {
        if !edit(&mut group) {
            continue;
        }
        let tx = sql(db.transaction_with_behavior(TransactionBehavior::Immediate))?;
        let revision = checked_generation(directory, &tx)?;
        checked_roster(directory, &tx, FILE, "bot", revision.1)?;
        checked_roster(directory, &tx, "groups.json", "group", revision.1)?;
        let previous = fs::read_to_string(directory.join("groups.json"))?;
        let records: Vec<&RawValue> = serde_json::from_str(&previous)?;
        group["threadsIn"]["generation"] = json!(revision.1 + 1);
        let replacement = group.to_string();
        let records: Vec<_> = records
            .iter()
            .enumerate()
            .map(|(at, record)| {
                if at == index {
                    replacement.as_str()
                } else {
                    record.get()
                }
            })
            .collect();
        let hash = roster_hash(&records);
        let staged = stage_roster_records(directory, &records)?;
        let mut history = history_for(&tx, Roster::Groups)?;
        history.retain(|entry| entry.hash != hash);
        history.push(HashEntry {
            hash: hash.clone(),
            state: HashState::Pending,
        });
        write_history(&tx, Roster::Groups, &history)?;
        let undo = json!({"files": [{"file": "groups", "pendingHash": hash, "previousText": previous}], "rows": [], "tombstones": []});
        sql(tx.execute(
            "INSERT INTO registry_meta(key,value) VALUES ('undo', ?1)",
            [undo.to_string()],
        ))?;
        set_generation(&tx, revision.1 + 1)?;
        let marker = Generation::new(revision.0, revision.1 + 1).stage(directory)?;
        sql(tx.commit())?;
        if let Err(error) = publish(marker, directory, GENERATION) {
            return abandon(directory, &mut db, error);
        }
        if let Err(error) = staged.persist(directory.join("groups.json")) {
            return abandon(directory, &mut db, error.error);
        }
        recover_append(directory, &mut db)?;
    }
    Ok(())
}

pub(super) fn delete(
    lease: &mut WorkspaceLease,
    bot: &str,
    checkpoint: impl Fn(Phase),
) -> io::Result<()> {
    lease.ensure_current()?;
    let directory = lease.directory();
    if inline::is_inline(directory)? {
        let mut records: Vec<Value> = serde_json::from_slice(&fs::read(directory.join(FILE))?)?;
        records.retain(|record| record["id"] != bot);
        return inline::write(lease, &records);
    }
    let mut db = open_settled_registry(directory)?;
    sql(db.pragma_update(None, "synchronous", "FULL"))?;
    sql(db.pragma_update(None, "fullfsync", true))?;
    recover_append(directory, &mut db)?;
    let tx = sql(db.transaction_with_behavior(TransactionBehavior::Immediate))?;
    let (database, generation) = checked_generation(directory, &tx)?;
    let roster = checked_roster(directory, &tx, FILE, "bot", generation)?;
    checked_roster(directory, &tx, "groups.json", "group", generation)?;
    if !roster.iter().any(|record| record["id"] == bot) {
        return Err(io::Error::new(io::ErrorKind::NotFound, "no such bot"));
    }
    let previous = read_roster(directory, Roster::Bots)?.ok_or_else(|| invalid("missing bots"))?;
    let records: Vec<&RawValue> = serde_json::from_str(&previous)?;
    let retained: Vec<_> = records
        .iter()
        .filter(|record| {
            serde_json::from_str::<Value>(record.get()).expect("checked roster")["id"] != bot
        })
        .map(|record| record.get())
        .collect();
    let hash = roster_hash(&retained);
    let staged = stage_roster_records(directory, &retained)?;
    let rows = {
        let mut query = sql(tx.prepare(
            "SELECT thread_id, seq, record FROM threads WHERE owner_kind = 'bot' AND owner_id = ?1",
        ))?;
        sql(query.query_map([bot], |row| Ok(json!({
            "id": row.get::<_, String>(0)?,
            "prev": {"kind": "bot", "owner": bot, "seq": row.get::<_, i64>(1)?, "record": row.get::<_, String>(2)?}
        }))))?.collect::<Result<Vec<_>, _>>().map_err(io::Error::other)?
    };
    let prior_at: Option<i64> = sql(tx
        .query_row(
            "SELECT at FROM tombstones WHERE kind = 'bot' AND id = ?1",
            [bot],
            |row| row.get(0),
        )
        .optional())?;
    sql(tx.execute(
        "DELETE FROM threads WHERE owner_kind = 'bot' AND owner_id = ?1",
        [bot],
    ))?;
    sql(tx.execute("INSERT INTO tombstones(kind, id, at) VALUES ('bot', ?1, ?2) ON CONFLICT(kind, id) DO UPDATE SET at = excluded.at", (bot, timestamp()?)))?;
    let mut history = history_for(&tx, Roster::Bots)?;
    history.retain(|entry| entry.hash != hash);
    history.push(HashEntry {
        hash: hash.clone(),
        state: HashState::Pending,
    });
    write_history(&tx, Roster::Bots, &history)?;
    let undo = json!({"files": [{"file": "bots", "pendingHash": hash, "previousText": previous}], "rows": rows,
        "tombstones": [{"kind": "bot", "id": bot, "prevAt": prior_at}]});
    sql(tx.execute(
        "INSERT INTO registry_meta(key, value) VALUES ('undo', ?1)",
        [undo.to_string()],
    ))?;
    set_generation(&tx, generation + 1)?;
    let marker = Generation::new(database, generation + 1).stage(directory)?;
    sql(tx.commit())?;
    checkpoint(Phase::RowsCommitted);
    if let Err(error) = publish(marker, directory, GENERATION) {
        return abandon(directory, &mut db, error);
    }
    if let Err(error) = staged.persist(directory.join(FILE)) {
        return abandon(directory, &mut db, error.error);
    }
    checkpoint(Phase::RosterPublished);
    recover_append(directory, &mut db)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deleting_a_bot_leaves_it_in_no_room_of_an_inline_workspace() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("data-format.json"), r#"{"format":2}"#).unwrap();
        let rooms = json!([
            {"id": "first", "memberIds": ["gone", "a"]},
            {"id": "second", "memberIds": ["b", "gone"]},
            {"id": "untouched", "memberIds": ["c"]},
        ]);
        fs::write(dir.path().join("groups.json"), rooms.to_string()).unwrap();
        let lease = WorkspaceLease::acquire(dir.path()).unwrap();

        prune_groups(&lease, "gone").unwrap();

        let saved: Value =
            serde_json::from_slice(&fs::read(dir.path().join("groups.json")).unwrap()).unwrap();
        let members: Vec<&Value> = saved
            .as_array()
            .unwrap()
            .iter()
            .map(|room| &room["memberIds"])
            .collect();
        assert_eq!(members, [&json!(["a"]), &json!(["b"]), &json!(["c"])]);
    }
}
