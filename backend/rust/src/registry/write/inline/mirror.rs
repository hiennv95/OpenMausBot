use super::*;
use base64::engine::general_purpose::STANDARD;
use std::collections::HashMap;
use std::time::Duration;

fn identity(bots: &[Value]) -> String {
    let mut file = Sha256::new();
    file.update(format!("{}\0", bots.len()));
    for bot in bots {
        let mut owner = Sha256::new();
        if let Some(tasks) = bot["tasks"].as_array() {
            let mut head = String::from("{");
            let mut tail = String::new();
            let mut split = false;
            for (index, (key, value)) in bot.as_object().expect("bot record").iter().enumerate() {
                let part = if split { &mut tail } else { &mut head };
                if index != 0 {
                    part.push(',');
                }
                part.push_str(&serde_json::to_string(key).expect("key string"));
                part.push(':');
                if key == "tasks" {
                    split = true;
                } else {
                    part.push_str(&value.to_string());
                }
            }
            tail.push('}');
            owner.update(b"S\0");
            owner.update(head);
            owner.update(b"\0");
            owner.update(tail);
            owner.update(b"\0");
            for task in tasks {
                owner.update(STANDARD.encode(Sha256::digest(task.to_string())));
            }
        } else {
            owner.update(b"N\0");
            owner.update(bot.to_string());
        }
        file.update(STANDARD.encode(owner.finalize()));
    }
    format!("{:x}", file.finalize())
}

