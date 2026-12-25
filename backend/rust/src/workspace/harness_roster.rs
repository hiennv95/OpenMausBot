use std::io;
use std::path::PathBuf;
use std::sync::Weak;

use omb_backend::harness_mcp::{Roster, RosterSource, TalkRoom, Talks};
use serde_json::{Map, Value};

use super::Workspace;

const FIELDS: [&str; 16] = [
    "id",
    "name",
    "title",
    "description",
    "section",
    "hidden",
    "chiefOfStaff",
    "managedSections",
    "defaultBot",
    "visibility",
    "createdBy",
    "reportsTo",
    "modelSelection",
    "busy",
    "activity",
    "movedTo",
];
const DEPARTMENTS_FILE: &str = "section-contexts.json";
const ELSEWHERE_FILES: [&str; 2] = [
    super::harness_history::PLACES_FILE,
    omb_backend::bot_link::STATE_FILE,
];
const MAX_DEPARTMENTS_BYTES: u64 = 1024 * 1024;

pub(crate) struct WorkspaceRoster {
    pub workspace: Weak<Workspace>,
    pub directory: PathBuf,
}

impl WorkspaceRoster {
    fn elsewhere(&self) -> io::Result<bool> {
        for name in ELSEWHERE_FILES {
            match std::fs::symlink_metadata(self.directory.join(name)) {
                Ok(_) => return Ok(true),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        Ok(false)
    }

    fn coordination(&self) -> io::Result<Value> {
        use io::Read;
        let file = match std::fs::File::open(self.directory.join(DEPARTMENTS_FILE)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Value::Null),
            Err(error) => return Err(error),
        };
        let mut bytes = Vec::new();
        file.take(MAX_DEPARTMENTS_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_DEPARTMENTS_BYTES {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let record: Value = omb_backend::json_input::from_slice(&bytes)?;
        Ok(record.get("coordination").cloned().unwrap_or(Value::Null))
    }
}

impl RosterSource for WorkspaceRoster {
    fn roster(&self) -> Option<Roster> {
        let workspace = self.workspace.upgrade()?;
        let coordination = self.coordination().ok()?;
        let elsewhere = self.elsewhere().ok()?;
        let state = workspace.state.lock().expect("workspace lock");
        let bots = state
            .snapshot
            .get("bots")
            .and_then(Value::as_array)?
            .iter()
            .map(|bot| {
                let kept: Map<String, Value> = FIELDS
                    .iter()
                    .filter_map(|key| {
                        bot.get(*key)
                            .map(|value| ((*key).to_owned(), value.clone()))
                    })
                    .collect();
                Value::Object(kept)
            })
            .collect();
        Some(Roster {
            bots,
            coordination,
            elsewhere,
            on_computer: std::env::var("OMB_DESKTOP_PARENT").as_deref() == Ok("1"),
        })
    }

    fn bot_api_thread(&self, bot_id: &str, thread_id: &str) -> bool {
        let Some(workspace) = self.workspace.upgrade() else {
            return false;
        };
        let state = workspace.state.lock().expect("workspace lock");
        state
            .snapshot
            .get("bots")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|bot| bot["id"] == bot_id)
            .flat_map(|bot| bot["tasks"].as_array().into_iter().flatten())
            .any(|task| task["threadId"] == thread_id && task["botApi"] == true)
    }

    fn talks(&self, bot_id: &str, thread_id: &str) -> Option<Talks> {
        let workspace = self.workspace.upgrade()?;
        let (own, groups) = {
            let state = workspace.state.lock().expect("workspace lock");
            let own = state.snapshot["bots"]
                .as_array()?
                .iter()
                .filter(|bot| bot["id"] == bot_id)
                .flat_map(|bot| bot["tasks"].as_array().into_iter().flatten())
                .any(|task| task["threadId"] == thread_id);
            (own, state.snapshot["groups"].as_array()?.clone())
        };
        let db = super::history::open_reader(&self.directory).ok()?;
        let rooms = groups
            .into_iter()
            .map(|record| {
                let pending = record["dm"] != true
                    && super::harness_history::setup_pending(&record, db.as_ref()).ok()?;
                Some(TalkRoom { record, pending })
            })
            .collect::<Option<_>>()?;
        Some(Talks { own, rooms })
    }
}
