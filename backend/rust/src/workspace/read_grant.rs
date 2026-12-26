use super::{FixturePeer, Snapshot};
use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

#[derive(Clone)]
pub(super) enum ReadGrant {
    Owner,
    Companion,
    #[cfg(unix)]
    Session(Box<crate::standalone_sessions::SessionRead>),
}

impl ReadGrant {
    pub(super) fn companion(&self) -> bool {
        matches!(self, Self::Companion)
    }

    pub(super) fn person(&self) -> Option<String> {
        #[cfg(unix)]
        if let Self::Session(session) = self {
            return session.person();
        }
        None
    }

    pub(super) fn session_id(&self) -> Option<String> {
        #[cfg(unix)]
        if let Self::Session(session) = self {
            return Some(session.id().to_owned());
        }
        None
    }

    /// Pinned Node's `ownerOrAdmin`: the desktop owner, a paired phone, or a session holding the admin scope.
    pub(super) fn admin(&self) -> bool {
        !self.member()
    }

    pub(super) fn member(&self) -> bool {
        #[cfg(unix)]
        if let Self::Session(session) = self {
            return matches!(
                session.viewer(),
                crate::standalone_sessions::SessionViewer::Client { .. }
            );
        }
        false
    }

    #[cfg(feature = "companion-direct")]
    pub(super) fn cookie_session(&self) -> bool {
        #[cfg(unix)]
        if let Self::Session(session) = self {
            return session.via_cookie();
        }
        false
    }

    pub(super) fn live(&self) -> bool {
        #[cfg(unix)]
        if let Self::Session(session) = self {
            return session.live().is_some();
        }
        true
    }

    pub(super) async fn authority_changed(&self) {
        #[cfg(unix)]
        if let Self::Session(session) = self {
            let mut changes = session.changes();
            changes.borrow_and_update();
            let Some(expires) = session.live() else {
                return;
            };
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(u64::MAX, |duration| {
                    duration.as_millis().min(u128::from(u64::MAX)) as u64
                });
            tokio::select! {
                _ = changes.changed() => (),
                _ = tokio::time::sleep(std::time::Duration::from_millis(expires.saturating_sub(now))) => (),
            }
            return;
        }
        std::future::pending::<()>().await;
    }

    pub(super) fn response(&self, response: Response) -> Response {
        if !self.live() {
            return expired();
        }
        #[cfg(unix)]
        if let Self::Session(session) = self {
            let mut response = response;
            session.apply_renewal(&mut response);
            return response;
        }
        response
    }

    pub(super) fn visibility(&self, projection: &Map<String, Value>) -> Visibility {
        #[cfg(unix)]
        if let Self::Session(session) = self
            && let crate::standalone_sessions::SessionViewer::Client { email } = session.viewer()
        {
            return Visibility::member(projection, email.as_deref());
        }
        Visibility::all()
    }

    pub(super) fn encode(
        &self,
        snapshot: &mut Snapshot,
        sequence: u64,
        cursor: impl FnOnce() -> String,
    ) -> serde_json::Result<axum::body::Bytes> {
        if self.member() {
            let mut projection = (**snapshot).clone();
            self.visibility(&projection).projection(&mut projection);
            return Snapshot::new(projection).encode(FixturePeer::Local, sequence, cursor);
        }
        snapshot.encode(
            if self.companion() {
                FixturePeer::Companion
            } else {
                FixturePeer::Local
            },
            sequence,
            cursor,
        )
    }
}

