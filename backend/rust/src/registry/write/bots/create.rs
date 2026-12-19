use super::*;

pub fn create_personal_bot(lease: &WorkspaceLease, record: &Value) -> io::Result<Value> {
    lease.ensure_current()?;
    let id = record["id"]
        .as_str()
        .ok_or_else(|| invalid("invalid bot id"))?;
    let thread = record["threadId"]
        .as_str()
        .ok_or_else(|| invalid("invalid conversation id"))?;
    let task = record["tasks"]
        .as_array()
        .filter(|tasks| tasks.len() == 1)
        .and_then(|tasks| tasks.first())
        .filter(|task| task["threadId"] == thread)
        .ok_or_else(|| invalid("invalid initial conversation"))?;
    let mut created = record.clone();
    if super::super::inline::is_inline(lease.directory())? {
        super::super::inline::prepend_bot(lease, &created)?;
        created["mainThreadKept"] = json!({"id": thread});
        super::profile::patch_bot_profile(
            lease,
            id,
            thread,
            &serde_json::Map::from_iter([(
                "mainThreadKept".into(),
                created["mainThreadKept"].clone(),
            )]),
        )?;
        return Ok(created);
    }
    let directory = lease.directory();
    let mut db = open_settled_registry(directory)?;
    sql(db.pragma_update(None, "synchronous", "FULL"))?;
    sql(db.pragma_update(None, "fullfsync", true))?;
    recover_append(directory, &mut db)?;
    for keep in [false, true] {
        let tx = sql(db.transaction_with_behavior(TransactionBehavior::Immediate))?;
        let (database, generation) = checked_generation(directory, &tx)?;
        let mut bots = checked_roster(directory, &tx, FILE, "bot", generation)?;
        let previous_text = read_roster(directory, Roster::Bots)?;
        let previous_records: Vec<&RawValue> =
            serde_json::from_str(previous_text.as_deref().unwrap_or("[]"))?;
        let prior = roster_hash(
            &previous_records
                .iter()
                .map(|row| row.get())
                .collect::<Vec<_>>(),
        );
        let next = generation + 1;
        if keep {
            created["mainThreadKept"] = json!({"id": thread});
        } else {
            if bots
                .iter()
                .any(|bot| bot["id"] == id || bot["threadId"] == thread)
            {
                return Err(invalid("bot identity is already used"));
            }
            sql(tx.execute("INSERT INTO threads(thread_id, owner_kind, owner_id, seq, record) VALUES (?1, 'bot', ?2, 0, ?3)",
                params![thread, id, task.to_string()]))?;
        }
        let mut stored = created.clone();
        let fields = stored
            .as_object_mut()
            .ok_or_else(|| invalid("invalid bot record"))?;
        for field in ["tasks", "unread", "resumeCursors"] {
            fields.shift_remove(field);
        }
        if keep {
            bots[0] = stored;
        } else {
            bots.insert(0, stored);
        }
        for bot in &mut bots {
            bot["threadsIn"] = json!({"generation": next});
        }
        let records: Vec<String> = bots.iter().map(Value::to_string).collect();
        let refs: Vec<&str> = records.iter().map(String::as_str).collect();
        let hash = roster_hash(&refs);
        let staged = stage_roster_records(directory, &refs)?;
        let mut history = history_for(&tx, Roster::Bots)?;
        history.retain(|entry| entry.hash != hash);
        history.push(HashEntry {
            hash: hash.clone(),
            state: HashState::Pending,
        });
        write_history(&tx, Roster::Bots, &history)?;
        let marker = Generation::new(database, next).stage(directory)?;
        let undo = Undo {
            rust_bot_append: if keep { 3 } else { 2 },
            rust_previous_hash: None,
            files: vec![UndoFile {
                file: Roster::Bots,
                pending_hash: hash,
                previous_text,
                rust_previous_hash: Some(prior),
            }],
            rows: if keep {
                vec![]
            } else {
                vec![UndoRow {
                    id: thread.into(),
                    prev: None,
                }]
            },
            tombstones: [],
            rust_department: None,
        };
        sql(tx.execute(
            "INSERT INTO registry_meta(key, value) VALUES ('undo', ?1)",
            [serde_json::to_string(&undo)?],
        ))?;
        set_generation(&tx, next)?;
        sql(tx.commit())?;
        if let Err(error) =
            publish(marker, directory, GENERATION).and_then(|()| publish(staged, directory, FILE))
        {
            return abandon(directory, &mut db, error);
        }
        recover_append(directory, &mut db)?;
    }
    Ok(created)
}
