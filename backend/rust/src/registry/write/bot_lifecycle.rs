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
        if edit(&mut group) {
            replace_groups(directory, &mut db, |records, generation| {
                group["threadsIn"]["generation"] = json!(generation);
                records[index] = group.to_string();
                Ok(())
            })?;
        }
    }
    Ok(())
}

/// One save of a flipped folder's rooms, journaled as Node journals its own; `change` is given the generation it makes.
fn replace_groups(
    directory: &Path,
    db: &mut Connection,
    change: impl FnOnce(&mut Vec<String>, u64) -> io::Result<()>,
) -> io::Result<()> {
    let tx = sql(db.transaction_with_behavior(TransactionBehavior::Immediate))?;
    let revision = checked_generation(directory, &tx)?;
    checked_roster(directory, &tx, FILE, "bot", revision.1)?;
    checked_roster(directory, &tx, "groups.json", "group", revision.1)?;
    let previous = fs::read_to_string(directory.join("groups.json"))?;
    let kept: Vec<&RawValue> = serde_json::from_str(&previous)?;
    let mut records: Vec<String> = kept.iter().map(|record| record.get().to_owned()).collect();
    change(&mut records, revision.1 + 1)?;
    let records: Vec<&str> = records.iter().map(String::as_str).collect();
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
        return abandon(directory, db, error);
    }
    if let Err(error) = staged.persist(directory.join("groups.json")) {
        return abandon(directory, db, error.error);
    }
    recover_append(directory, db)
}

/// The rooms in the order of `ids`, which names each of them once (Node's `reorderGroups`).
pub fn reorder_rooms(lease: &WorkspaceLease, ids: &[String]) -> io::Result<()> {
    lease.ensure_current()?;
    let directory = lease.directory();
    let order = |records: &mut Vec<String>| -> io::Result<()> {
        let mut placed = Vec::with_capacity(records.len());
        for record in records.drain(..) {
            let id = serde_json::from_str::<Value>(&record)?["id"].clone();
            let at = ids
                .iter()
                .position(|known| id == known.as_str())
                .ok_or_else(|| invalid("the new order leaves out a room"))?;
            placed.push((at, record));
        }
        if placed.len() != ids.len() {
            return Err(invalid("the new order names a room that is not here"));
        }
        placed.sort_by_key(|(at, _)| *at);
        records.extend(placed.into_iter().map(|(_, record)| record));
        Ok(())
    };
    if inline::is_inline(directory)? {
        return write_inline_groups(lease, |records| order(records));
    }
    let mut db = open_settled_registry(directory)?;
    replace_groups(directory, &mut db, |records, _| order(records))
}

/// Takes a room out of the registry with its conversations' rows (Node's `registry.deleteOwner`).
pub fn delete_room(lease: &WorkspaceLease, room: &str) -> io::Result<()> {
    lease.ensure_current()?;
    if inline::is_inline(lease.directory())? {
        return write_inline_groups(lease, |records| {
            let before = records.len();
            let mut kept = Vec::with_capacity(before);
            for record in records.drain(..) {
                if serde_json::from_str::<Value>(&record)?["id"] != room {
                    kept.push(record);
                }
            }
            *records = kept;
            if records.len() == before {
                return Err(io::Error::new(io::ErrorKind::NotFound, "no such room"));
            }
            Ok(())
        });
    }
    delete_owner(lease, Roster::Groups, room, |_| {})
}

fn write_inline_groups(
    lease: &WorkspaceLease,
    change: impl FnOnce(&mut Vec<String>) -> io::Result<()>,
) -> io::Result<()> {
    let directory = lease.directory();
    let previous = fs::read_to_string(directory.join("groups.json"))?;
    let kept: Vec<&RawValue> = serde_json::from_str(&previous)?;
    let mut records: Vec<String> = kept.iter().map(|record| record.get().to_owned()).collect();
    change(&mut records)?;
    let mut staged = NamedTempFile::new_in(directory)?;
    write!(staged, "[{}]", records.join(","))?;
    staged.as_file().sync_all()?;
    lease.ensure_current()?;
    publish(staged, directory, "groups.json")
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
    delete_owner(lease, Roster::Bots, bot, checkpoint)
}