/// Who asks on a route a paired phone and a signed-in session may both reach. `client`: pinned Node's `requiredScope` is
/// `client` for it; `write`: it changes something, so the desktop owner shows its capability and a browser's session
/// its own page.
#[cfg(unix)]
pub(super) fn caller(
    desktop: &crate::desktop::Desktop,
    headers: &axum::http::HeaderMap,
    companion: bool,
    client: bool,
    write: bool,
) -> Result<ReadGrant, Box<Response>> {
    if companion {
        return Ok(ReadGrant::Companion);
    }
    if let Some(sessions) = desktop.session_authority()
        && let Some(session) = sessions.read_workspace_session(headers, !client)?
    {
        if client {
            session.require_client()?;
        }
        if write {
            session.require_own_page(headers)?;
        }
        return Ok(ReadGrant::Session(Box::new(session)));
    }
    let peer = if write {
        desktop.authorize_fixture_mutation(headers)
    } else {
        desktop.authorize_fixture_read(headers)
    };
    match peer {
        Ok(FixturePeer::Local) => Ok(ReadGrant::Owner),
        Ok(FixturePeer::Companion) => Ok(ReadGrant::Companion),
        Err(refusal) => Err(Box::new(crate::protocol::refusal_response(refusal))),
    }
}

pub(super) fn expired() -> Response {
    (StatusCode::UNAUTHORIZED, Json(json!({
        "error": "unauthorized: this session has expired or was revoked; pair this device again",
        "errorKey": "serverError.auth.sessionExpired", "code": "session_revoked",
    }))).into_response()
}

pub(super) struct AudienceState {
    records: HashMap<String, Value>,
    pub(super) changed_at: u64,
}

impl AudienceState {
    pub(super) fn new(projection: &Map<String, Value>) -> Self {
        let mut state = Self {
            records: HashMap::new(),
            changed_at: 0,
        };
        for (key, kind) in [("bots", "bot"), ("groups", "group")] {
            for record in rows(projection, key) {
                if let Some(id) = record["id"].as_str() {
                    state
                        .records
                        .insert(format!("{kind}:{id}"), Self::signature(kind, record));
                }
            }
        }
        state
    }

    fn signature(kind: &str, record: &Value) -> Value {
        if kind == "bot" {
            json!([
                record["visibility"],
                record["threadId"],
                record["tasks"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|task| &task["threadId"])
                    .collect::<Vec<_>>()
            ])
        } else {
            json!([
                record["audienceFloor"],
                record["memberIds"],
                record["crossDepartment"],
                record["threadId"]
            ])
        }
    }

