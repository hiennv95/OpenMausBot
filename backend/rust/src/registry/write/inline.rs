use super::*;

mod mirror;

const FILE: &str = "bots.json";

pub(super) fn is_inline(directory: &Path) -> io::Result<bool> {
    let marker = fs::read_to_string(directory.join("data-format.json"))?;
    let marker: Value = serde_json::from_str(marker.trim_start_matches('\u{feff}'))?;
    Ok(marker["format"] == 2)
}

fn read(directory: &Path) -> io::Result<Vec<Value>> {
    match fs::symlink_metadata(directory.join("registry-stop.json")) {
        Ok(_) => return Err(invalid("workspace requires registry recovery")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    super::bots::recover_inline_append(directory)?;
    Ok(serde_json::from_slice(&fs::read(directory.join(FILE))?)?)
}

pub(super) fn create_task(
    lease: &WorkspaceLease,
    bot: &str,
    title: &str,
    creation_key: Option<String>,
    select_with_main: Option<&str>,
    approval: TaskApproval,
    (mut options, admit): (TaskOptions, impl FnOnce(&mut TaskOptions) -> io::Result<()>),
) -> io::Result<TaskSave> {
    lease.ensure_current()?;
    let mut bots = read(lease.directory())?;
    let record = bots
        .iter_mut()
        .find(|record| record["id"] == bot)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such bot"))?;
    let tasks = record["tasks"]
        .as_array_mut()
        .ok_or_else(|| invalid("no task array"))?;
    if let Some(key) = &creation_key
        && let Some(existing) = tasks
            .iter()
            .find(|task| task["creationKey"] == key.as_str())
    {
        let thread = existing["threadId"]
            .as_str()
            .ok_or_else(|| invalid("no thread ID"))?;
        return Ok(TaskSave::Existing(thread.into()));
    }
    admit(&mut options)?;
    let task = CreatedTask::new(title, creation_key, approval, options)?;
    let stored = serde_json::to_value(&task)?;
    tasks.insert(0, stored.clone());
    if let Some(main) = select_with_main {
        apply_bot_thread_selection(
            record.as_object_mut().expect("validated bot roster"),
            &stored,
            &task.thread_id,
            main,
        );
    }
    write(lease, &bots)?;
    Ok(TaskSave::Created(Box::new(task)))
}

pub(super) fn place_task_record(
    lease: &WorkspaceLease,
    bot: &str,
    record: &Value,
    front: bool,
) -> io::Result<()> {
    lease.ensure_current()?;
    let mut bots = read(lease.directory())?;
    let bot = bots
        .iter_mut()
        .find(|candidate| candidate["id"] == bot)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such bot"))?;
    let tasks = bot["tasks"]
        .as_array_mut()
        .ok_or_else(|| invalid("no task array"))?;
    if front {
        tasks.insert(0, record.clone());
    } else {
        tasks.push(record.clone());
        let unread = tasks.iter().any(counts_as_bot_unread);
        bot["unread"] = json!(unread);
    }
    write(lease, &bots)
}

fn locate<'a>(
    bots: &'a mut [Value],
    bot: &str,
    thread: &str,
) -> io::Result<(&'a mut Value, usize)> {
    let record = bots
        .iter_mut()
        .find(|record| record["id"] == bot)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such bot"))?;
    let at = record["tasks"]
        .as_array()
        .and_then(|tasks| tasks.iter().position(|task| task["threadId"] == thread))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such task"))?;
    Ok((record, at))
}

pub(super) fn read_turn_records(
    directory: &Path,
    bot: &str,
    thread: &str,
) -> io::Result<(Value, Value)> {
    let mut bots = read(directory)?;
    let (record, at) = locate(&mut bots, bot, thread)?;
    let task = record["tasks"][at].take();
    record
        .as_object_mut()
        .expect("bot record")
        .shift_remove("tasks");
    Ok((record.clone(), task))
}

pub(super) fn update_turn_record(
    lease: &WorkspaceLease,
    bot: &str,
    thread: &str,
    update: impl FnOnce(&mut Value, &mut Value) -> io::Result<bool>,
) -> io::Result<()> {
    lease.ensure_current()?;
    let directory = lease.directory();
    let mut bots = read(directory)?;
    let (record, at) = locate(&mut bots, bot, thread)?;
    let mut tasks = record["tasks"].take();
    let mut task = tasks[at].take();
    let mut replacement = record.clone();
    if !update(&mut task, &mut replacement)? {
        return Ok(());
    }
    tasks[at] = task;
    replacement["unread"] = json!(
        tasks
            .as_array()
            .is_some_and(|tasks| tasks.iter().any(counts_as_bot_unread))
    );
    replacement["tasks"] = tasks;
    *record = replacement;
    write(lease, &bots)
}

fn counts_as_bot_unread(task: &Value) -> bool {
    task["unread"] == true && task.get("routineRunId").is_none() && task.get("archivedAt").is_none()
}

pub(super) fn edit_task<T>(
    lease: &WorkspaceLease,
    bot: &str,
    thread: &str,
    edit: impl FnOnce(&mut serde_json::Map<String, Value>) -> (bool, T),
) -> io::Result<T> {
    let mut result = None;
    update_turn_record(lease, bot, thread, |task, _| {
        let row = task.as_object_mut().expect("task record");
        let (changed, value) = edit(row);
        result = Some(value);
        Ok(changed)
    })?;
    Ok(result.expect("edit ran"))
}

pub(super) fn select_task(
    lease: &WorkspaceLease,
    bot: &str,
    thread: &str,
    main: &str,
) -> io::Result<()> {
    let mut bots = read(lease.directory())?;
    let at = bots
        .iter()
        .position(|record| record["id"] == bot)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such bot"))?;
    let tasks = bots[at]["tasks"].as_array().cloned().unwrap_or_default();
    let find = |id: &str| tasks.iter().find(|task| task["threadId"] == id);
    let task =
        find(thread).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such task"))?;
    if find(main).is_none() {
        return Err(invalid("main thread must belong to the bot"));
    }
    let mut replacement = bots[at].clone();
    apply_bot_thread_selection(
        replacement.as_object_mut().expect("bot record"),
        task,
        thread,
        main,
    );
    mirror_pin(&mut replacement, task);
    if replacement == bots[at] {
        return Ok(());
    }
    bots[at] = replacement;
    write(lease, &bots)
}

fn mirror_pin(record: &mut Value, task: &Value) {
    let fields = record.as_object_mut().expect("bot record");
    if let Some(pin) = task.get("pinnedMessageId") {
        fields.insert("pinnedMessageId".into(), pin.clone());
    } else {
        fields.shift_remove("pinnedMessageId");
    }
}

pub(super) fn edit_metadata(
    lease: &WorkspaceLease,
    bot: &str,
    thread: &str,
    edit: &super::BotThreadMetadata,
    main: Option<&str>,
) -> io::Result<Option<Value>> {
    let mut title = None;
    update_turn_record(lease, bot, thread, |task, record| {
        edit.apply(task.as_object_mut().expect("task record"));
        if edit.message_pin.is_some() && record["threadId"] == thread {
            mirror_pin(record, task);
        }
        if let Some(main) = main {
            let mut kept = json!({ "id": main });
            if let Some(choice) = record.get("mainThreadChoice") {
                kept["under"] = choice.clone();
            }
            record["mainThreadKept"] = kept;
        }
        title = task.get("title").cloned();
        Ok(true)
    })?;
    Ok(title)
}

pub(super) fn write(lease: &WorkspaceLease, bots: &[Value]) -> io::Result<()> {
    let directory = lease.directory();
    let mut staged = NamedTempFile::new_in(directory)?;
    staged.write_all(&serde_json::to_vec(bots)?)?;
    staged.as_file().sync_all()?;
    lease.ensure_current()?;
    staged
        .persist(directory.join(FILE))
        .map_err(|error| error.error)?;
    File::open(directory)?.sync_all()?;
    if mirror::refresh(directory, bots).is_err() {
        eprintln!("thread rows: shadow mirror refresh failed; JSON remains authoritative");
    }
    Ok(())
}

fn unset(record: &Value) -> bool {
    let model = &record["modelSelection"];
    ["instanceId", "model"]
        .iter()
        .all(|key| model[key].as_str().is_none_or(str::is_empty))
}

/// The bots whose model Node fills from its engines. Empty on a settled (format 3) folder, which this does not write.
pub(super) fn bots_without_model(lease: &WorkspaceLease) -> io::Result<Vec<String>> {
    lease.ensure_current()?;
    let directory = lease.directory();
    if !is_inline(directory)? {
        return Ok(Vec::new());
    }
    Ok(read(directory)?
        .iter()
        .filter(|record| unset(record))
        .filter_map(|record| record["id"].as_str().map(str::to_owned))
        .collect())
}

pub(super) fn give_bots_a_model(lease: &WorkspaceLease, selection: &Value) -> io::Result<usize> {
    lease.ensure_current()?;
    let directory = lease.directory();
    let mut bots = read(directory)?;
    let mut filled = 0;
    for record in bots.iter_mut().filter(|record| unset(record)) {
        record["modelSelection"] = selection.clone();
        filled += 1;
    }
    if filled > 0 {
        write(lease, &bots)?;
    }
    Ok(filled)
}

pub(super) fn prepend_bot(lease: &WorkspaceLease, bot: &Value) -> io::Result<()> {
    let mut bots = read(lease.directory())?;
    if bots.iter().any(|old| old["id"] == bot["id"]) {
        return Err(invalid("bot identity is already used"));
    }
    bots.insert(0, bot.clone());
    write(lease, &bots)
}
