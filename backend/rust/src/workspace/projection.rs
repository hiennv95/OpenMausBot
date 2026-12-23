#[cfg(feature = "contract-fixture")]
use omb_backend::registry::department_names;
use omb_backend::registry::{Part, read_leased_part, validate_task_workspace};
#[cfg(feature = "contract-fixture")]
use omb_backend::thread_link::ThreadLink;
use omb_backend::workspace_lease::WorkspaceLease;
use serde::Deserialize;
#[cfg(feature = "contract-fixture")]
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
#[cfg(feature = "contract-fixture")]
use std::collections::HashSet;
use std::io;

use super::{
    Fixture, SNAPSHOT_TAIL,
    history::{History, Page, search::ThreadOwners},
};
#[cfg(feature = "contract-fixture")]
use super::{MESSAGE_PAGE_MAX, history::Anchor};

mod departments;
mod js;
mod startup;

#[cfg(unix)]
pub(super) use js::{js_trim, truthy};
pub(super) use startup::{StoredBots, same_model, wire_bot, wired_new_task};

#[cfg(feature = "contract-fixture")]
const BOT_FIELDS: &[&str] = &[
    "id",
    "threadId",
    "name",
    "title",
    "description",
    "soul",
    "soulHash",
    "notifications",
    "color",
    "modelSelection",
    "createdAt",
    "defaultBot",
    "approvalMode",
    "autoApprove",
    "installedPackage",
    "composio",
    "connectorTools",
    "section",
    "mascotExpression",
    "mascotBody",
    "chiefOfStaff",
    "hidden",
];
#[cfg(feature = "contract-fixture")]
const TASK_FIELDS: &[&str] = &[
    "threadId",
    "title",
    "createdAt",
    "updatedAt",
    "lastThreadOrderAt",
    "creationKey",
    "cwd",
    "approvalMode",
    "autoApprove",
    "alwaysAllow",
    "unread",
    "heldUnread",
    "rewound",
    "lastReadMessageId",
    "modelSelection",
    "titleMode",
    "pinned",
    "pinnedMessageId",
    "archivedAt",
    "snoozedUntil",
    "link",
    "linkAuto",
    "titleFromFirstMessage",
    "usage",
    "botApi",
    "botApiAsOwner",
    "outside",
];

/// Only `validate_task_workspace` succeeding produces this value.
pub(super) struct SettledRows(Option<StoredBots>);

impl SettledRows {
    pub(super) fn inline() -> Self {
        Self(None)
    }

    pub(super) fn into_stored(self) -> Option<StoredBots> {
        self.0
    }
}

pub(super) enum Layout {
    Settled(SettledRows),
    Inline,
}

#[cfg(feature = "contract-fixture")]
pub(super) fn load(
    lease: &WorkspaceLease,
    history: &History,
) -> io::Result<(Fixture, SettledRows)> {
    validate_task_workspace(lease)?;
    let read = |part| {
        read_leased_part(lease, part)
            .map_err(|error| io::Error::other(format!("cannot read fixture registry: {error:?}")))
    };
    project_roster(
        Vec::<Value>::deserialize(read(Part::Bots)?)?,
        Vec::<Value>::deserialize(read(Part::Rooms)?)?,
        department_names(lease)?,
        history,
    )
    .map(|fixture| (fixture, SettledRows(None)))
}

pub(super) struct Roster {
    pub(super) bots: Vec<Value>,
    pub(super) rooms: Vec<Value>,
}

pub(super) fn load_read_only(
    lease: &WorkspaceLease,
    history: &History,
) -> io::Result<(Fixture, Roster, ThreadOwners, Layout)> {
    let settled = match validate_task_workspace(lease) {
        Ok(()) => {
            let read = |part| {
                read_leased_part(lease, part)
                    .map_err(|error| io::Error::other(format!("cannot read registry: {error:?}")))
            };
            let roster = Roster {
                bots: Vec::<Value>::deserialize(read(Part::Bots)?)?,
                rooms: Vec::<Value>::deserialize(read(Part::Rooms)?)?,
            };
            let (fixture, stored, roster, owners) = project_read_only(lease, history, roster)?;
            return Ok((
                fixture,
                roster,
                owners,
                Layout::Settled(SettledRows(Some(stored))),
            ));
        }
        Err(error) => error,
    };
    let (fixture, roster, owners) = load_inline_read(lease, history).map_err(|inline| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unsupported workspace layout: {settled}; {inline}"),
        )
    })?;
    Ok((fixture, roster, owners, Layout::Inline))
}

