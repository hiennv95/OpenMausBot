//! `GET /api/cloud-send/changes`: what moving some bots changes for them. Pinned Node: server/move-changes.ts,
//! server/routes/cloud-send.ts.

use super::{Reads, answer, data_root, io_failed, query, roster, say, unserved, valid_id};
use axum::http::{StatusCode, Uri};
use axum::response::Response;
use omb_backend::cloud_send::{changes, moves, stores};
use serde_json::{Map, Value, json};
use std::fs::File;
use std::io;
use std::time::{SystemTime, UNIX_EPOCH};

const IDS_MAX: usize = 500;
const NOBODY: &str = "Choose which bots move.";

/// The engines of `config.json`, `None` where this server keeps a store of what the answer would name: connectors, the
/// person's own skills, or a file it does not read as Node does.
fn instances_of(root: &File) -> io::Result<Option<Map<String, Value>>> {
    let Some(read) = moves::read_file(root, "config.json")? else {
        return Ok(Some(Map::new()));
    };
    let Some(bytes) = read else {
        return Ok(None);
    };
    let Ok(Value::Object(config)) = omb_backend::json_input::from_slice::<Value>(&bytes) else {
        return Ok(None);
    };
    let skills = match config.get("features") {
        None => false,
        Some(Value::Object(features)) => features.get("claudeUserSkills") == Some(&json!(true)),
        Some(_) => return Ok(None),
    };
    let connectors = match config.get("mcpServers") {
        None | Some(Value::Null) => false,
        Some(Value::Object(servers)) => !servers.is_empty(),
        Some(_) => true,
    };
    if skills || connectors {
        return Ok(None);
    }
    match config.get("instances") {
        None | Some(Value::Null) => Ok(Some(Map::new())),
        Some(Value::Object(instances)) => Ok(Some(instances.clone())),
        Some(_) => Ok(None),
    }
}

pub(super) async fn changes_get(reads: &Reads, uri: &Uri) -> Response {
    let ids: Vec<String> = query(uri, "bots")
        .unwrap_or_default()
        .split(',')
        .filter(|id| valid_id(id, 128))
        .take(IDS_MAX)
        .map(str::to_owned)
        .collect();
    let found = async {
        let (bots, _, dir) = roster(reads).await?;
        Ok::<_, io::Error>((bots, dir, data_root(reads).await?))
    }
    .await;
    let (bots, dir, root) = match found {
        Ok(found) => found,
        Err(cause) => return io_failed("move", &cause),
    };
    let result = tokio::task::spawn_blocking(move || {
        let bots = crate::workspace::projection::loaded_bots(&dir, bots)?;
        let asked: Vec<&str> = ids.iter().map(String::as_str).collect();
        let chosen: Vec<&str> = bots
            .iter()
            .filter_map(|bot| bot["id"].as_str().filter(|id| asked.contains(id)))
            .collect();
        if chosen.is_empty() {
            return Ok(say(StatusCode::NOT_FOUND, NOBODY));
        }
        let Some(instances) = instances_of(&root)? else {
            return Ok(unserved());
        };
        if stores::imported_held(&root)
            || chosen
                .iter()
                .any(|bot| stores::legacy_skills_held(&root, bot))
        {
            return Ok(unserved());
        }
        let own = omb_backend::skills::own::OwnSkills::new(dir.clone());
        if chosen.iter().any(|bot| {
            own.manifest_if_readable(bot).is_none_or(|manifest| {
                manifest
                    .values()
                    .any(|entry| entry.get("allBots").is_some())
            })
        }) {
            return Ok(unserved());
        }
        let skills_of = |bot: &str| -> Vec<changes::SkillText> {
            own.list(bot)
                .iter()
                .map(|skill| {
                    let name = skill["name"].as_str().unwrap_or_default().to_owned();
                    changes::SkillText {
                        enabled: skill["enabled"] == true,
                        text: own.read_file(bot, &name),
                        name,
                    }
                })
                .collect()
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |elapsed| elapsed.as_millis() as f64);
        Ok::<_, io::Error>(
            match changes::facts(&bots, &instances, &ids, now, &skills_of) {
                Ok(Some(facts)) => answer(StatusCode::OK, json!({ "v": 1, "facts": facts })),
                Ok(None) => say(StatusCode::NOT_FOUND, NOBODY),
                Err(changes::Unsaid) => unserved(),
            },
        )
    })
    .await;
    match result {
        Ok(Ok(response)) => response,
        Ok(Err(cause)) => io_failed("move", &cause),
        Err(_) => io_failed("move", &io::Error::other("the read did not finish")),
    }
}
