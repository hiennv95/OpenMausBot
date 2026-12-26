use super::*;

const JOURNAL: &str = "rust-inline-append.json";
const ROOMS: &str = "groups.json";
const SECTIONS: &str = "section-contexts.json";
const ROUTINES: &str = "routines.json";
const MAX_MANAGED: usize = 100;
const MAX_JOURNAL: u64 = 64 * 1024 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    version: u8,
    files: Vec<JournalFile>,
    #[serde(default)]
    bots: Vec<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct JournalFile {
    name: String,
    before: Option<String>,
    after: Option<String>,
}

/// Security invariant: a bot installed from a template asks before it acts, on every format.
fn ask_first(record: &mut Value) {
    record["approvalMode"] = json!("ask");
    record["autoApprove"] = json!(false);
}

fn digest(bytes: Option<&[u8]>) -> Option<String> {
    bytes.map(|bytes| format!("{:x}", Sha256::digest(bytes)))
}

fn read_optional(path: &Path) -> io::Result<Option<Vec<u8>>> {
    read_within(path, MAX_ROSTER)
}

fn read_within(path: &Path, limit: u64) -> io::Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
        Ok(details) if !details.is_file() => {
            return Err(invalid("workspace file must be a regular file"));
        }
        Ok(details) if details.len() > limit => {
            return Err(invalid("workspace file exceeds the roster limit"));
        }
        Ok(_) => {}
    }
    fs::read(path).map(Some)
}

fn read_roster(directory: &Path, name: &str) -> io::Result<Vec<Value>> {
    match read_optional(&directory.join(name))? {
        Some(bytes) => Ok(serde_json::from_slice(&bytes)?),
        None if name == FILE => Err(invalid("inline workspace has no bot roster")),
        None => Ok(Vec::new()),
    }
}

fn replace(directory: &Path, name: &str, bytes: Option<&[u8]>) -> io::Result<()> {
    let path = directory.join(name);
    match bytes {
        Some(bytes) => {
            let mut staged = NamedTempFile::new_in(directory)?;
            staged.write_all(bytes)?;
            staged.as_file().sync_all()?;
            staged.persist(&path).map_err(|error| error.error)?;
        }
        None => match fs::remove_file(&path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        },
    }
    File::open(directory)?.sync_all()
}

/// Finishes or undoes a template install that stopped part way through a format 2 workspace.
/// Files that changed after the stop, such as another backend's writes, are kept.
pub(crate) fn recover(directory: &Path) -> io::Result<()> {
    settle(directory).map(drop)
}

/// Whether the install the journal describes is complete on disk.
fn settle(directory: &Path) -> io::Result<bool> {
    let Some(bytes) = read_within(&directory.join(JOURNAL), MAX_JOURNAL)? else {
        return Ok(false);
    };
    let journal: Journal = serde_json::from_slice(&bytes)
        .ok()
        .filter(|journal: &Journal| journal.version == 1)
        .ok_or_else(|| invalid("workspace has an unreadable template install journal"))?;
    let mut current = Vec::with_capacity(journal.files.len());
    for file in &journal.files {
        if ![FILE, ROOMS, SECTIONS, ROUTINES].contains(&file.name.as_str()) {
            return Err(invalid("template install journal names an unknown file"));
        }
        current.push(digest(
            read_optional(&directory.join(&file.name))?.as_deref(),
        ));
    }
    let finished = journal
        .files
        .iter()
        .zip(&current)
        .all(|(file, now)| *now == file.after);
    let ours = journal.files.iter().zip(&current).all(|(file, now)| {
        *now == file.after || *now == digest(file.before.as_deref().map(str::as_bytes))
    });
    if !finished && ours {
        for (file, now) in journal.files.iter().zip(&current) {
            if *now != digest(file.before.as_deref().map(str::as_bytes)) {
                replace(
                    directory,
                    &file.name,
                    file.before.as_deref().map(str::as_bytes),
                )?;
            }
        }
    }
    if !finished {
        remove_absent_bots(directory, &journal.bots)?;
    }
    fs::remove_file(directory.join(JOURNAL))?;
    File::open(directory)?.sync_all()?;
    Ok(finished)
}

