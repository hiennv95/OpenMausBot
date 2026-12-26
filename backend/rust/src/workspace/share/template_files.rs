use super::bot_files::{install_skill, write_seed};
use crate::botmrr::install::{InstallSkip, PackageRoutine, PackageSkill};
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeMap,
    fs, io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub(super) struct SkillTarget<'a> {
    pub bot_id: &'a str,
    pub skill: &'a PackageSkill,
}

pub(super) struct SeedTarget<'a> {
    pub bot_id: &'a str,
    pub memory: &'a BTreeMap<String, String>,
}

pub(super) struct RoutineTarget<'a> {
    pub plan: &'a PackageRoutine,
    pub bot_id: &'a str,
    pub group_id: Option<&'a str>,
}

pub(super) fn read_routines_file(dir: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(dir.join("routines.json")) {
        Ok(bytes) => {
            let parsed: Value = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
            if parsed.get("routines").and_then(Value::as_array).is_none() {
                return Err(io::Error::other("routines file is not a routine list"));
            }
            Ok(Some(bytes))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

fn routine_row(target: &RoutineTarget<'_>, now_ms: u64) -> Value {
    let plan = target.plan;
    let mut row = Map::from_iter([
        ("id".to_owned(), json!(Uuid::new_v4().to_string())),
        ("name".to_owned(), json!(plan.name)),
        ("prompt".to_owned(), json!(plan.prompt)),
        (
            "target".to_owned(),
            json!(if plan.room.is_some() {
                "room-goal"
            } else {
                "bot"
            }),
        ),
        ("botId".to_owned(), json!(target.bot_id)),
        ("runOn".to_owned(), json!(plan.run_on)),
        ("enabled".to_owned(), json!(false)),
        ("schedule".to_owned(), plan.schedule.clone()),
        ("durationMinutes".to_owned(), json!(plan.duration_minutes)),
        ("nextRunAt".to_owned(), Value::Null),
        ("createdAt".to_owned(), json!(now_ms)),
        ("updatedAt".to_owned(), json!(now_ms)),
    ]);
    if let Some(group) = target.group_id {
        row.insert("groupId".to_owned(), json!(group));
    }
    if let Some(timeout) = plan.timeout_minutes {
        row.insert("timeoutMinutes".to_owned(), json!(timeout));
    }
    if plan.overlap_queue {
        row.insert("overlap".to_owned(), json!("queue"));
    }
    if plan.continuity {
        row.insert("continuity".to_owned(), json!(true));
    }
    if plan.same_conversation {
        row.insert("sameConversation".to_owned(), json!(true));
    }
    if plan.run_on_startup {
        row.insert("runOnStartup".to_owned(), json!(true));
    }
    Value::Object(row)
}

pub(super) fn write_package_files(
    dir: &Path,
    now_ms: u64,
    imported_at: &str,
    package_id: &str,
    (skills, seeds): (&[SkillTarget<'_>], &[SeedTarget<'_>]),
    routines: &[RoutineTarget<'_>],
    written: &mut Vec<PathBuf>,
) -> io::Result<Vec<Value>> {
    let owners = skills
        .iter()
        .map(|skill| skill.bot_id)
        .chain(seeds.iter().map(|seed| seed.bot_id));
    for bot in owners {
        for parent in ["workspaces", "skill-state"] {
            let folder = dir.join(parent).join(bot);
            if !written.contains(&folder) {
                written.push(folder);
            }
        }
    }
    for target in skills {
        install_skill(dir, target.bot_id, package_id, imported_at, target.skill)?;
    }
    for seed in seeds {
        write_seed(dir, seed.bot_id, seed.memory)?;
    }
    let mut rows = Vec::with_capacity(routines.len());
    if !routines.is_empty() {
        let path = dir.join("routines.json");
        let mut document: Value = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                json!({ "version": 1, "routines": [], "runs": [] })
            }
            Err(error) => return Err(error),
        };
        let existing = document
            .get_mut("routines")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| io::Error::other("routines file is not a routine list"))?;
        for target in routines {
            let row = routine_row(target, now_ms);
            rows.push(row.clone());
            existing.insert(0, row);
        }
        fs::write(
            &path,
            serde_json::to_string(&document).map_err(io::Error::other)?,
        )?;
        set_mode(&path, 0o600)?;
    }
    Ok(rows)
}

/// Removes the folders of bots that were never added, and puts the routines back.
pub(super) fn remove_package_files(dir: &Path, folders: &[PathBuf], backup: &Option<Vec<u8>>) {
    for folder in folders {
        fs::remove_dir_all(folder).ok();
    }
    let path = dir.join("routines.json");
    match backup {
        Some(bytes) => {
            fs::write(&path, bytes).ok();
        }
        None => {
            fs::remove_file(&path).ok();
        }
    }
}

type SavedPicture = (usize, PathBuf, &'static str);

/// Writes each bot's picture as a new attachment, mode 0600. `None`, with nothing left written, when the attachment
/// store has no room for them.
pub(super) fn save_pictures<'a>(
    dir: &Path,
    pictures: impl Iterator<Item = (usize, &'a PackagePicture)>,
) -> io::Result<Option<Vec<SavedPicture>>> {
    let pictures: Vec<_> = pictures.collect();
    if pictures.is_empty() {
        return Ok(Some(Vec::new()));
    }
    let folder = dir.join("attachments");
    let open = attachments::ensure_dir(&folder)?;
    let needed: u64 = pictures.iter().map(|(_, p)| p.bytes.len() as u64).sum();
    if attachments::store_usage(&open).saturating_add(needed) > attachments::attachments_max_bytes()
    {
        return Ok(None);
    }
    let mut saved = Vec::with_capacity(pictures.len());
    for (index, picture) in pictures {
        let path = folder.join(format!("{}{}", uuid::Uuid::new_v4(), picture.extension));
        let written = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .and_then(|mut file| {
                file.write_all(&picture.bytes)?;
                file.sync_all()
            });
        saved.push((index, path, picture.crop));
        if let Err(cause) = written {
            remove_pictures(&saved);
            return Err(cause);
        }
    }
    Ok(Some(saved))
}

pub(super) fn remove_pictures(saved: &[(usize, PathBuf, &str)]) {
    for (_, path, _) in saved {
        fs::remove_file(path).ok();
    }
}

pub(super) fn skip_list(skipped: &[InstallSkip]) -> Vec<Value> {
    skipped
        .iter()
        .map(|skip| json!({ "part": skip.part, "reason": skip.reason }))
        .collect()
}

pub(super) fn now_ms() -> io::Result<u64> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis().min(u128::from(u64::MAX)) as u64)
        .map_err(io::Error::other)
}

pub(super) fn imported_at(now_ms: u64) -> String {
    let days = (now_ms / 86_400_000) as i64;
    let time = now_ms % 86_400_000;
    let (year, month, day) = civil_date(days + 719_468);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        time / 3_600_000,
        (time / 60_000) % 60,
        (time / 1_000) % 60,
        time % 1_000,
    )
}

fn civil_date(days: i64) -> (i64, u32, u32) {
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    (
        if month <= 2 { year + 1 } else { year },
        month as u32,
        day as u32,
    )
}