fn delete_owner(
    lease: &WorkspaceLease,
    kind: Roster,
    owner: &str,
    checkpoint: impl Fn(Phase),
) -> io::Result<()> {
    let directory = lease.directory();
    let mut db = open_settled_registry(directory)?;
    sql(db.pragma_update(None, "synchronous", "FULL"))?;
    sql(db.pragma_update(None, "fullfsync", true))?;
    recover_append(directory, &mut db)?;
    let tx = sql(db.transaction_with_behavior(TransactionBehavior::Immediate))?;
    let (database, generation) = checked_generation(directory, &tx)?;
    let bots = checked_roster(directory, &tx, FILE, "bot", generation)?;
    let groups = checked_roster(directory, &tx, "groups.json", "group", generation)?;
    let (roster, owner_kind, file) = match kind {
        Roster::Bots => (bots, "bot", "bots"),
        Roster::Groups => (groups, "group", "groups"),
    };
    if !roster.iter().any(|record| record["id"] == owner) {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("no such {owner_kind}"),
        ));
    }
    let previous = read_roster(directory, kind)?.ok_or_else(|| invalid("missing roster"))?;
    let records: Vec<&RawValue> = serde_json::from_str(&previous)?;
    let retained: Vec<_> = records
        .iter()
        .filter(|record| {
            serde_json::from_str::<Value>(record.get()).expect("checked roster")["id"] != owner
        })
        .map(|record| record.get())
        .collect();
    let hash = roster_hash(&retained);
    let staged = stage_roster_records(directory, &retained)?;
    let rows = {
        let mut query = sql(tx.prepare(
            "SELECT thread_id, seq, record FROM threads WHERE owner_kind = ?1 AND owner_id = ?2",
        ))?;
        sql(query.query_map([owner_kind, owner], |row| Ok(json!({
            "id": row.get::<_, String>(0)?,
            "prev": {"kind": owner_kind, "owner": owner, "seq": row.get::<_, i64>(1)?, "record": row.get::<_, String>(2)?}
        }))))?.collect::<Result<Vec<_>, _>>().map_err(io::Error::other)?
    };
    let prior_at: Option<i64> = sql(tx
        .query_row(
            "SELECT at FROM tombstones WHERE kind = ?1 AND id = ?2",
            [owner_kind, owner],
            |row| row.get(0),
        )
        .optional())?;
    sql(tx.execute(
        "DELETE FROM threads WHERE owner_kind = ?1 AND owner_id = ?2",
        [owner_kind, owner],
    ))?;
    sql(tx.execute("INSERT INTO tombstones(kind, id, at) VALUES (?1, ?2, ?3) ON CONFLICT(kind, id) DO UPDATE SET at = excluded.at", (owner_kind, owner, timestamp()?)))?;
    let mut history = history_for(&tx, kind)?;
    history.retain(|entry| entry.hash != hash);
    history.push(HashEntry {
        hash: hash.clone(),
        state: HashState::Pending,
    });
    write_history(&tx, kind, &history)?;
    let undo = json!({"files": [{"file": file, "pendingHash": hash, "previousText": previous}], "rows": rows,
        "tombstones": [{"kind": owner_kind, "id": owner, "prevAt": prior_at}]});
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
    if let Err(error) = staged.persist(directory.join(kind.file())) {
        return abandon(directory, &mut db, error.error);
    }
    checkpoint(Phase::RosterPublished);
    recover_append(directory, &mut db)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inline_rooms(ids: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("data-format.json"), r#"{"format":2}"#).unwrap();
        let rooms: Vec<Value> = ids
            .iter()
            .map(|id| json!({"id": id, "memberIds": ["a"], "kept": {"as": "written"}}))
            .collect();
        fs::write(dir.path().join("groups.json"), json!(rooms).to_string()).unwrap();
        dir
    }

    fn saved_ids(dir: &tempfile::TempDir) -> Vec<String> {
        let saved: Value =
            serde_json::from_slice(&fs::read(dir.path().join("groups.json")).unwrap()).unwrap();
        saved
            .as_array()
            .unwrap()
            .iter()
            .map(|room| {
                assert_eq!(room["kept"], json!({"as": "written"}));
                room["id"].as_str().unwrap().to_owned()
            })
            .collect()
    }

    #[test]
    fn a_deleted_room_alone_leaves_the_file() {
        let dir = inline_rooms(&["x", "y", "z"]);
        let lease = WorkspaceLease::acquire(dir.path()).unwrap();
        delete_room(&lease, "y").unwrap();
        assert_eq!(saved_ids(&dir), ["x", "z"]);
        assert_eq!(
            delete_room(&lease, "y").unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert_eq!(saved_ids(&dir), ["x", "z"]);
    }

    #[test]
    fn a_new_order_must_name_every_room_once() {
        let dir = inline_rooms(&["x", "y", "z"]);
        let lease = WorkspaceLease::acquire(dir.path()).unwrap();
        let ids = |ids: &[&str]| ids.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>();
        reorder_rooms(&lease, &ids(&["z", "x", "y"])).unwrap();
        assert_eq!(saved_ids(&dir), ["z", "x", "y"]);
        assert!(reorder_rooms(&lease, &ids(&["x", "y"])).is_err());
        assert!(reorder_rooms(&lease, &ids(&["x", "y", "z", "gone"])).is_err());
        assert_eq!(saved_ids(&dir), ["z", "x", "y"]);
    }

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