fn remove_absent_bots(directory: &Path, bots: &[String]) -> io::Result<()> {
    let roster = read_roster(directory, FILE)?;
    for bot in bots {
        Uuid::parse_str(bot)
            .map_err(|_| invalid("template install journal names an unknown bot"))?;
        if roster.iter().any(|record| record["id"] == bot.as_str()) {
            continue;
        }
        for parent in ["workspaces", "skill-state"] {
            match fs::remove_dir_all(directory.join(parent).join(bot)) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
    }
    Ok(())
}

fn names(record: &Value, key: &str) -> Vec<String> {
    record[key]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|name| name.as_str().map(|name| name.trim().to_owned()))
        .collect()
}

/// A Chief of Staff in charge of every department also takes charge of a new one, as pinned Node 7e949472 does
/// (`server/department-grants.ts`).
fn grant_new_department(roster: &mut [Value], departments: &[String], added: &str) {
    for record in roster {
        let owned = ["createdBy", "reportsTo"].iter().any(|key| {
            record[*key]
                .as_str()
                .is_some_and(|owner| !owner.trim().is_empty())
        });
        if record["chiefOfStaff"] != true || owned {
            continue;
        }
        let home = record["section"].as_str().unwrap_or_default().trim();
        let mut managed = names(record, "managedSections");
        let leads = |name: &str| home == name || managed.iter().any(|kept| kept == name);
        if !leads("") || !departments.iter().all(|name| leads(name)) || leads(added) {
            continue;
        }
        managed.push(added.to_owned());
        if managed.len() <= MAX_MANAGED {
            record["managedSections"] = json!(managed);
        }
    }
}

/// The Chiefs of a format 2 workspace put in charge of `department` through `managedSections`, with the whole list.
pub fn chiefs_in_charge_of(
    lease: &WorkspaceLease,
    department: &str,
) -> io::Result<Vec<(String, Value)>> {
    let directory = lease.directory();
    if !super::super::inline::is_inline(directory)? {
        return Ok(Vec::new());
    }
    Ok(read_roster(directory, FILE)?
        .into_iter()
        .filter(|record| {
            names(record, "managedSections")
                .iter()
                .any(|name| name == department)
        })
        .filter_map(|record| {
            Some((
                record["id"].as_str()?.to_owned(),
                record["managedSections"].clone(),
            ))
        })
        .collect())
}