fn load_inline_read(
    lease: &WorkspaceLease,
    history: &History,
) -> io::Result<(Fixture, Roster, ThreadOwners)> {
    let roster = omb_backend::registry::read_inline_workspace(lease)?;
    let roster = Roster {
        bots: roster.bots,
        rooms: roster.rooms,
    };
    project_read_only(lease, history, roster)
        .map(|(fixture, _, roster, owners)| (fixture, roster, owners))
}

fn project_read_only(
    lease: &WorkspaceLease,
    history: &History,
    roster: Roster,
) -> io::Result<(Fixture, StoredBots, Roster, ThreadOwners)> {
    let owners = ThreadOwners::from_roster(&roster.bots, &roster.rooms);
    let (fixture, stored) = startup::project(
        lease.directory(),
        history,
        roster.bots.clone(),
        roster.rooms.clone(),
    )?;
    Ok((fixture, stored, roster, owners))
}

fn unsupported(reason: impl std::fmt::Display) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("unsupported workspace state: {reason}"),
    )
}

#[cfg(feature = "contract-fixture")]
fn project_roster(
    mut bots: Vec<Value>,
    groups: Vec<Value>,
    sections: Vec<String>,
    history: &History,
) -> io::Result<Fixture> {
    let mut computer_control = Map::new();
    for bot in &mut bots {
        if let Some(section) = bot.get("section")
            && !section
                .as_str()
                .is_some_and(|name| sections.iter().any(|section| section == name))
        {
            return Err(outside_scope());
        }
        let id = fixture_id(&bot["id"])?.to_owned();
        if computer_control
            .insert(id, json!({ "held": false, "helpReason": null }))
            .is_some()
        {
            return Err(outside_scope());
        }
        *bot = project_bot(std::mem::take(bot), |active| {
            history
                .page(active, SNAPSHOT_TAIL, Anchor::Latest)
                .map_err(|_| outside_scope())?
                .ok_or_else(outside_scope)
        })?;
    }
    let queues = history.queued_chips(|owner, thread| owns_thread(&bots, owner, thread))?;
    let groups = groups
        .into_iter()
        .map(|group| {
            let active = fixture_id(&group["threadId"])?;
            let page = history
                .page(active, MESSAGE_PAGE_MAX, Anchor::Latest)?
                .ok_or_else(outside_scope)?;
            let mut room = project_group(group, &bots)?;
            group_snapshot_page(&mut room, page);
            Ok(room)
        })
        .collect::<io::Result<Vec<_>>>()?;
    Ok(Fixture {
        epoch: uuid::Uuid::new_v4().simple().to_string(),
        snapshot: Map::from_iter([
            ("bots".into(), json!(bots)),
            ("botQueuedMessages".into(), queues),
            ("sections".into(), json!(sections)),
            (
                "departmentMeta".into(),
                json!({ "members": {}, "coordination": { "enabled": false, "mode": "all" } }),
            ),
            ("groups".into(), json!(groups)),
            ("computerControl".into(), json!(computer_control)),
            ("together".into(), json!({ "newBot": true })),
        ]),
    })
}

