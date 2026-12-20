use super::{
    HashEntry, HashState, Roster, ThreadOwnerKind, UndoRow, history_for, publish, read_roster,
    text_hash, write_history,
};
use crate::registry::write::{
    GENERATION, Generation, MAX_GENERATION, invalid, registry_generation, set_generation, sql,
    timestamp,
};
use rusqlite::{Connection, TransactionBehavior};
use serde::Deserialize;
use serde_json::value::RawValue;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;
use tempfile::NamedTempFile;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Undo {
    files: Vec<UndoFile>,
    rows: Vec<UndoRow>,
    tombstones: Vec<Tombstone>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UndoFile {
    file: Roster,
    pending_hash: String,
    previous_text: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Tombstone {
    kind: ThreadOwnerKind,
    id: String,
    prev_at: Option<i64>,
}

/// Settle the `undo` record pinned Node's flipped registry commits before renaming its roster
/// files (`server/registry-flipped-open.ts` `resolveUndo`, pinned 0674580e).
pub(super) fn settle(directory: &Path, db: &mut Connection, raw: &str) -> io::Result<()> {
    let undo: Undo = serde_json::from_str(raw).map_err(|_| unknown())?;
    let distinct = match undo.files.as_slice() {
        [_] => true,
        [first, second] => first.file != second.file,
        _ => false,
    };
    if !distinct
        || undo.rows.iter().any(|row| row.id.is_empty())
        || undo.tombstones.iter().any(|one| one.id.is_empty())
    {
        return Err(unknown());
    }
    let tx = sql(db.transaction_with_behavior(TransactionBehavior::Immediate))?;
    let (database, generation) = registry_generation(directory, &tx)?;
    let mut renamed = Vec::with_capacity(undo.files.len());
    for file in &undo.files {
        renamed.push(match read_roster(directory, file.file)? {
            Some(text) => text_hash(Some(&text))? == file.pending_hash,
            None => false,
        });
    }

    let settled = if renamed.iter().all(|done| *done) {
        File::open(directory)?.sync_all()?;
        for file in &undo.files {
            let mut history = history_for(&tx, file.file)?;
            match history
                .iter_mut()
                .find(|entry| entry.hash == file.pending_hash)
            {
                Some(entry) => entry.state = HashState::Accepted,
                None => history.push(HashEntry {
                    hash: file.pending_hash.clone(),
                    state: HashState::Accepted,
                }),
            }
            write_history(&tx, file.file, &history)?;
        }
        generation
    } else {
        for (file, _) in undo.files.iter().zip(&renamed).filter(|(_, done)| **done) {
            put_back(directory, file)?;
        }
        for row in &undo.rows {
            match &row.prev {
                None => sql(tx.execute("DELETE FROM threads WHERE thread_id = ?1", [&row.id]))?,
                Some(prev) => sql(tx.execute(
                    "INSERT INTO threads(thread_id, owner_kind, owner_id, seq, record)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(thread_id) DO UPDATE SET owner_kind = excluded.owner_kind,
                     owner_id = excluded.owner_id, seq = excluded.seq, record = excluded.record",
                    (
                        &row.id,
                        prev.kind.as_str(),
                        &prev.owner,
                        prev.seq,
                        &prev.record,
                    ),
                ))?,
            };
        }
        for one in &undo.tombstones {
            match one.prev_at {
                None => sql(tx.execute(
                    "DELETE FROM tombstones WHERE kind = ?1 AND id = ?2",
                    (one.kind.as_str(), &one.id),
                ))?,
                Some(at) => sql(tx.execute(
                    "INSERT INTO tombstones(kind, id, at) VALUES (?1, ?2, ?3)
                     ON CONFLICT(kind, id) DO UPDATE SET at = excluded.at",
                    (one.kind.as_str(), &one.id, at),
                ))?,
            };
        }
        for file in &undo.files {
            let mut history = history_for(&tx, file.file)?;
            history.retain(|entry| {
                entry.hash != file.pending_hash || !matches!(entry.state, HashState::Pending)
            });
            write_history(&tx, file.file, &history)?;
        }
        let next = generation
            .checked_add(1)
            .filter(|value| *value <= MAX_GENERATION)
            .ok_or_else(|| invalid("registry generation exhausted"))?;
        set_generation(&tx, next)?;
        next
    };
    sql(tx.execute("DELETE FROM registry_meta WHERE key = 'undo'", []))?;
    sql(tx.commit())?;

    let evidence = Generation::new(database, settled)
        .stage(directory)
        .and_then(|staged| {
            staged
                .persist(directory.join(GENERATION))
                .map_err(|error| error.error)
        });
    if let Err(cause) = evidence {
        eprintln!("registry save settled with older generation evidence: {cause}");
    }
    Ok(())
}

fn put_back(directory: &Path, file: &UndoFile) -> io::Result<()> {
    let name = file.file.file();
    let Some(text) = &file.previous_text else {
        let aside = directory.join(format!("{name}.aside-{}", timestamp()?));
        if !aside.try_exists()? {
            fs::rename(directory.join(name), aside)?;
        }
        return File::open(directory)?.sync_all();
    };
    serde_json::from_str::<Vec<&RawValue>>(text).map_err(|_| unknown())?;
    let mut staged = NamedTempFile::new_in(directory)?;
    staged.write_all(text.as_bytes())?;
    staged.as_file().sync_all()?;
    publish(staged, directory, name)
}

fn unknown() -> io::Error {
    invalid("workspace has pending registry recovery of a shape Rust does not settle")
}