pub(super) fn append<T>(
    lease: &mut WorkspaceLease,
    drafts: &[BotDraft<'_>],
    model: &ModelChoice<'_>,
    team: Option<&TeamBatch<'_>>,
    prepare: impl FnOnce(Option<String>, Vec<CreatedBot>, Vec<Value>) -> io::Result<T>,
    checkpoint: impl Fn(Phase),
) -> io::Result<T> {
    let directory = lease.directory().to_owned();
    recover(&directory)?;
    let bots_before = read_optional(&directory.join(FILE))?;
    let rooms_before = read_optional(&directory.join(ROOMS))?;
    let sections_before = read_optional(&directory.join(SECTIONS))?;
    let routines_before = read_optional(&directory.join(ROUTINES))?;
    let roster = read_roster(&directory, FILE)?;
    let groups = read_roster(&directory, ROOMS)?;
    let mut occupied: HashSet<String> = roster
        .iter()
        .filter_map(|record| {
            record["name"]
                .as_str()
                .map(|name| name.trim().to_lowercase())
        })
        .collect();
    let department = team
        .map(|team| {
            let (name, rooms, leader) = (team.department, team.rooms, team.leader);
            if name.trim().is_empty()
                || rooms.len() > 30
                || rooms.iter().any(|room| !valid_room(room, drafts.len()))
                || leader.is_some_and(|leader| leader >= drafts.len())
            {
                return Err(invalid("invalid department batch"));
            }
            let known = departments::department_names(lease)?;
            let mut taken = known
                .iter()
                .map(String::as_str)
                .chain(
                    roster
                        .iter()
                        .chain(&groups)
                        .filter_map(|record| record["section"].as_str()),
                )
                .map(|name| name.trim().to_lowercase())
                .collect();
            Ok::<_, io::Error>(Department::new(
                available_name(name, &mut taken, 60),
                team.brief,
            ))
        })
        .transpose()?;
    let staged_department = match &department {
        Some(department) => department.stage(&directory)?,
        None => None,
    };

    let time = timestamp()?;
    let install_id = Uuid::new_v4().to_string();
    let mut bots = Vec::with_capacity(drafts.len());
    for (index, draft) in drafts.iter().enumerate() {
        let id = Uuid::new_v4();
        let thread_id = Uuid::new_v4();
        let at = time + index as u64;
        let name = available_name(draft.name, &mut occupied, 100);
        let mut record = json!({
            "id": id.to_string(), "threadId": thread_id.to_string(), "name": name,
            "title": draft.title.trim(), "description": draft.description.trim(),
            "soul": draft.soul, "soulHash": format!("{:x}", Sha256::digest(draft.soul.as_bytes())),
            "notifications": true, "color": draft.color,
        });
        if let Some(expression) = draft.mascot_expression {
            record["mascotExpression"] = json!(expression);
        }
        if let Some(body) = draft.mascot_body {
            record["mascotBody"] = json!(body);
        }
        if let Some(picture) = &draft.picture {
            record["avatarUrl"] = json!(picture.url);
            record["avatarCrop"] = json!(picture.crop);
        }
        record["unread"] = json!(false);
        record["modelSelection"] = json!(model);
        record["resumeCursors"] = json!({});
        record["createdAt"] = json!(at);
        if let Some(department) = &department {
            record["section"] = json!(department.name);
        }
        record["tasks"] = json!([{
            "threadId": thread_id.to_string(), "title": "New thread", "createdAt": at, "updatedAt": at,
            "resumeCursors": {}, "unread": false,
        }]);
        record["mainThreadKept"] = json!({ "id": thread_id.to_string() });
        record["composio"] = json!(false);
        record["connectorTools"] = json!({});
        if let Some(package) = &draft.package {
            let mut installed = json!({
                "id": package.id, "name": package.name, "release": package.release,
                "requiredApps": package.required_apps, "source": "file",
                "installId": install_id, "agentKey": package.agent_key,
            });
            if let Some(suggestion) = package.suggested_approval {
                installed["suggestedApproval"] = json!(suggestion);
            }
            record["installedPackage"] = installed;
        }
        if department.is_some() && team.and_then(|team| team.leader) == Some(index) {
            record["chiefOfStaff"] = json!(true);
            record["hidden"] = json!(false);
        }
        ask_first(&mut record);
        bots.push(CreatedBot {
            id,
            thread_id,
            name,
            record,
        });
    }
    let mut rooms = Vec::new();
    if let (Some(team), Some(department)) = (team, &department) {
        let at = time + drafts.len() as u64;
        for room in team.rooms {
            let id = Uuid::new_v4();
            let thread_id = Uuid::new_v4().to_string();
            let bot_id = |index: usize| bots[index].id.to_string();
            let responder = match room.responder {
                RoomResponder::Mentions => json!({ "kind": "mentions" }),
                RoomResponder::Everyone => json!({ "kind": "everyone" }),
                RoomResponder::Member(index) => json!({ "kind": "member", "botId": bot_id(index) }),
                RoomResponder::Auto(Some(index)) => {
                    json!({ "kind": "auto", "fallbackBotId": bot_id(index) })
                }
                RoomResponder::Auto(None) => json!({ "kind": "auto" }),
            };
            rooms.push(json!({
                "id": id.to_string(), "threadId": thread_id, "name": room.name.trim(),
                "memberIds": room.member_indexes.iter().map(|&index| bot_id(index)).collect::<Vec<_>>(),
                "defaultResponder": responder, "bulletin": room.bulletin, "unread": false,
                "createdAt": at, "section": department.name,
                "tasks": [{ "threadId": thread_id, "title": "New task", "createdAt": at, "updatedAt": at }],
                "setupCompletedAt": at, "setupSkippedAt": null,
            }));
        }
    }

    let mut next_bots = roster;
    if let Some(department) = &department {
        let mut known = departments::department_names(lease)?;
        for record in next_bots.iter().chain(&groups) {
            if let Some(name) = record["section"].as_str().map(str::trim)
                && !name.is_empty()
                && !known.iter().any(|old| old == name)
            {
                known.push(name.to_owned());
            }
        }
        grant_new_department(&mut next_bots, &known, &department.name);
    }
    for bot in &bots {
        next_bots.insert(0, bot.record.clone());
    }
    let mut next_groups = groups;
    for room in &rooms {
        next_groups.insert(0, room.clone());
    }
    let added = bots.iter().map(|bot| bot.id.to_string()).collect();
    let section = department
        .as_ref()
        .map(|department| department.name.clone());
    let prepared = prepare(section, bots, rooms.clone())?;

    let bots_after = serde_json::to_vec(&next_bots)?;
    let rooms_after = (!rooms.is_empty())
        .then(|| serde_json::to_vec(&next_groups))
        .transpose()?;
    let sections_after = match &staged_department {
        Some(file) => Some(fs::read(file.path())?),
        None => sections_before.clone(),
    };
    let routines_after = read_optional(&directory.join(ROUTINES))?;
    let entry = |name: &str, before: &Option<Vec<u8>>, after: Option<&[u8]>| {
        Ok::<_, io::Error>(JournalFile {
            name: name.to_owned(),
            before: before
                .as_deref()
                .map(|bytes| String::from_utf8(bytes.to_vec()))
                .transpose()
                .map_err(|_| invalid("workspace file is not UTF-8"))?,
            after: digest(after),
        })
    };
    let journal = Journal {
        version: 1,
        bots: added,
        files: vec![
            entry(FILE, &bots_before, Some(&bots_after))?,
            entry(
                ROOMS,
                &rooms_before,
                rooms_after.as_deref().or(rooms_before.as_deref()),
            )?,
            entry(SECTIONS, &sections_before, sections_after.as_deref())?,
            entry(ROUTINES, &routines_before, routines_after.as_deref())?,
        ],
    };
    let journal = serde_json::to_vec(&journal)?;
    if bots_after.len().max(journal.len() / 8) as u64 > MAX_ROSTER
        || rooms_after
            .as_ref()
            .is_some_and(|rooms| rooms.len() as u64 > MAX_ROSTER)
    {
        return Err(invalid("workspace is too large for a template install"));
    }
    replace(&directory, JOURNAL, Some(&journal))?;

    let published = (|| {
        if let Some(staged) = staged_department {
            lease.ensure_current()?;
            Department::publish(staged, &directory)?;
            checkpoint(Phase::DepartmentRegistered);
        }
        super::super::inline::write(lease, &next_bots)?;
        checkpoint(Phase::RosterPublished);
        if let Some(bytes) = &rooms_after {
            lease.ensure_current()?;
            replace(&directory, ROOMS, Some(bytes))?;
            checkpoint(Phase::RoomsPublished);
        }
        Ok::<_, io::Error>(())
    })();
    match (published, settle(&directory)) {
        (_, Ok(true)) | (Ok(()), Err(_)) => Ok(prepared),
        (Err(error), _) => Err(error),
        (Ok(()), Ok(false)) => Err(invalid("template install did not reach the workspace")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MODEL: ModelChoice<'_> = ModelChoice {
        instance_id: "claude",
        model: "claude-sonnet-5",
    };

    fn draft(name: &'static str) -> BotDraft<'static> {
        BotDraft {
            name,
            title: "Helper",
            description: "Helps",
            soul: "Help.",
            color: "cyan",
            mascot_expression: None,
            mascot_body: None,
            picture: None,
            package: None,
        }
    }

    fn workspace() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("data-format.json"), r#"{"format":2}"#).unwrap();
        fs::write(
            dir.path().join(FILE),
            r#"[{"id":"seed","threadId":"seed-thread","name":"Seed","modelSelection":{"instanceId":"claude","model":"claude-opus-5"},"tasks":[{"threadId":"seed-thread","title":"New thread","createdAt":1,"updatedAt":1,"resumeCursors":{},"unread":false}]}]"#,
        )
        .unwrap();
        fs::write(
            dir.path().join(ROUTINES),
            r#"{"version":1,"routines":[],"runs":[]}"#,
        )
        .unwrap();
        dir
    }

    fn snapshot(dir: &Path) -> Vec<Option<Vec<u8>>> {
        [FILE, ROOMS, SECTIONS, ROUTINES, JOURNAL]
            .iter()
            .map(|name| read_optional(&dir.join(name)).unwrap())
            .collect()
    }

    fn team<T>(
        lease: &mut WorkspaceLease,
        drafts: &[BotDraft<'_>],
        prepare: impl FnOnce(Option<String>, Vec<CreatedBot>, Vec<Value>) -> io::Result<T>,
        checkpoint: impl Fn(Phase),
    ) -> io::Result<T> {
        let rooms = [RoomDraft {
            name: "Desk".into(),
            member_indexes: vec![0, 1],
            bulletin: "Cite sources.".into(),
            responder: RoomResponder::Member(0),
        }];
        append(
            lease,
            drafts,
            &MODEL,
            Some(&TeamBatch {
                department: "Sales desk",
                bots: drafts,
                rooms: &rooms,
                leader: Some(0),
                brief: Some("  Cite sources.\n"),
            }),
            prepare,
            checkpoint,
        )
    }

    #[test]
    fn a_team_is_written_in_node_order_and_asks_before_acting() {
        let dir = workspace();
        let mut lease = WorkspaceLease::acquire(dir.path()).unwrap();
        let (section, ids) = team(
            &mut lease,
            &[draft("Lead"), draft("Scout")],
            |section, bots, rooms| {
                assert_eq!(rooms.len(), 1);
                Ok((
                    section,
                    bots.iter()
                        .map(|bot| bot.id.to_string())
                        .collect::<Vec<_>>(),
                ))
            },
            |_| {},
        )
        .unwrap();
        assert_eq!(section.as_deref(), Some("Sales desk"));
        let bots: Vec<Value> =
            serde_json::from_slice(&fs::read(dir.path().join(FILE)).unwrap()).unwrap();
        assert_eq!(
            bots.iter()
                .map(|bot| bot["id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            [ids[1].as_str(), ids[0].as_str(), "seed"]
        );
        let keys: Vec<_> = bots[1]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            [
                "id",
                "threadId",
                "name",
                "title",
                "description",
                "soul",
                "soulHash",
                "notifications",
                "color",
                "unread",
                "modelSelection",
                "resumeCursors",
                "createdAt",
                "section",
                "tasks",
                "mainThreadKept",
                "composio",
                "connectorTools",
                "chiefOfStaff",
                "hidden",
                "approvalMode",
                "autoApprove",
            ]
        );
        assert_eq!(bots[0].get("chiefOfStaff"), None);
        assert_eq!(bots[0]["approvalMode"], "ask");
        assert_eq!(bots[0]["autoApprove"], false);
        let groups: Vec<Value> =
            serde_json::from_slice(&fs::read(dir.path().join(ROOMS)).unwrap()).unwrap();
        assert_eq!(groups[0]["memberIds"], json!([ids[0], ids[1]]));
        assert_eq!(
            groups[0]["defaultResponder"],
            json!({ "kind": "member", "botId": ids[0] })
        );
        assert_eq!(groups[0]["section"], "Sales desk");
        let catalog: Value =
            serde_json::from_slice(&fs::read(dir.path().join(SECTIONS)).unwrap()).unwrap();
        assert_eq!(
            catalog["contexts"]["Sales desk"]["text"],
            "  Cite sources.\n"
        );
        assert!(catalog["contexts"]["Sales desk"]["updatedAt"].is_u64());
        assert!(groups[0].get("busyBotId").is_none());
        assert_eq!(
            departments::department_names(&lease).unwrap(),
            ["Sales desk"]
        );
        assert!(read_optional(&dir.path().join(JOURNAL)).unwrap().is_none());
    }

    #[test]
    fn a_failed_preparation_writes_nothing() {
        let dir = workspace();
        let before = snapshot(dir.path());
        let mut lease = WorkspaceLease::acquire(dir.path()).unwrap();
        let refused: io::Result<()> = team(
            &mut lease,
            &[draft("Lead"), draft("Scout")],
            |_, _, _| Err(invalid("prepare failed")),
            |_| {},
        );
        assert!(refused.is_err());
        assert_eq!(snapshot(dir.path()), before);
    }

    #[test]
    fn a_stop_at_every_step_rolls_back_unless_every_file_was_written() {
        for (phase, label, kept) in [
            (Phase::DepartmentRegistered, "department", false),
            (Phase::RosterPublished, "roster", false),
            (Phase::RoomsPublished, "rooms", true),
        ] {
            let dir = workspace();
            let before = snapshot(dir.path());
            let mut lease = WorkspaceLease::acquire(dir.path()).unwrap();
            let routines = dir.path().join(ROUTINES);
            let root = dir.path();
            fs::create_dir_all(root.join("workspaces/kept")).unwrap();
            let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                team(
                    &mut lease,
                    &[draft("Lead"), draft("Scout")],
                    |_, bots, _| {
                        for (bot, parent) in bots.iter().flat_map(|bot| {
                            ["workspaces", "skill-state"].map(|parent| (bot, parent))
                        }) {
                            fs::create_dir_all(root.join(parent).join(bot.id.to_string()))?;
                        }
                        fs::write(
                            &routines,
                            r#"{"version":1,"routines":[{"id":"r"}],"runs":[]}"#,
                        )
                    },
                    |at| {
                        if at == phase {
                            panic!("fixture crash");
                        }
                    },
                )
                .unwrap();
            }));
            assert!(crashed.is_err());
            assert!(read_optional(&dir.path().join(JOURNAL)).unwrap().is_some());
            drop(lease);
            let lease = WorkspaceLease::acquire(dir.path()).unwrap();
            crate::registry::read_inline_workspace(&lease).unwrap();
            let after = snapshot(dir.path());
            assert!(after[4].is_none(), "{label}: the journal stays");
            let folders = |parent: &str| fs::read_dir(root.join(parent)).unwrap().count();
            let added = if kept { 2 } else { 0 };
            assert_eq!(folders("workspaces"), 1 + added, "{label}");
            assert_eq!(folders("skill-state"), added, "{label}");
            if kept {
                let bots: Vec<Value> =
                    serde_json::from_slice(after[0].as_deref().unwrap()).unwrap();
                assert_eq!(bots.len(), 3, "{label}");
                assert!(after[1].is_some() && after[2].is_some());
            } else {
                assert_eq!(after, before, "{label}");
            }
        }
    }

    #[test]
    fn large_rosters_install_and_open_again_or_are_refused_untouched() {
        for (megabytes, fits) in [(5, true), (8, false)] {
            let dir = workspace();
            let mut bots: Vec<Value> =
                serde_json::from_slice(&fs::read(dir.path().join(FILE)).unwrap()).unwrap();
            bots[0]["soul"] = json!("\"".repeat(megabytes * 1024 * 1024 / 2 - 300));
            fs::write(dir.path().join(FILE), serde_json::to_vec(&bots).unwrap()).unwrap();
            let before = snapshot(dir.path());
            let mut lease = WorkspaceLease::acquire(dir.path()).unwrap();
            let done = team(
                &mut lease,
                &[draft("Lead"), draft("Scout")],
                |_, _, _| {
                    if fits {
                        return Ok(());
                    }
                    fs::write(dir.path().join(ROUTINES), "{}")
                },
                |_| {},
            );
            assert_eq!(done.is_ok(), fits, "{megabytes} MB");
            if !fits {
                fs::write(dir.path().join(ROUTINES), before[3].as_deref().unwrap()).unwrap();
                assert_eq!(snapshot(dir.path()), before);
            }
            let opened = crate::registry::read_inline_workspace(&lease).unwrap();
            assert_eq!(opened.bots.len(), if fits { 3 } else { 1 });
        }
    }

    #[test]
    fn a_large_journal_is_still_read_after_a_stop() {
        let dir = workspace();
        let mut bots: Vec<Value> =
            serde_json::from_slice(&fs::read(dir.path().join(FILE)).unwrap()).unwrap();
        bots[0]["soul"] = json!("\"".repeat(3 * 1024 * 1024));
        fs::write(dir.path().join(FILE), serde_json::to_vec(&bots).unwrap()).unwrap();
        let before = snapshot(dir.path());
        let mut lease = WorkspaceLease::acquire(dir.path()).unwrap();
        let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            team(
                &mut lease,
                &[draft("Lead"), draft("Scout")],
                |_, _, _| Ok(()),
                |at| {
                    if at == Phase::RosterPublished {
                        panic!("fixture crash");
                    }
                },
            )
            .unwrap();
        }));
        assert!(crashed.is_err());
        assert!(fs::metadata(dir.path().join(JOURNAL)).unwrap().len() > MAX_ROSTER);
        recover(dir.path()).unwrap();
        assert_eq!(snapshot(dir.path()), before);
    }

    #[test]
    fn a_file_another_backend_wrote_after_the_stop_is_kept() {
        let dir = workspace();
        let mut lease = WorkspaceLease::acquire(dir.path()).unwrap();
        let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            team(
                &mut lease,
                &[draft("Lead"), draft("Scout")],
                |_, _, _| Ok(()),
                |at| {
                    if at == Phase::RosterPublished {
                        panic!("fixture crash");
                    }
                },
            )
            .unwrap();
        }));
        assert!(crashed.is_err());
        drop(lease);
        let written_later = r#"[{"id":"node","name":"Written by Node","tasks":[]}]"#;
        fs::write(dir.path().join(ROOMS), written_later).unwrap();
        recover(dir.path()).unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join(ROOMS)).unwrap(),
            written_later
        );
        assert!(read_optional(&dir.path().join(JOURNAL)).unwrap().is_none());
    }

    #[test]
    fn a_personal_bot_needs_no_room_or_department() {
        let dir = workspace();
        let mut lease = WorkspaceLease::acquire(dir.path()).unwrap();
        append(
            &mut lease,
            &[draft("Solo")],
            &MODEL,
            None,
            |section, _, rooms| {
                assert!(section.is_none() && rooms.is_empty());
                Ok(())
            },
            |_| {},
        )
        .unwrap();
        assert!(read_optional(&dir.path().join(ROOMS)).unwrap().is_none());
        assert!(read_optional(&dir.path().join(SECTIONS)).unwrap().is_none());
        let bots: Vec<Value> =
            serde_json::from_slice(&fs::read(dir.path().join(FILE)).unwrap()).unwrap();
        assert_eq!(bots[0]["name"], "Solo");
        assert!(bots[0].get("section").is_none());
    }

    #[test]
    fn only_a_chief_in_charge_of_every_department_gets_the_new_one() {
        let mut roster = vec![
            json!({"id": "every", "chiefOfStaff": true, "managedSections": ["Ops"]}),
            json!({"id": "some", "chiefOfStaff": true}),
            json!({"id": "owned", "chiefOfStaff": true, "managedSections": ["Ops"], "createdBy": "a@example.com"}),
            json!({"id": "department", "chiefOfStaff": true, "section": "Ops"}),
            json!({"id": "helper", "managedSections": ["Ops"]}),
        ];
        let before = roster.clone();
        grant_new_department(&mut roster, &["Ops".into()], "Sales");
        assert_eq!(roster[0]["managedSections"], json!(["Ops", "Sales"]));
        assert_eq!(roster[1..], before[1..]);
        let mut full = vec![json!({"id": "full", "chiefOfStaff": true,
            "managedSections": (0..MAX_MANAGED).map(|n| format!("D{n}")).collect::<Vec<_>>()})];
        let before = full.clone();
        grant_new_department(&mut full, &["D1".into()], "Sales");
        assert_eq!(full, before);
    }

    #[test]
    fn an_unreadable_journal_stops_the_workspace_from_opening() {
        let dir = workspace();
        for journal in [
            r#"{"version":2,"files":[]}"#,
            "{",
            r#"{"version":1,"files":[{"name":"../x","before":null,"after":null}]}"#,
        ] {
            fs::write(dir.path().join(JOURNAL), journal).unwrap();
            assert!(recover(dir.path()).is_err(), "{journal}");
        }
    }
}
