use serde::Serialize;
use serde_json::value::RawValue;

use super::InvocationError;

pub(super) const ASK_SERVER: &str = "ogb";
pub(super) const SESSION_TITLE: &str = "OpenMausBot";

/// The `sdkMcpServerManifests` the Agent SDK 0.3.321 captures from OpenMausBot's in-process `ogb` server with `ask_user`
/// allowed, as its MCP server and zod 4.6.7 render it.
const ASK_SERVER_MANIFEST: &str = include_str!("ask_server_manifest.json");

/// The query options OpenMausBot sets that reach the CLI's argv.
pub(super) struct QueryOptions<'a> {
    pub effort: Option<&'a str>,
    pub model: Option<&'a str>,
    pub resume: Option<&'a str>,
    pub allowed_tools: &'a [String],
    pub disallowed_tools: &'a [String],
    pub tools: Option<&'a [String]>,
    pub project_settings_only: bool,
    pub strict_mcp_config: bool,
    pub permission_mode: &'a str,
    pub allow_dangerously_skip_permissions: bool,
    pub additional_directories: &'a [String],
    pub session_id: Option<&'a str>,
    /// `extraArgs` in insertion order, `settings` last; `None` is a bare flag.
    pub extra_args: Vec<(&'static str, Option<&'a str>)>,
}

fn flag_value(flag: &str, value: &str) -> String {
    format!("{flag}={value}")
}

fn flag_pair(flag: String, value: &str) -> Vec<String> {
    if value.chars().count() > 1 && value.starts_with('-') {
        vec![flag_value(&flag, value)]
    } else {
        vec![flag, value.to_owned()]
    }
}

/// `ProcessTransport.initialize`'s argv for these options, without the executable.
fn sdk_argv(options: &QueryOptions) -> Vec<String> {
    let mut argv: Vec<String> = [
        "--output-format",
        "stream-json",
        "--verbose",
        "--input-format",
        "stream-json",
    ]
    .map(str::to_owned)
    .to_vec();
    if let Some(effort) = options.effort {
        argv.push(flag_value("--effort", effort));
    }
    if let Some(model) = options.model.filter(|model| !model.is_empty()) {
        argv.push(flag_value("--model", model));
    }
    argv.push("--permission-prompt-tool=stdio".to_owned());
    if let Some(resume) = options.resume.filter(|resume| !resume.is_empty()) {
        argv.push(flag_value("--resume", resume));
    }
    if !options.allowed_tools.is_empty() {
        argv.push(flag_value(
            "--allowedTools",
            &options.allowed_tools.join(","),
        ));
    }
    if !options.disallowed_tools.is_empty() {
        argv.push(flag_value(
            "--disallowedTools",
            &options.disallowed_tools.join(","),
        ));
    }
    if let Some(tools) = options.tools {
        argv.push(flag_value("--tools", &tools.join(",")));
    }
    if options.project_settings_only {
        argv.push(flag_value("--setting-sources", "project"));
    }
    if options.strict_mcp_config {
        argv.push("--strict-mcp-config".to_owned());
    }
    argv.push(flag_value("--permission-mode", options.permission_mode));
    if options.allow_dangerously_skip_permissions {
        argv.push("--allow-dangerously-skip-permissions".to_owned());
    }
    argv.push("--include-partial-messages".to_owned());
    for directory in options.additional_directories {
        argv.push(flag_value("--add-dir", directory));
    }
    if let Some(session_id) = options.session_id.filter(|id| !id.is_empty()) {
        argv.push(flag_value("--session-id", session_id));
    }
    for (name, value) in &options.extra_args {
        match value {
            None => argv.push(format!("--{name}")),
            Some(value) => argv.extend(flag_pair(format!("--{name}"), value)),
        }
    }
    argv
}

/// `cliArgsFromSdk`: each `--flag=value` becomes `--flag value` unless the value starts with `-`.
fn cli_args(argv: Vec<String>) -> Vec<String> {
    argv.into_iter()
        .flat_map(|arg| match arg.find('=') {
            Some(equals)
                if arg.starts_with("--") && equals >= 3 && !arg[equals + 1..].starts_with('-') =>
            {
                vec![arg[..equals].to_owned(), arg[equals + 1..].to_owned()]
            }
            _ => vec![arg],
        })
        .collect()
}

pub(super) fn argv(options: &QueryOptions) -> Vec<String> {
    cli_args(sdk_argv(options))
}

#[derive(Serialize)]
struct ControlRequest<'a, R> {
    request_id: &'a str,
    #[serde(rename = "type")]
    kind: &'static str,
    request: R,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Initialize<'a> {
    subtype: &'static str,
    sdk_mcp_servers: [&'static str; 1],
    sdk_mcp_server_manifests: &'a RawValue,
    #[serde(skip_serializing_if = "Option::is_none")]
    append_system_prompt: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    system_prompt_snapshot: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<&'static str>,
}

pub(super) struct InitializeOptions<'a> {
    pub request_id: &'a str,
    pub append_system_prompt: Option<&'a str>,
    pub system_prompt_snapshot: Option<bool>,
    pub new_session: bool,
}

fn json<T: Serialize>(frame: &T) -> Result<String, InvocationError> {
    serde_json::to_string(frame)
        .map_err(|_| InvocationError::Unsupported("a frame that does not serialize as JSON"))
}

pub(super) fn initialize_frame(options: &InitializeOptions) -> Result<String, InvocationError> {
    let manifests: &RawValue = serde_json::from_str(ASK_SERVER_MANIFEST)
        .map_err(|_| InvocationError::Unsupported("the recorded ask server manifest"))?;
    json(&ControlRequest {
        request_id: options.request_id,
        kind: "control_request",
        request: Initialize {
            subtype: "initialize",
            sdk_mcp_servers: [ASK_SERVER],
            sdk_mcp_server_manifests: manifests,
            append_system_prompt: options.append_system_prompt,
            system_prompt_snapshot: options.system_prompt_snapshot,
            title: options.new_session.then_some(SESSION_TITLE),
        },
    })
}

#[derive(Serialize)]
struct UserMessage<'a> {
    role: &'static str,
    content: &'a str,
}

#[derive(Serialize)]
struct UserFrame<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    message: UserMessage<'a>,
    parent_tool_use_id: Option<()>,
}

pub(super) fn user_frame(content: &str) -> Result<String, InvocationError> {
    json(&UserFrame {
        kind: "user",
        message: UserMessage {
            role: "user",
            content,
        },
        parent_tool_use_id: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_that_start_with_a_dash_keep_the_equals_form() {
        assert_eq!(
            cli_args(vec![
                "--model=-x".into(),
                "--tools=".into(),
                "--a=b=c".into()
            ]),
            ["--model=-x", "--tools", "", "--a", "b=c"]
        );
        assert_eq!(
            flag_pair("--autocompact".into(), "-"),
            ["--autocompact", "-"]
        );
        assert_eq!(
            flag_pair("--autocompact".into(), "-5"),
            ["--autocompact=-5"]
        );
    }
}
