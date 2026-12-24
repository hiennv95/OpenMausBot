use super::{BotRecord, ClaudeInstance, ThreadRecord, records::model_selection};
use crate::engine::provider_fleet::provider_fleet;
use serde_json::Value;
use std::{env, ffi::OsStr, io, os::unix::fs::PermissionsExt, path::Path};

#[derive(Debug)]
pub struct ClaudeCliUnavailable {
    pub instance_id: String,
}

impl std::fmt::Display for ClaudeCliUnavailable {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Claude CLI is unavailable.")
    }
}

impl std::error::Error for ClaudeCliUnavailable {}

pub fn resolve_claude_instance(
    config: &[u8],
    bot: &BotRecord,
    thread: &ThreadRecord,
    default_instance_id: &str,
    host_path: &OsStr,
) -> io::Result<ClaudeInstance> {
    let selection = model_selection(bot, thread).map_err(invalid)?;
    let id = selection.as_ref().map_or(default_instance_id, |selection| {
        selection.instance_id.as_str()
    });
    let fleet = provider_fleet(config)?;
    let config: Value = serde_json::from_slice(config)?;
    let instance = fleet
        .instances
        .iter()
        .find(|instance| instance.id == id)
        .filter(|instance| instance.enabled && instance.driver == "claudeAgent")
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "selected Claude instance is unavailable",
            )
        })?;
    let entry = &config["instances"][id];
    let options = &entry["config"];
    if entry["environment"]
        .as_object()
        .is_some_and(|env| !env.is_empty())
        || options["configDir"]
            .as_str()
            .is_some_and(|dir| !dir.trim().is_empty())
        || ["managed", "bedrock", "requireApiKey"]
            .iter()
            .any(|key| options[*key] == true)
        || !options["endpointModels"].is_null()
    {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "selected Claude instance requires account or endpoint configuration",
        ));
    }
    let cli = match options.get("cli") {
        None | Some(Value::Null) => "claude",
        Some(Value::String(cli)) => cli,
        Some(_) => return Err(invalid("Claude CLI must be a string")),
    };
    Ok(ClaudeInstance {
        instance_id: instance.id.clone(),
        cli: resolve_cli(cli, host_path, id)?,
        tools: tool_list(options.get("tools"))?,
        disallowed_tools: tool_list(options.get("disallowedTools"))?.unwrap_or_default(),
    })
}

/// The instance a turn selects and its driver, when the instance is enabled; `None` when it is not in the fleet.
pub fn selected_instance(
    config: &[u8],
    bot: &BotRecord,
    thread: &ThreadRecord,
    default_instance_id: &str,
) -> io::Result<Option<(String, String)>> {
    let selection = model_selection(bot, thread).map_err(invalid)?;
    let id = selection.as_ref().map_or(default_instance_id, |selection| {
        selection.instance_id.as_str()
    });
    Ok(provider_fleet(config)?
        .instances
        .into_iter()
        .find(|instance| instance.id == id && instance.enabled)
        .map(|instance| (instance.id, instance.driver)))
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn tool_list(value: Option<&Value>) -> io::Result<Option<Vec<String>>> {
    value
        .map(|value| {
            let entries = value
                .as_array()
                .ok_or_else(|| invalid("invalid Claude tool list"))?;
            let mut tools = Vec::new();
            for entry in entries {
                let tool = entry
                    .as_str()
                    .map(str::trim)
                    .filter(|tool| !tool.is_empty())
                    .ok_or_else(|| invalid("invalid Claude tool name"))?;
                if !tools.iter().any(|existing| existing == tool) {
                    tools.push(tool.to_owned());
                }
            }
            Ok(tools)
        })
        .transpose()
}

pub fn resolve_cli(cli: &str, host_path: &OsStr, instance_id: &str) -> io::Result<String> {
    let path = Path::new(cli);
    let executable = |path: &Path| {
        path.metadata()
            .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
    };
    let candidate = if path.is_absolute() {
        executable(path).then(|| path.to_owned())
    } else if !cli.is_empty() && !cli.contains('/') {
        env::split_paths(host_path)
            .filter(|directory| directory.is_absolute())
            .map(|directory| directory.join(path))
            .find(|path| executable(path))
    } else {
        return Err(invalid(
            "Claude CLI must be an absolute path or executable name",
        ));
    };
    candidate
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                ClaudeCliUnavailable {
                    instance_id: instance_id.to_owned(),
                },
            )
        })?
        .into_os_string()
        .into_string()
        .map_err(|_| invalid("Claude CLI path is not UTF-8"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn chooses_the_same_instance_as_turn_preparation() -> io::Result<()> {
        let config = serde_json::to_vec(&json!({
            "instances": {
                "default": {"driver": "claudeAgent", "config": {"cli": "sh"}},
                "bot": {"driver": "claudeAgent", "config": {"cli": "/bin/sh"}},
                "thread": {"driver": "claudeAgent", "config": {"cli": "/bin/sh", "tools": ["Read"]}},
                "account": {"driver": "claudeAgent", "config": {"cli": "/bin/sh", "configDir": "/account"}},
                "disabled": {"driver": "claudeAgent", "enabled": false, "config": {"cli": "/bin/sh"}}
            }
        }))?;
        let mut bot = BotRecord::default();
        let mut thread = ThreadRecord::default();
        let path = OsStr::new("relative:/bin");
        let select = |bot: &BotRecord, thread: &ThreadRecord| {
            resolve_claude_instance(&config, bot, thread, "default", path)
        };
        let default = select(&bot, &thread)?;
        assert_eq!(default.instance_id, "default");
        assert_eq!(default.cli, "/bin/sh");
        bot.model_selection = Some(json!({"instanceId": "bot", "model": ""}));
        assert_eq!(select(&bot, &thread)?.instance_id, "bot");
        thread.model_selection = Some(json!({"instanceId": "thread", "model": ""}));
        assert_eq!(select(&bot, &thread)?.tools, Some(vec!["Read".into()]));
        for id in ["account", "disabled", "missing"] {
            thread.model_selection = Some(json!({"instanceId": id, "model": ""}));
            assert_eq!(
                select(&bot, &thread).unwrap_err().kind(),
                io::ErrorKind::Unsupported
            );
        }
        thread.model_selection = Some(json!({"instanceId": "thread"}));
        assert_eq!(
            select(&bot, &thread).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        Ok(())
    }
}