pub(super) fn refresh(directory: &Path, bots: &[Value]) -> io::Result<()> {
    if std::env::var("OMB_THREAD_ROWS").is_ok_and(|mode| mode.trim() == "off") {
        return Ok(());
    }
    let path = directory.join("registry.db");
    if !path.try_exists()? {
        return Ok(());
    }
    let mut db = sql(Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE,
    ))?;
    sql(db.busy_timeout(Duration::from_millis(100)))?;
    let version: i64 = sql(db.query_row("PRAGMA user_version", [], |row| row.get(0)))?;
    if version != 2 {
        return Ok(());
    }
    let layout: Option<String> = sql(db
        .query_row(
            "SELECT value FROM registry_meta WHERE key = 'layout'",
            [],
            |row| row.get(0),
        )
        .optional())?;
    if !layout.is_some_and(|value| value == "json" || value == "\"json\"") {
        return Ok(());
    }
    sql(db.execute_batch("PRAGMA synchronous=NORMAL; PRAGMA fullfsync=ON; PRAGMA checkpoint_fullfsync=ON; PRAGMA wal_autocheckpoint=0;"))?;
    let tx = sql(db.transaction_with_behavior(TransactionBehavior::Immediate))?;
    let mut expected = HashSet::new();
    for bot in bots {
        let Some(owner) = bot["id"].as_str() else {
            continue;
        };
        let old: HashMap<String, i64> = {
            let mut query = sql(tx.prepare(
                "SELECT thread_id, seq FROM threads WHERE owner_kind = 'bot' AND owner_id = ?1",
            ))?;
            sql(sql(query.query_map([owner], |row| Ok((row.get(0)?, row.get(1)?))))?.collect())?
        };
        let tasks = bot["tasks"].as_array().map(Vec::as_slice).unwrap_or(&[]);
        let kept: Vec<_> = tasks
            .iter()
            .enumerate()
            .filter_map(|(index, task)| {
                old.get(task["threadId"].as_str()?).map(|seq| (index, *seq))
            })
            .collect();
        let ordered = !kept.is_empty()
            && kept.windows(2).all(|pair| pair[0].1 < pair[1].1)
            && tasks[kept[0].0..=kept.last().expect("kept").0]
                .iter()
                .all(|task| {
                    task["threadId"]
                        .as_str()
                        .is_some_and(|id| old.contains_key(id))
                });
        for (index, task) in tasks.iter().enumerate() {
            let Some(id) = task["threadId"].as_str() else {
                continue;
            };
            if !expected.insert(id.to_owned()) {
                continue;
            }
            let seq = if !ordered {
                index as i64
            } else if let Some(seq) = old.get(id) {
                *seq
            } else if index < kept[0].0 {
                kept[0].1 - (kept[0].0 - index) as i64
            } else {
                let last = kept.last().expect("kept");
                last.1 + (index - last.0) as i64
            };
            sql(tx.execute("INSERT INTO threads(thread_id, owner_kind, owner_id, seq, record) VALUES (?1, 'bot', ?2, ?3, ?4)
                ON CONFLICT(thread_id) DO UPDATE SET owner_kind='bot', owner_id=excluded.owner_id, seq=excluded.seq, record=excluded.record
                WHERE threads.owner_kind != 'bot' OR threads.owner_id != excluded.owner_id OR threads.seq != excluded.seq OR threads.record != excluded.record",
                (id, owner, seq, task.to_string())))?;
        }
    }
    let existing: Vec<String> = {
        let mut query = sql(tx.prepare("SELECT thread_id FROM threads WHERE owner_kind = 'bot'"))?;
        sql(sql(query.query_map([], |row| row.get(0)))?.collect())?
    };
    for id in existing {
        if !expected.contains(&id) {
            sql(tx.execute(
                "DELETE FROM threads WHERE thread_id = ?1 AND owner_kind = 'bot'",
                [id],
            ))?;
        }
    }
    sql(tx.execute("INSERT INTO registry_meta(key,value) VALUES ('identity.bots',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [identity(bots)]))?;
    sql(tx.commit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flipped_and_unknown_shadow_schemas_are_never_written() {
        for version in [1, 3, 4] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("registry.db");
            let db = Connection::open(&path).unwrap();
            db.pragma_update(None, "user_version", version).unwrap();
            drop(db);
            let before = fs::read(&path).unwrap();
            refresh(dir.path(), &[]).unwrap();
            assert_eq!(fs::read(&path).unwrap(), before);
        }
    }

    #[test]
    fn a_shadow_write_failure_keeps_json_authoritative_and_the_next_save_retries() {
        let dir = tempfile::tempdir().unwrap();
        let db = Connection::open(dir.path().join("registry.db")).unwrap();
        db.execute_batch("PRAGMA user_version=2;
            CREATE TABLE registry_meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);
            INSERT INTO registry_meta VALUES('layout','json'),('identity.bots','old');
            CREATE TABLE threads(thread_id TEXT PRIMARY KEY,owner_kind TEXT,owner_id TEXT,seq INTEGER,record TEXT);
            INSERT INTO threads VALUES('thread','bot','bot',0,'{}');
            CREATE TRIGGER fail BEFORE UPDATE ON threads BEGIN SELECT RAISE(ABORT,'fixture write failure'); END;").unwrap();
        let bots = vec![json!({"id":"bot","tasks":[{"threadId":"thread","title":"new title"}]})];
        let lease = WorkspaceLease::acquire(dir.path()).unwrap();
        super::super::write(&lease, &bots).unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join("bots.json")).unwrap(),
            serde_json::to_string(&bots).unwrap()
        );
        assert_eq!(
            db.query_row(
                "SELECT value FROM registry_meta WHERE key='identity.bots'",
                [],
                |row| row.get::<_, String>(0)
            )
            .unwrap(),
            "old"
        );
        assert_eq!(
            db.query_row("SELECT record FROM threads", [], |row| row
                .get::<_, String>(0))
                .unwrap(),
            "{}"
        );
        db.execute_batch("DROP TRIGGER fail").unwrap();
        super::super::write(&lease, &bots).unwrap();
        assert_eq!(
            db.query_row("SELECT record FROM threads", [], |row| row
                .get::<_, String>(0))
                .unwrap(),
            bots[0]["tasks"][0].to_string()
        );
        assert_eq!(
            db.query_row(
                "SELECT value FROM registry_meta WHERE key='identity.bots'",
                [],
                |row| row.get::<_, String>(0)
            )
            .unwrap(),
            identity(&bots)
        );
    }
}
