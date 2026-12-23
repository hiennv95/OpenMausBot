use crate::botmrr::install::{InstallSkip, PackageRoutine, PackageSkill};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub(super) struct SkillTarget<'a> {
    pub bot_id: &'a str,
    pub skill: &'a PackageSkill,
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

fn install_skill(
    dir: &Path,
    package_id: &str,
    imported_at: &str,
    target: &SkillTarget<'_>,
) -> io::Result<()> {
    let skill = target.skill;
    let root = dir.join("workspaces").join(target.bot_id).join("skills");
    fs::create_dir_all(root.join(&skill.name))?;
    set_mode(&root, 0o700)?;
    set_mode(&root.join(&skill.name), 0o700)?;
    let document = root.join(&skill.name).join("SKILL.md");
    fs::write(&document, skill.instructions.as_bytes())?;
    set_mode(&document, 0o600)?;
    let state_dir = dir.join("skill-state").join(target.bot_id);
    fs::create_dir_all(&state_dir)?;
    set_mode(&state_dir, 0o700)?;
    let manifest = state_dir.join("skills.json");
    let mut entries: Map<String, Value> = match fs::read(&manifest) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Map::new(),
        Err(error) => return Err(error),
    };
    let mut entry = Map::from_iter([
        ("description".to_owned(), json!(skill.description)),
        ("enabled".to_owned(), json!(false)),
        ("source".to_owned(), json!(format!("package:{package_id}"))),
        (
            "sha256".to_owned(),
            json!(format!(
                "{:x}",
                Sha256::digest(skill.instructions.as_bytes())
            )),
        ),
        ("importedAt".to_owned(), json!(imported_at)),
        ("warnings".to_owned(), json!([])),
        ("skippedFiles".to_owned(), json!([])),
    ]);
    if let Some(license) = &skill.license {
        entry.insert("license".to_owned(), json!(license));
    }
    if let Some(compatibility) = &skill.compatibility {
        entry.insert("compatibility".to_owned(), json!(compatibility));
    }
    entries.insert(skill.name.clone(), Value::Object(entry));
    fs::write(
        &manifest,
        serde_json::to_string(&entries).map_err(io::Error::other)?,
    )?;
    set_mode(&manifest, 0o600)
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
    skills: &[SkillTarget<'_>],
    routines: &[RoutineTarget<'_>],
    written: &mut Vec<PathBuf>,
) -> io::Result<Vec<Value>> {
    for skill in skills {
        for parent in ["workspaces", "skill-state"] {
            let folder = dir.join(parent).join(skill.bot_id);
            if !written.contains(&folder) {
                written.push(folder);
            }
        }
        install_skill(dir, package_id, imported_at, skill)?;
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