    pub(super) fn observe(
        &mut self,
        projection: &Map<String, Value>,
        kind: &str,
        payload: &Value,
        sequence: u64,
    ) {
        let (collection, entity, id) = match kind {
            "bot" => ("bots", "bot", payload["bot"]["id"].as_str()),
            "group" => ("groups", "group", payload["group"]["id"].as_str()),
            "bot.deleted" => ("bots", "bot", payload["botId"].as_str()),
            "group.deleted" => ("groups", "group", payload["groupId"].as_str()),
            _ => return,
        };
        let Some(id) = id else {
            return;
        };
        let key = format!("{entity}:{id}");
        let current = rows(projection, collection)
            .iter()
            .find(|record| record["id"] == id)
            .map(|record| Self::signature(entity, record));
        if self.records.get(&key) != current.as_ref() {
            self.changed_at = sequence;
            if let Some(current) = current {
                self.records.insert(key, current);
            } else {
                self.records.remove(&key);
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Seen {
    bots: HashSet<String>,
    groups: HashSet<String>,
}

pub(super) struct Visibility {
    member: bool,
    restricted: bool,
    bots: HashSet<String>,
    groups: HashSet<String>,
    threads: HashSet<String>,
    owned: HashSet<String>,
    sections: HashSet<String>,
}

fn rows<'a>(projection: &'a Map<String, Value>, key: &str) -> &'a [Value] {
    projection
        .get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn audience(value: Option<&Value>, email: Option<&str>) -> bool {
    match value {
        None | Some(Value::Null) => true,
        Some(Value::String(value)) => value == "everyone",
        Some(Value::Object(value)) if value.len() == 1 => {
            let Some(people) = value.get("people").and_then(Value::as_array) else {
                return false;
            };
            if people.len() > 500 || people.iter().any(|entry| !entry.is_string()) {
                return false;
            }
            let Some(email) = email.filter(|email| email.contains('@')) else {
                return false;
            };
            people.iter().filter_map(Value::as_str).any(|entry| {
                let entry = entry.trim().to_lowercase();
                entry == email || entry.starts_with('@') && email.ends_with(&entry)
            })
        }
        _ => false,
    }
}

impl Visibility {
    fn all() -> Self {
        Self {
            member: false,
            restricted: false,
            bots: HashSet::new(),
            groups: HashSet::new(),
            threads: HashSet::new(),
            owned: HashSet::new(),
            sections: HashSet::new(),
        }
    }

    fn member(projection: &Map<String, Value>, email: Option<&str>) -> Self {
        let email = email.map(|email| email.trim().to_lowercase());
        let bots = rows(projection, "bots");
        let groups = rows(projection, "groups");
        let restricted = bots.iter().any(|bot| {
            !matches!(bot.get("visibility"), None | Some(Value::Null))
                && bot["visibility"] != "everyone"
        }) || groups.iter().any(|group| {
            !matches!(group.get("audienceFloor"), None | Some(Value::Null))
                && group["audienceFloor"] != "everyone"
        });
        let mut out = Self {
            member: true,
            restricted,
            ..Self::all()
        };
        for bot in bots {
            if audience(bot.get("visibility"), email.as_deref()) {
                out.add(bot, false);
            }
        }
        for group in groups {
            let members = group["memberIds"].as_array();
            let known: Vec<_> = members
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|id| bots.iter().any(|bot| bot["id"] == *id))
                .collect();
            let visible = !restricted
                || !known.is_empty()
                    && (if group["crossDepartment"] == true {
                        known.iter().any(|id| out.bots.contains(*id))
                    } else {
                        known.iter().all(|id| out.bots.contains(*id))
                    })
                    && audience(group.get("audienceFloor"), email.as_deref())
                || restricted
                    && known.is_empty()
                    && group["defaultKind"] == "team"
                    && members.is_some_and(Vec::is_empty)
                    && audience(group.get("audienceFloor"), email.as_deref());
            if visible {
                out.add(group, true);
            }
        }
        let mut owned = HashSet::new();
        for (records, group) in [(bots, false), (groups, true)] {
            for record in records {
                let visible = record["id"].as_str().is_some_and(|id| {
                    if group {
                        out.groups.contains(id)
                    } else {
                        out.bots.contains(id)
                    }
                });
                for thread in std::iter::once(&record["threadId"])
                    .chain(
                        record["tasks"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(|task| &task["threadId"]),
                    )
                    .filter_map(Value::as_str)
                {
                    if owned.insert(thread.to_owned()) && visible {
                        out.threads.insert(thread.to_owned());
                    }
                }
            }
        }
        out.owned = owned;
        out
    }

    /// Pinned Node's `VisibleSet.everything` off a Team Cloud.
    pub(super) fn everything(&self) -> bool {
        !self.member || !self.restricted
    }

    /// Pinned Node's `VisibleSet.hides` off a Team Cloud: a conversation no bot or room holds is hidden from nobody.
    pub(super) fn hides(&self, thread: &str) -> bool {
        !self.everything() && self.owned.contains(thread) && !self.threads.contains(thread)
    }

    /// Pinned Node's `notificationListedFor` off a Team Cloud: what one caller's notification list holds and what its
    /// read marks may change.
    pub(super) fn listed(&self, row: &Value) -> bool {
        (!self.member || row["kind"] != "spend")
            && row["threadId"]
                .as_str()
                .filter(|thread| !thread.is_empty())
                .is_none_or(|thread| !self.hides(thread))
    }

    /// Pinned Node's `routineVisible` off a Team Cloud.
    pub(super) fn routine(&self, routine: &Value) -> bool {
        if self.everything() {
            return true;
        }
        match routine["groupId"]
            .as_str()
            .filter(|group| !group.is_empty())
        {
            Some(group) => self.group(group),
            None => routine["botId"].as_str().is_some_and(|bot| self.bot(bot)),
        }
    }

    fn add(&mut self, record: &Value, group: bool) {
        if let Some(id) = record["id"].as_str() {
            if group {
                self.groups.insert(id.to_owned());
            } else {
                self.bots.insert(id.to_owned());
            }
        }
        self.sections
            .insert(record["section"].as_str().unwrap_or("").trim().to_owned());
    }

    pub(super) fn bot(&self, id: &str) -> bool {
        !self.member || self.bots.contains(id)
    }
    pub(super) fn group(&self, id: &str) -> bool {
        !self.member || self.groups.contains(id)
    }
    pub(super) fn thread(&self, id: &str) -> bool {
        !self.restricted || self.threads.contains(id)
    }
    pub(super) fn row(&self, row: &Value) -> bool {
        row.get("threadId")
            .and_then(Value::as_str)
            .is_none_or(|id| self.thread(id))
            && row
                .get("botId")
                .and_then(Value::as_str)
                .is_none_or(|id| self.bot(id))
            && row
                .get("groupId")
                .and_then(Value::as_str)
                .is_none_or(|id| self.group(id))
    }

    pub(super) fn inbox_row(&self, row: &Map<String, Value>) -> bool {
        if !self.member {
            return true;
        }
        let Some(origin) = row
            .get("origin")
            .filter(|origin| origin["threadId"].is_string())
        else {
            return false;
        };
        origin["threadId"]
            .as_str()
            .is_some_and(|thread| self.thread(thread))
    }

    pub(super) fn notification(&self, row: &Value) -> bool {
        (!self.member || row["kind"] != "spend") && self.row(row)
    }

    fn control(&self, control: &mut Value) {
        if self.restricted
            && control
                .pointer("/help/threadId")
                .and_then(Value::as_str)
                .is_some_and(|thread| !self.thread(thread))
            && let Some(control) = control.as_object_mut()
        {
            control.remove("help");
            control.insert("helpReason".into(), Value::Null);
        }
    }

    fn narrow_conversation(&self, record: &mut Value) {
        if !self.member || !self.restricted {
            return;
        }
        if let Some(tasks) = record.get_mut("tasks").and_then(Value::as_array_mut) {
            tasks.retain(|task| task["threadId"].as_str().is_some_and(|id| self.thread(id)));
        }
        let hidden = record["threadId"]
            .as_str()
            .is_some_and(|thread| !self.thread(thread));
        if hidden && let Some(record) = record.as_object_mut() {
            for field in [
                "threadId",
                "messages",
                "hasMore",
                "activeLeafId",
                "pinnedMessageId",
                "rewound",
                "waitingForTeammates",
            ] {
                record.remove(field);
            }
            record.insert("messages".into(), json!([]));
            record.insert("hasMore".into(), json!(false));
            record.insert("activeLeafId".into(), Value::Null);
        }
        if record["mainThreadId"]
            .as_str()
            .is_some_and(|thread| !self.thread(thread))
            && let Some(record) = record.as_object_mut()
        {
            record.remove("mainThreadId");
        }
    }

    pub(super) fn narrow_bot(&self, bot: &mut Value) {
        if !self.member {
            return;
        }
        self.narrow_conversation(bot);
        if let Some(bot) = bot.as_object_mut() {
            bot.remove("vpsAlias");
            if self.restricted {
                bot.remove("visibility");
            }
        }
    }

    pub(super) fn seen(&self) -> Seen {
        Seen {
            bots: self.bots.clone(),
            groups: self.groups.clone(),
        }
    }

    fn department_meta(&self, meta: &mut Value) {
        if !self.member || !self.restricted {
            return;
        }
        if let Some(members) = meta.get_mut("members").and_then(Value::as_object_mut) {
            members.retain(|section, _| self.sections.contains(section.trim()));
        }
        if let Some(defaults) = meta.get_mut("defaults").and_then(Value::as_object_mut) {
            defaults.retain(|section, _| self.sections.contains(section.trim()));
        }
        if let Some(links) = meta
            .pointer_mut("/coordination/links")
            .and_then(Value::as_array_mut)
        {
            links.retain(|link| {
                link.as_array().is_some_and(|pair| {
                    pair.iter().all(|name| {
                        name.as_str()
                            .is_some_and(|name| self.sections.contains(name.trim()))
                    })
                })
            });
        }
    }

    pub(super) fn projection(&self, projection: &mut Map<String, Value>) {
        if !self.member {
            return;
        }
        if let Some(bots) = projection.get_mut("bots").and_then(Value::as_array_mut) {
            bots.retain(|bot| bot["id"].as_str().is_some_and(|id| self.bot(id)));
            bots.iter_mut().for_each(|bot| self.narrow_bot(bot));
        }
        if let Some(groups) = projection.get_mut("groups").and_then(Value::as_array_mut) {
            groups.retain(|group| group["id"].as_str().is_some_and(|id| self.group(id)));
            if self.restricted {
                for group in groups {
                    self.narrow_conversation(group);
                    if let Some(group) = group.as_object_mut() {
                        group.remove("audienceFloor");
                    }
                }
            }
        }
        if let Some(controls) = projection
            .get_mut("computerControl")
            .and_then(Value::as_object_mut)
        {
            controls.retain(|bot, _| self.bot(bot));
            controls
                .values_mut()
                .for_each(|control| self.control(control));
        }
        if let Some(queues) = projection
            .get_mut("botQueuedMessages")
            .and_then(Value::as_object_mut)
        {
            queues.retain(|thread, _| self.thread(thread));
        }
        if let Some(sections) = projection.get_mut("sections").and_then(Value::as_array_mut)
            && self.restricted
        {
            sections.retain(|section| {
                section
                    .as_str()
                    .is_some_and(|name| self.sections.contains(name.trim()))
            });
        }
        if let Some(meta) = projection.get_mut("departmentMeta") {
            self.department_meta(meta);
        }
    }

    pub(super) fn frame(
        &self,
        mut value: Value,
        seen: &mut Seen,
        projection: &Map<String, Value>,
    ) -> Option<Value> {
        if !self.member {
            return Some(value);
        }
        let kind = value["kind"].as_str()?.to_owned();
        if !matches!(kind.as_str(), "bot.deleted" | "group.deleted") && !self.row(&value) {
            return None;
        }
        match kind.as_str() {
            "bot" => {
                let id = value["bot"]["id"].as_str()?.to_owned();
                if !self.bot(&id) {
                    return seen
                        .bots
                        .remove(&id)
                        .then(|| json!({ "kind": "bot.deleted", "botId": id }));
                }
                if seen.bots.insert(id.clone())
                    && let Some(fresh) = rows(projection, "bots").iter().find(|bot| bot["id"] == id)
                    && let Some(bot) = value["bot"].as_object_mut()
                {
                    let partial = std::mem::take(bot);
                    *bot = fresh.as_object()?.clone();
                    bot.extend(partial);
                }
                self.narrow_bot(&mut value["bot"]);
            }
            "group" => {
                let id = value["group"]["id"].as_str()?.to_owned();
                if !self.group(&id) {
                    return seen
                        .groups
                        .remove(&id)
                        .then(|| json!({ "kind": "group.deleted", "groupId": id }));
                }
                if seen.groups.insert(id.clone())
                    && let Some(fresh) = rows(projection, "groups")
                        .iter()
                        .find(|group| group["id"] == id)
                    && let Some(group) = value["group"].as_object_mut()
                {
                    let partial = std::mem::take(group);
                    *group = fresh.as_object()?.clone();
                    group.extend(partial);
                }
                self.narrow_conversation(&mut value["group"]);
                if self.restricted {
                    value["group"].as_object_mut()?.remove("audienceFloor");
                }
            }
            "bot.deleted" => {
                if !seen.bots.remove(value["botId"].as_str()?) {
                    return None;
                }
            }
            "group.deleted" => {
                if !seen.groups.remove(value["groupId"].as_str()?) {
                    return None;
                }
            }
            "computer-control" => self.control(&mut value),
            "runtime" => {
                if !self.row(&value["event"])
                    || self.restricted
                        && !value["event"]["threadId"]
                            .as_str()
                            .is_some_and(|thread| self.thread(thread))
                {
                    return None;
                }
            }
            "bot.queued" => {
                if let Some(queues) = value["queues"].as_object_mut() {
                    queues.retain(|thread, _| self.thread(thread));
                }
            }
            "bots.order" => {
                if let Some(ids) = value["botIds"].as_array_mut() {
                    ids.retain(|id| id.as_str().is_some_and(|id| self.bot(id)));
                }
            }
            "groups.order" => {
                if let Some(ids) = value["groupIds"].as_array_mut() {
                    ids.retain(|id| id.as_str().is_some_and(|id| self.group(id)));
                }
            }
            "notify" => {
                if !self.notification(&value["notification"])
                    || self.restricted
                        && !value["notification"]["threadId"]
                            .as_str()
                            .is_some_and(|thread| self.thread(thread))
                {
                    return None;
                }
            }
            "sections" => {
                if self.restricted
                    && let Some(names) = value["sections"].as_array_mut()
                {
                    names.retain(|name| {
                        name.as_str()
                            .is_some_and(|name| self.sections.contains(name.trim()))
                    });
                }
            }
            "departmentMeta" => self.department_meta(&mut value["departmentMeta"]),
            _ => (),
        }
        Some(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn corpus() -> Map<String, Value> {
        serde_json::from_value(json!({
            "bots": [
                {"id":"open","threadId":"open-chat","tasks":[{"threadId":"open-task"}],"section":"Public","vpsAlias":"ssh-secret"},
                {"id":"admin","threadId":"admin-chat","section":"Private","visibility":"admins"},
                {"id":"alice","threadId":"alice-chat","section":"People","visibility":{"people":["alice@example.test"]}},
                {"id":"domain","threadId":"domain-chat","section":"People","visibility":{"people":["@example.test"]}},
                {"id":"broken","threadId":"broken-chat","section":"Private","visibility":{"unknown":true}}
            ],
            "groups":[
                {"id":"public-room","threadId":"room-chat","memberIds":["open"],"audienceFloor":"everyone","section":"Public"},
                {"id":"mixed-room","threadId":"mixed-chat","memberIds":["open","admin"],"section":"Private"},
                {"id":"old-private","threadId":"old-chat","memberIds":["open"],"audienceFloor":"admins","section":"Private"}
            ],
            "sections":["Public","Private","People"],
            "departmentMeta":{"members":{"Public":[{"name":"Public"}],"Private":[{"name":"Secret"}]},"defaults":{"Private":{"soul":"classified"}},"coordination":{"enabled":true,"mode":"all","links":[["Public","Private"]]}},
            "computerControl":{"open":{"held":true,"helpReason":"classified","help":{"threadId":"admin-chat","url":"classified"}},"admin":{}},
            "botQueuedMessages":{"open-chat":[],"admin-chat":[{"text":"classified"}]}
        })).unwrap()
    }

    #[test]
    fn pinned_standalone_member_visibility_filters_every_owned_surface() {
        let source = corpus();
        let anonymous = Visibility::member(&source, None);
        let alice = Visibility::member(&source, Some("ALICE@example.test"));
        let bob = Visibility::member(&source, Some("bob@example.test"));
        for (visible, expected) in [
            (&anonymous, vec!["open"]),
            (&alice, vec!["open", "alice", "domain"]),
            (&bob, vec!["open", "domain"]),
        ] {
            for id in ["open", "admin", "alice", "domain", "broken"] {
                assert_eq!(visible.bot(id), expected.contains(&id), "{id}");
            }
            assert!(visible.thread("open-task"));
            assert!(!visible.thread("admin-chat"));
            assert!(visible.group("public-room"));
            assert!(!visible.group("mixed-room"));
            assert!(!visible.group("old-private"));
            assert!(!visible.row(&json!({"threadId":"admin-chat"})));
            let mut projection = source.clone();
            visible.projection(&mut projection);
            assert_eq!(projection["bots"].as_array().unwrap().len(), expected.len());
            let text = serde_json::to_string(&projection).unwrap();
            for secret in [
                "admin-chat",
                "classified",
                "ssh-secret",
                "Secret",
                "Private",
                "mixed-chat",
            ] {
                assert!(!text.contains(secret), "{secret}");
            }
        }
        let mut owner = source.clone();
        Visibility::all().projection(&mut owner);
        assert_eq!(owner, source);
    }

    #[test]
    fn a_data_sheet_frame_is_visible_only_if_the_member_can_see_its_bot() {
        let source = corpus();
        let member = Visibility::member(&source, None);
        let mut seen = member.seen();
        for (bot, visible) in [("open", true), ("admin", false), ("missing", false)] {
            let frame = json!({"kind":"data", "botId":bot, "sheet":{"sources":["report"]}});
            assert_eq!(member.frame(frame, &mut seen, &source).is_some(), visible);
        }
    }

    #[test]
    fn nested_inbox_origins_spend_and_hidden_computer_help_are_filtered() {
        let source = corpus();
        let visible = Visibility::member(&source, None);
        for (thread, bot, expected) in [("open-chat", "open", true), ("admin-chat", "admin", false)]
        {
            let row = json!({"origin":{"threadId":thread,"botId":bot},"text":"private inbox"});
            assert_eq!(visible.inbox_row(row.as_object().unwrap()), expected);
        }
        assert!(!visible.inbox_row(json!({"text":"unidentified"}).as_object().unwrap()));
        assert!(!visible.notification(&json!({"kind":"spend","title":"private billing"})));
        assert!(visible.notification(&json!({"kind":"status","title":"public status"})));
        let mut seen = visible.seen();
        let frame = visible.frame(json!({"kind":"computer-control","botId":"open","held":true,"helpReason":"classified","help":{"threadId":"admin-chat"}}), &mut seen, &source).unwrap();
        assert!(frame.get("help").is_none());
        assert!(frame["helpReason"].is_null());
        assert!(
            visible
                .frame(
                    json!({"kind":"notify","notification":{"title":"private"}}),
                    &mut seen,
                    &source
                )
                .is_none()
        );
    }

    #[test]
    fn notification_lists_and_routines_follow_pinned_node_off_a_team_cloud() {
        let source = corpus();
        let member = Visibility::member(&source, None);
        assert!(!member.listed(&json!({"kind":"spend"})));
        assert!(!member.listed(&json!({"kind":"status","threadId":"admin-chat"})));
        assert!(member.listed(&json!({"kind":"status","threadId":"open-task","botId":"admin"})));
        assert!(member.listed(&json!({"kind":"status","threadId":"deleted-chat"})));
        assert!(member.listed(&json!({"kind":"status","threadId":""})));
        assert!(Visibility::all().listed(&json!({"kind":"spend","threadId":"admin-chat"})));
        assert!(member.routine(&json!({"botId":"open"})));
        assert!(!member.routine(&json!({"botId":"admin"})));
        assert!(!member.routine(&json!({"botId":"missing"})));
        assert!(!member.routine(&json!({"botId":"open","groupId":"mixed-room"})));
        assert!(member.routine(&json!({"botId":"admin","groupId":"public-room"})));
        assert!(!member.everything());
        let open: Map<String, Value> = serde_json::from_value(json!({
            "bots": [{"id":"open","threadId":"open-chat"}], "groups": []
        }))
        .unwrap();
        let everything = Visibility::member(&open, None);
        assert!(everything.everything());
        assert!(everything.routine(&json!({"botId":"missing"})));
        assert!(!everything.hides("open-chat"));
        assert!(!everything.listed(&json!({"kind":"spend"})));
    }

    #[test]
    fn explicit_cross_department_rooms_keep_the_pinned_exception() {
        let mut source = corpus();
        assert!(!Visibility::member(&source, None).group("mixed-room"));
        source["groups"][1]["crossDepartment"] = json!(true);
        assert!(Visibility::member(&source, None).group("mixed-room"));
        let visible = Visibility::member(&source, None);
        assert!(
            visible.inbox_row(
                json!({
                    "origin":{"threadId":"mixed-chat","botId":"admin"},
                    "from":{"botId":"admin"},"workingFor":{"botId":"admin"}
                })
                .as_object()
                .unwrap()
            )
        );
        source["groups"][1]["audienceFloor"] = json!("admins");
        assert!(!Visibility::member(&source, None).group("mixed-room"));
    }

    #[test]
    fn duplicate_visible_holders_cannot_expose_a_hidden_first_owners_transcript() {
        let mut source = corpus();
        source
            .get_mut("bots")
            .unwrap()
            .as_array_mut()
            .unwrap()
            .push(json!({
                "id":"duplicate", "threadId":"admin-chat", "messages":[{"text":"classified"}],
                "mainThreadId":"admin-chat", "tasks":[{"threadId":"admin-chat"}], "section":"Public"
            }));
        let visible = Visibility::member(&source, None);
        assert!(visible.bot("duplicate"));
        assert!(!visible.thread("admin-chat"));
        let mut narrowed = source.clone();
        visible.projection(&mut narrowed);
        let duplicate = narrowed["bots"]
            .as_array()
            .unwrap()
            .iter()
            .find(|bot| bot["id"] == "duplicate")
            .unwrap();
        assert!(duplicate.get("threadId").is_none());
        assert!(duplicate["messages"].as_array().unwrap().is_empty());
        assert!(duplicate["tasks"].as_array().unwrap().is_empty());
        assert!(
            !serde_json::to_string(&narrowed)
                .unwrap()
                .contains("classified")
        );
    }

    #[test]
    fn permission_changes_invalidate_scoped_replay_without_invalidating_ordinary_edits() {
        let mut source = corpus();
        let mut audience = AudienceState::new(&source);
        audience.observe(
            &source,
            "bot",
            &json!({"bot":{"id":"open","name":"Renamed"}}),
            3,
        );
        assert_eq!(audience.changed_at, 0);
        source["bots"][0]["visibility"] = json!("admins");
        audience.observe(&source, "bot", &json!({"bot":{"id":"open"}}), 4);
        assert_eq!(audience.changed_at, 4);
    }

    #[test]
    fn restricted_bot_transitions_withdraw_old_copy_and_never_replay_hidden_words() {
        let mut source = corpus();
        let visible = Visibility::member(&source, None);
        let mut seen = visible.seen();
        source["bots"][0]["visibility"] = json!("admins");
        let restricted = Visibility::member(&source, None);
        assert_eq!(
            restricted.frame(
                json!({"kind":"bot","bot":{"id":"open","messages":[{"text":"hidden"}]}}),
                &mut seen,
                &source
            ),
            Some(json!({"kind":"bot.deleted","botId":"open"}))
        );
        assert!(
            restricted
                .frame(
                    json!({"kind":"message","threadId":"open-chat","message":{"text":"hidden"}}),
                    &mut seen,
                    &source
                )
                .is_none()
        );
        assert!(
            restricted
                .frame(
                    json!({"kind":"bot","bot":{"id":"admin"}}),
                    &mut seen,
                    &source
                )
                .is_none()
        );
    }
}