#[cfg(feature = "contract-fixture")]
pub(super) fn project_empty_bot(bot: Value) -> io::Result<Value> {
    project_bot(bot, |_| {
        Ok(Page {
            messages: Vec::new(),
            has_more: false,
            active_leaf_id: None,
        })
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KeptMain {
    id: String,
    under: Option<String>,
}

pub(super) fn is_open(task: &Value) -> bool {
    task.get("archivedAt").is_none()
}

pub(super) fn counts_as_unread(task: &Value) -> bool {
    js::truthy(task.get("unread")) && !js::truthy(task.get("routineRunId")) && is_open(task)
}

#[cfg(feature = "contract-fixture")]
fn main_thread(
    record: &mut Map<String, Value>,
    tasks: &[Value],
    active: &str,
) -> io::Result<String> {
    let main = archive_main(record, tasks, active)?.0;
    record.remove("mainThreadChoice");
    record.remove("mainThreadKept");
    Ok(main)
}

fn archive_main(
    record: &Map<String, Value>,
    tasks: &[Value],
    active: &str,
) -> io::Result<(String, Option<String>)> {
    let choice = record
        .get("mainThreadChoice")
        .cloned()
        .map(serde_json::from_value::<String>)
        .transpose()?;
    let kept = record
        .get("mainThreadKept")
        .cloned()
        .map(serde_json::from_value::<KeptMain>)
        .transpose()?;
    let saved = kept
        .filter(|kept| kept.under == choice)
        .map(|kept| kept.id)
        .or(choice);
    let tasks: Vec<_> = tasks
        .iter()
        .filter(|task| !js::truthy(task.get("routineRunId")))
        .collect();
    let oldest = |open_only: bool| {
        tasks
            .iter()
            .copied()
            .filter(|task| !open_only || is_open(task))
            .min_by_key(|task| task["createdAt"].as_u64().unwrap_or(u64::MAX))
    };
    let open_task = |id: &str| {
        tasks
            .iter()
            .copied()
            .find(|task| task["threadId"] == id && is_open(task))
    };
    let open = saved
        .as_deref()
        .and_then(open_task)
        .or_else(|| {
            tasks
                .iter()
                .copied()
                .rev()
                .filter(|task| is_open(task))
                .filter_map(|task| task["askedAt"].as_u64().map(|at| (at, task)))
                .max_by_key(|(at, _)| *at)
                .map(|(_, task)| task)
        })
        .or_else(|| open_task(active))
        .or_else(|| oldest(true));
    let id = |task: &Value| fixture_id(&task["threadId"]).map(str::to_owned);
    if let Some(task) = open {
        let main = id(task)?;
        let new_saved = (saved.as_ref() != Some(&main)).then(|| main.clone());
        return Ok((main, new_saved));
    }
    let main = oldest(false)
        .map(id)
        .transpose()?
        .unwrap_or_else(|| active.to_owned());
    Ok((main, None))
}

fn visible_task_title(task: &Map<String, Value>, main: bool) -> Option<Value> {
    if main
        && (task.get("titleMode").and_then(Value::as_str) == Some("automatic")
            || (!task.contains_key("titleMode")
                && (task.get("titleFromFirstMessage") == Some(&Value::Bool(true))
                    || matches!(
                        task.get("title").and_then(Value::as_str),
                        Some("New thread" | "New task")
                    ))))
    {
        Some(json!("Main"))
    } else {
        task.get("title").cloned()
    }
}

pub(super) struct MainProjection {
    main: String,
    pub(super) kept: Option<String>,
    titles: HashMap<String, Value>,
}

impl MainProjection {
    pub(super) fn read(
        lease: &WorkspaceLease,
        bot: &str,
        active: &str,
        change: impl FnOnce(&mut Map<String, Value>, &mut [Value]) -> Option<()>,
    ) -> Option<Self> {
        let mut roster = read_leased_part(lease, Part::Bots).ok()?;
        let record = roster
            .as_array_mut()?
            .iter_mut()
            .find(|row| row["id"] == bot)?
            .as_object_mut()?;
        let Value::Array(mut tasks) = record.remove("tasks")? else {
            return None;
        };
        change(record, &mut tasks)?;
        let (main, kept) = archive_main(record, &tasks, active).ok()?;
        let titles = tasks
            .iter()
            .filter_map(|task| {
                let id = task["threadId"].as_str()?;
                visible_task_title(task.as_object()?, id == main)
                    .map(|title| (id.to_owned(), title))
            })
            .collect();
        Some(Self { main, kept, titles })
    }

    pub(super) fn apply(self, bot: &mut Value) {
        bot["mainThreadId"] = json!(self.main);
        for task in bot["tasks"].as_array_mut().expect("projected tasks") {
            if let Some(title) = self
                .titles
                .get(task["threadId"].as_str().expect("projected id"))
            {
                task["title"] = title.clone();
            }
        }
    }
}

#[cfg(feature = "contract-fixture")]
fn project_bot(bot: Value, read_page: impl FnOnce(&str) -> io::Result<Page>) -> io::Result<Value> {
    let active = fixture_id(&bot["threadId"])?.to_owned();
    let model = serde_json::to_value(Model::deserialize(bot["modelSelection"].clone())?)?;
    let mut record = Map::deserialize(bot)?;
    let tasks = Vec::<Value>::deserialize(record.remove("tasks").ok_or_else(outside_scope)?)?;
    let main = main_thread(&mut record, &tasks, &active)?;
    if record.get("approvalMode").and_then(Value::as_str) != Some("ask")
        || record.get("autoApprove").is_some_and(|auto| auto != false)
        || record
            .get("defaultBot")
            .is_some_and(|value| value != &json!({}))
    {
        return Err(outside_scope());
    }
    let mut seen = HashSet::new();
    let mut shown = Vec::with_capacity(tasks.len());
    for task in tasks {
        let thread = fixture_id(&task["threadId"])?.to_owned();
        let api_thread = task["botApi"] == true;
        let approval_mode = match task.get("approvalMode") {
            None => true,
            Some(mode) if api_thread => matches!(
                mode.as_str(),
                Some("ask" | "edits" | "auto" | "full" | "custom")
            ),
            Some(mode) => mode == "ask",
        };
        let auto_approve = task
            .get("autoApprove")
            .is_none_or(|auto| auto == false || api_thread && auto == true);
        let allowed = task.get("alwaysAllow").is_none_or(|rules| {
            rules == &json!([])
                || api_thread
                    && rules
                        .as_array()
                        .is_some_and(|rules| rules.iter().all(Value::is_string))
        });
        if !seen.insert(thread.clone()) || !approval_mode || !auto_approve || !allowed {
            return Err(outside_scope());
        }
        let mut task = Map::deserialize(task)?;
        fields(
            &mut task,
            TASK_FIELDS,
            &[
                "resumeCursors",
                "lastInstanceId",
                "askedAt",
                "lastContextModel",
                "appliedCompactionId",
                "contextFloor",
                "handedMessages",
            ],
        )?;
        match task.get("unread") {
            Some(Value::Bool(_)) => {}
            None if thread != active => {}
            _ => return Err(outside_scope()),
        }
        if ["botApi", "botApiAsOwner", "outside"]
            .iter()
            .any(|key| task.get(*key).is_some_and(|flag| flag != true))
            || task.contains_key("botApiAsOwner") && !task.contains_key("botApi")
        {
            return Err(outside_scope());
        }
        if ["archivedAt", "snoozedUntil"].iter().any(|key| {
            task.get(*key)
                .is_some_and(|value| !value.as_f64().is_some_and(|at| at.is_finite() && at >= 0.0))
        }) {
            return Err(outside_scope());
        }
        if ["heldUnread", "lastReadMessageId", "pinnedMessageId"]
            .iter()
            .any(|key| task.get(*key).is_some_and(|value| !value.is_string()))
        {
            return Err(outside_scope());
        }
        if task
            .get("link")
            .is_some_and(|value| value.as_str().and_then(ThreadLink::parse).is_none())
            || task
                .get("linkAuto")
                .is_some_and(|value| !value.is_boolean())
        {
            return Err(outside_scope());
        }
        if let Some(title) = visible_task_title(&task, thread == main) {
            task.insert("title".into(), title);
        }
        let model = match task.get("modelSelection") {
            Some(own) => serde_json::to_value(Model::deserialize(own.clone())?)?,
            None => model.clone(),
        };
        let follows_bot = !task.contains_key("modelSelection");
        task.extend([
            ("modelSelection".into(), model),
            ("followsBotModel".into(), json!(follows_bot)),
            ("activity".into(), json!("idle")),
            ("busy".into(), json!(false)),
            ("waitingForTeammates".into(), json!(false)),
        ]);
        shown.push(Value::Object(task));
    }
    if let Some(installed) = record.get("installedPackage") {
        serde_json::from_value::<PackageWire>(installed.clone())?;
    }
    if record.get("composio").is_some_and(|value| value != false)
        || record.get("hidden").is_some_and(|value| value != false)
        || record
            .get("chiefOfStaff")
            .is_some_and(|value| !value.is_boolean())
        || record.get("chiefOfStaff") == Some(&Value::Bool(true)) && record.get("section").is_none()
        || record
            .get("connectorTools")
            .is_some_and(|value| value != &json!({}))
        || record
            .get("mcpServers")
            .is_some_and(|value| value != &json!([]))
    {
        return Err(outside_scope());
    }
    fields(
        &mut record,
        BOT_FIELDS,
        &[
            "resumeCursors",
            "unread",
            "threadsIn",
            "mcpServers",
            "pinnedMessageId",
            "rewound",
        ],
    )?;
    record.insert("activity".into(), json!("idle"));
    record.insert("busy".into(), json!(false));
    let page = read_page(&active)?;
    record.extend([
        ("unread".into(), json!(shown.iter().any(counts_as_unread))),
        ("waitingForTeammates".into(), json!(false)),
        ("mainThreadId".into(), json!(main)),
        ("avatarUrl".into(), Value::Null),
        ("tasks".into(), json!(shown)),
        ("messages".into(), json!(page.messages)),
        ("hasMore".into(), json!(page.has_more)),
        ("activeLeafId".into(), json!(page.active_leaf_id)),
    ]);
    let mut bot = Value::Object(record);
    mirror_active_task(&mut bot);
    Ok(bot)
}

pub(super) fn mirror_active_task(bot: &mut Value) {
    let task = bot["tasks"]
        .as_array()
        .expect("projected tasks")
        .iter()
        .find(|task| task["threadId"] == bot["threadId"]);
    let mirrored = ["pinnedMessageId", "rewound"]
        .map(|key| (key, task.and_then(|task| task.get(key)).cloned()));
    let fields = bot.as_object_mut().expect("projected bot");
    for (key, value) in mirrored {
        if let Some(value) = value {
            fields.insert(key.into(), value);
        } else {
            fields.remove(key);
        }
    }
}

#[cfg(feature = "contract-fixture")]
pub(super) fn project_group(group: Value, bots: &[Value]) -> io::Result<Value> {
    let id = fixture_id(&group["id"])?;
    let active = fixture_id(&group["threadId"])?;
    let section = group["section"].as_str().ok_or_else(outside_scope)?;
    let members = group["memberIds"].as_array().ok_or_else(outside_scope)?;
    let valid_member = |id: &Value| members.contains(id);
    if id == active
        || members.is_empty()
        || members.iter().any(|id| {
            !bots
                .iter()
                .any(|bot| &bot["id"] == id && bot["section"] == section)
        })
    {
        return Err(outside_scope());
    }
    let responder = &group["defaultResponder"];
    match responder["kind"].as_str() {
        Some("mentions" | "everyone") => (),
        Some("member") if valid_member(&responder["botId"]) => (),
        Some("auto") if responder.get("fallbackBotId").is_none_or(valid_member) => (),
        _ => return Err(outside_scope()),
    }
    let chief = bots
        .iter()
        .find(|bot| bot["section"] == section && bot["chiefOfStaff"] == true);
    let chief_absent = chief
        .filter(|bot| !valid_member(&bot["id"]))
        .map(|bot| json!({ "botId": bot["id"], "name": bot["name"] }));
    let mut record = Map::deserialize(group)?;
    let tasks = Vec::<Value>::deserialize(record.remove("tasks").ok_or_else(outside_scope)?)?;
    let tasks = tasks
        .into_iter()
        .map(|task| {
            fixture_id(&task["threadId"])?;
            let mut task = Map::deserialize(task)?;
            fields(
                &mut task,
                &[
                    "threadId",
                    "title",
                    "createdAt",
                    "updatedAt",
                    "titleMode",
                    "creationKey",
                    "archivedAt",
                    "lastThreadOrderAt",
                    "unread",
                    "lastReadMessageId",
                    "pinnedCwd",
                    "pinnedMessageId",
                ],
                &[],
            )?;
            if ["archivedAt", "lastThreadOrderAt"].iter().any(|key| {
                task.get(*key).is_some_and(|value| {
                    !value.as_f64().is_some_and(|at| at.is_finite() && at >= 0.0)
                })
            }) {
                return Err(outside_scope());
            }
            validate_room_read_fields(&task)?;
            task.extend([
                ("working".into(), json!(false)),
                ("busyBotId".into(), Value::Null),
            ]);
            Ok(Value::Object(task))
        })
        .collect::<io::Result<Vec<_>>>()?;
    if !tasks
        .iter()
        .any(|task| task["threadId"] == record["threadId"])
    {
        return Err(outside_scope());
    }
    fields(
        &mut record,
        &[
            "id",
            "threadId",
            "name",
            "memberIds",
            "defaultResponder",
            "bulletin",
            "unread",
            "busyBotId",
            "createdAt",
            "section",
            "setupCompletedAt",
            "setupSkippedAt",
            "lastReadMessageId",
            "pinnedCwd",
            "pinnedMessageId",
        ],
        &["threadsIn"],
    )?;
    validate_room_read_fields(&record)?;
    record.extend([
        ("tasks".into(), json!(tasks)),
        ("messages".into(), json!([])),
        ("description".into(), Value::Null),
        ("turnTimeoutMinutes".into(), Value::Null),
        ("usage".into(), Value::Null),
        ("memberContext".into(), Value::Null),
        ("busyBotId".into(), Value::Null),
        ("working".into(), json!(false)),
        ("queue".into(), json!([])),
        ("chiefAbsent".into(), json!(chief_absent)),
    ]);
    Ok(Value::Object(record))
}

#[cfg(feature = "contract-fixture")]
fn validate_room_read_fields(fields: &Map<String, Value>) -> io::Result<()> {
    if fields
        .get("unread")
        .is_some_and(|unread| !unread.is_boolean())
        || ["lastReadMessageId", "pinnedCwd", "pinnedMessageId"]
            .iter()
            .any(|key| fields.get(*key).is_some_and(|value| !value.is_string()))
    {
        return Err(outside_scope());
    }
    Ok(())
}

pub(super) fn group_snapshot_page(group: &mut Value, page: Page) {
    group["messages"] = json!(page.messages);
    group["hasMore"] = json!(page.has_more);
    group["activeLeafId"] = json!(page.active_leaf_id);
}

pub(super) fn append_snapshot(bot: &mut Value, row: &Value) {
    let messages = bot["messages"].as_array_mut().expect("validated messages");
    if let Some(existing) = messages
        .iter_mut()
        .find(|existing| existing["id"] == row["id"])
    {
        *existing = row.clone();
        return;
    }
    messages.push(row.clone());
    if messages.len() > SNAPSHOT_TAIL {
        messages.remove(0);
        bot["hasMore"] = json!(true);
    }
    bot["activeLeafId"] = row["id"].clone();
}

pub(super) fn owns_thread(bots: &[Value], owner: &str, thread: &str) -> bool {
    owned_task(bots, owner, thread).is_some()
}

pub(super) fn owned_task<'a>(bots: &'a [Value], owner: &str, thread: &str) -> Option<&'a Value> {
    bots.iter().find(|bot| bot["id"] == owner)?["tasks"]
        .as_array()
        .expect("projected tasks")
        .iter()
        .find(|task| task["threadId"] == thread)
}

#[cfg(feature = "contract-fixture")]
fn fields(record: &mut Map<String, Value>, public: &[&str], private: &[&str]) -> io::Result<()> {
    for field in private {
        record.remove(*field);
    }
    let unknown: Vec<_> = record
        .keys()
        .filter(|key| !public.contains(&key.as_str()))
        .collect();
    if !unknown.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unsupported task fixture workspace fields {unknown:?}"),
        ));
    }
    Ok(())
}

