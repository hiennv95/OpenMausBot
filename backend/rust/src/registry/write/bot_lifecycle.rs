use super::*;

/// Remove an owner before its conversation data, using Node's recoverable registry journal.
pub fn delete_bot(lease: &mut WorkspaceLease, bot: &str) -> io::Result<()> {
    delete(lease, bot, |_| {})
}

fn delete(lease: &mut WorkspaceLease, bot: &str, checkpoint: impl Fn(Phase)) -> io::Result<()> {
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
    let retained: Vec<_> = records.iter().filter(|record| {
        serde_json::from_str::<Value>(record.get()).expect("checked roster")["id"] != bot
    }).map(|record| record.get()).collect();
    let hash = roster_hash(&retained);
    let staged = stage_roster_records(directory, &retained)?;
    let rows = {
        let mut query = sql(tx.prepare("SELECT thread_id, seq, record FROM threads WHERE owner_kind = 'bot' AND owner_id = ?1"))?;
        sql(query.query_map([bot], |row| Ok(json!({
            "id": row.get::<_, String>(0)?,
            "prev": {"kind": "bot", "owner": bot, "seq": row.get::<_, i64>(1)?, "record": row.get::<_, String>(2)?}
        }))))?.collect::<Result<Vec<_>, _>>().map_err(io::Error::other)?
    };
    let prior_at: Option<i64> = sql(tx.query_row("SELECT at FROM tombstones WHERE kind = 'bot' AND id = ?1", [bot], |row| row.get(0)).optional())?;
    sql(tx.execute("DELETE FROM threads WHERE owner_kind = 'bot' AND owner_id = ?1", [bot]))?;
    sql(tx.execute("INSERT INTO tombstones(kind, id, at) VALUES ('bot', ?1, ?2) ON CONFLICT(kind, id) DO UPDATE SET at = excluded.at", (bot, timestamp()?)))?;
    let mut history = history_for(&tx, Roster::Bots)?;
    history.retain(|entry| entry.hash != hash);
    history.push(HashEntry { hash: hash.clone(), state: HashState::Pending });
    write_history(&tx, Roster::Bots, &history)?;
    let undo = json!({"files": [{"file": "bots", "pendingHash": hash, "previousText": previous}], "rows": rows,
        "tombstones": [{"kind": "bot", "id": bot, "prevAt": prior_at}]});
    sql(tx.execute("INSERT INTO registry_meta(key, value) VALUES ('undo', ?1)", [undo.to_string()]))?;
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