fn fixture_id(value: &Value) -> io::Result<&str> {
    value
        .as_str()
        .filter(|id| {
            !id.is_empty()
                && id.len() <= 128
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
        .ok_or_else(outside_scope)
}

#[cfg(feature = "contract-fixture")]
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Model {
    instance_id: String,
    model: String,
}

#[cfg(feature = "contract-fixture")]
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PackageWire {
    #[serde(rename = "id")]
    _id: String,
    #[serde(rename = "name")]
    _name: String,
    #[serde(rename = "release")]
    _release: String,
    #[serde(rename = "source")]
    _source: PackageSource,
    #[serde(rename = "installId")]
    _install_id: String,
    #[serde(rename = "agentKey")]
    _agent_key: String,
    #[serde(rename = "requiredApps")]
    _required_apps: Vec<omb_backend::registry::RequiredApp>,
    #[serde(rename = "suggestedApproval")]
    _suggested_approval: Option<omb_backend::registry::ApprovalSuggestion>,
}

#[cfg(feature = "contract-fixture")]
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum PackageSource {
    File,
}

fn outside_scope() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "unsupported task fixture workspace",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reads_a_pinned_inline_workspace_with_the_same_phone_snapshot() {
        use crate::{desktop::Desktop, workspace::owned_read_router};
        use axum::{
            body::{Body, to_bytes},
            http::{Request, StatusCode, header},
        };
        use std::{fs, path::Path, process::Command, sync::Arc};
        use tokio::sync::{Mutex, watch};
        use tower::ServiceExt;

        let directory = tempfile::tempdir().unwrap();
        let script = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../verification/fixtures/workspace-projection.mjs");
        let status = Command::new("node")
            .arg(script)
            .arg(directory.path())
            .status()
            .unwrap();
        assert!(status.success());
        let workspace = directory.path();
        let expected: Value =
            serde_json::from_slice(&fs::read(workspace.join("expected.json")).unwrap()).unwrap();
        let files = [
            "data-format.json",
            "bots.json",
            "messages.db",
            "messages.db-wal",
            "registry.db",
            "registry.db-wal",
        ];
        let persisted = || {
            files.map(|name| match fs::read(workspace.join(name)) {
                Ok(bytes) => Some(bytes),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => panic!("read {name}: {error}"),
            })
        };
        let before = persisted();
        let lease = WorkspaceLease::acquire(workspace).unwrap();
        assert!(validate_task_workspace(&lease).is_err());
        let history = Arc::new(History::open(&lease).unwrap());
        let (fixture, _, _) = load_inline_read(&lease, &history).unwrap();
        let (_running, stopping) = watch::channel(());
        let (app, routes) = owned_read_router(
            Arc::new(Desktop::for_fixture_test([b'a'; 43])),
            stopping,
            fixture,
            history,
            Arc::new(Mutex::new(lease)),
        );
        drop(app);
        let request = |path: &str| {
            Request::builder()
                .uri(path)
                .header(header::HOST, "127.0.0.1")
                .header("sec-fetch-site", "same-origin")
        };
        let snapshot_path = "/api/bots?messages=50";
        let denied = request(snapshot_path).body(Body::empty()).unwrap();
        assert_eq!(
            routes.clone().oneshot(denied).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        let thread = expected["snapshot"]["bots"][0]["threadId"]
            .as_str()
            .unwrap();
        let history_path = format!("/api/threads/{thread}/messages");
        let mut cursor = String::new();
        for (path, key) in [
            (snapshot_path, "snapshot"),
            (history_path.as_str(), "thread"),
        ] {
            let granted = request(path)
                .header("x-openmausbot-desktop-owner", "a".repeat(43))
                .body(Body::empty())
                .unwrap();
            let response = routes.clone().oneshot(granted).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let body = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
            let mut result: Value = serde_json::from_slice(&body).unwrap();
            if key == "snapshot" {
                cursor = result
                    .as_object_mut()
                    .unwrap()
                    .remove("cursor")
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_owned();
            }
            assert_eq!(result, expected[key]);
        }
        for (since, expected) in [cursor.as_str(), "stale:0"]
            .into_iter()
            .zip(expected["events"].as_array().unwrap())
        {
            let path = format!("/api/events?window=1&frames=thread&since={since}");
            let granted = request(&path)
                .header("x-openmausbot-desktop-owner", "a".repeat(43))
                .body(Body::empty())
                .unwrap();
            let response = routes.clone().oneshot(granted).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let mut stream = response.into_body().into_data_stream();
            let frame = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                futures_util::StreamExt::next(&mut stream),
            )
            .await
            .unwrap()
            .unwrap()
            .unwrap();
            let data = std::str::from_utf8(&frame)
                .unwrap()
                .trim()
                .strip_prefix("data: ")
                .unwrap();
            let mut result: Value = serde_json::from_str(data).unwrap();
            assert_eq!(
                result.as_object_mut().unwrap().remove("cursor").unwrap(),
                cursor
            );
            assert_eq!(&result, expected);
        }
        drop(routes);
        for ((name, before), after) in files.into_iter().zip(before).zip(persisted()) {
            let initialized_wal = name.ends_with("-wal")
                && before.is_none()
                && after.as_ref().is_some_and(Vec::is_empty);
            assert!(
                initialized_wal || before == after,
                "{name} changed during read"
            );
        }
        WorkspaceLease::acquire(workspace).unwrap();
    }

    #[cfg(feature = "contract-fixture")]
    #[test]
    fn a_row_already_loaded_by_navigation_keeps_its_position_and_active_leaf() {
        let mut bot = json!({
            "messages": [{ "id": "earlier", "text": "stored" }, { "id": "latest" }],
            "activeLeafId": "latest",
            "hasMore": true,
        });
        append_snapshot(&mut bot, &json!({ "id": "earlier", "text": "updated" }));
        assert_eq!(
            bot,
            json!({
                "messages": [{ "id": "earlier", "text": "updated" }, { "id": "latest" }],
                "activeLeafId": "latest",
                "hasMore": true,
            })
        );
    }

    #[cfg(feature = "contract-fixture")]
    #[test]
    fn main_thread_prefers_open_tasks_and_falls_back_when_every_task_is_archived() {
        let archived =
            json!({ "threadId": "oldest", "createdAt": 1, "askedAt": 9, "archivedAt": 0 });
        let mut tasks = [
            json!({ "threadId": "selected", "createdAt": 3 }),
            json!({ "threadId": "other", "createdAt": 2 }),
            archived,
        ];
        let mut saved = Map::from_iter([("mainThreadChoice".into(), json!("oldest"))]);
        assert_eq!(
            main_thread(&mut saved, &tasks, "selected").unwrap(),
            "selected"
        );
        assert_eq!(
            main_thread(&mut Map::new(), &tasks, "selected").unwrap(),
            "selected"
        );
        tasks[0]["archivedAt"] = json!(7);
        assert_eq!(
            main_thread(&mut Map::new(), &tasks, "selected").unwrap(),
            "other"
        );
        tasks[1]["archivedAt"] = json!(8);
        assert_eq!(
            main_thread(&mut Map::new(), &tasks, "selected").unwrap(),
            "oldest"
        );
    }

    #[cfg(feature = "contract-fixture")]
    #[test]
    fn old_main_thread_markers_follow_the_saved_choice() {
        let tasks = [
            json!({ "threadId": "first-on-tie", "createdAt": 3, "askedAt": 9 }),
            json!({ "threadId": "recent", "createdAt": 2, "askedAt": 9 }),
            json!({ "threadId": "oldest", "createdAt": 1 }),
        ];
        for (markers, expected) in [
            (json!({}), "first-on-tie"),
            (json!({"mainThreadKept": {"id": "oldest"}}), "oldest"),
            (
                json!({"mainThreadChoice": "recent", "mainThreadKept": {"id": "oldest"}}),
                "recent",
            ),
            (
                json!({"mainThreadChoice": "former", "mainThreadKept": {"id": "recent", "under": "former"}}),
                "recent",
            ),
            (json!({"mainThreadKept": {"id": "former"}}), "first-on-tie"),
        ] {
            let mut record = Map::deserialize(markers).unwrap();
            assert_eq!(
                main_thread(&mut record, &tasks, "recent").unwrap(),
                expected
            );
            assert!(record.is_empty());
        }
    }
}
