use std::io::{self, BufRead, Write};

use super::agents::{AgentsTools, agents_tools, resolved_tool};
use super::catalog::{catalog, tool_name};
use super::json::Json;

/// Matches the pinned harness proxy's bound; the pinned agents and phone servers read unbounded lines.
pub const MAX_LINE_BYTES: usize = 1_048_576;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StdioServer {
    Agents,
    Phone,
    /// Forwards to the backend's Data endpoint, as pinned Node's harness proxy does.
    #[cfg(unix)]
    Data,
}

impl StdioServer {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "agents" => Some(Self::Agents),
            "phone" => Some(Self::Phone),
            #[cfg(unix)]
            "data" => Some(Self::Data),
            _ => None,
        }
    }
}

enum Server {
    Agents(AgentsTools),
    Phone,
}

fn not_ported(server: &str, name: &str) -> String {
    format!(
        "The {server} tool {name} has not been ported to the Rust backend, so this call was not performed. \
         Tell the person it is unavailable on this backend."
    )
}

fn reply(id: Option<&Json>, outcome: Result<Json, (i64, String)>) -> Json {
    let mut entries = vec![("jsonrpc".to_owned(), Json::text("2.0"))];
    if let Some(id) = id {
        entries.push(("id".to_owned(), id.clone()));
    }
    match outcome {
        Ok(result) => entries.push(("result".to_owned(), result)),
        Err((code, message)) => entries.push((
            "error".to_owned(),
            Json::Object(vec![
                ("code".to_owned(), Json::Number(code.into())),
                ("message".to_owned(), Json::String(message)),
            ]),
        )),
    }
    Json::Object(entries)
}

fn text_result(text: String, is_error: bool) -> Json {
    Json::Object(vec![
        (
            "content".to_owned(),
            Json::Array(vec![Json::Object(vec![
                ("type".to_owned(), Json::text("text")),
                ("text".to_owned(), Json::String(text)),
            ])]),
        ),
        ("isError".to_owned(), Json::Bool(is_error)),
    ])
}

fn tools(list: Vec<Json>) -> Json {
    Json::Object(vec![("tools".to_owned(), Json::Array(list))])
}

fn js_string(value: &Json) -> String {
    value.js_string()
}

fn initialize(server: &Server, params: &Json) -> Json {
    let given = params.get("protocolVersion");
    let (version, name, version_tag) = match server {
        Server::Agents(_) => (
            given
                .filter(|value| !matches!(value, Json::Null))
                .cloned()
                .unwrap_or(Json::text("2024-11-05")),
            "openmausbot-agents",
            "0.1.0",
        ),
        Server::Phone => (
            Json::String(
                given
                    .filter(|value| !matches!(value, Json::Null))
                    .map(js_string)
                    .unwrap_or_else(|| "2024-11-05".to_owned()),
            ),
            "openmausbot-phone",
            "1",
        ),
    };
    Json::Object(vec![
        ("protocolVersion".to_owned(), version),
        (
            "capabilities".to_owned(),
            Json::Object(vec![("tools".to_owned(), Json::Object(Vec::new()))]),
        ),
        (
            "serverInfo".to_owned(),
            Json::Object(vec![
                ("name".to_owned(), Json::text(name)),
                ("version".to_owned(), Json::text(version_tag)),
            ]),
        ),
    ])
}

fn handle(server: &Server, message: &Json, env: &dyn Fn(&str) -> Option<String>) -> Option<Json> {
    let id = message.get("id");
    let method = message.get("method");
    let params = message
        .get("params")
        .filter(|params| !matches!(params, Json::Null));
    let empty = Json::Object(Vec::new());
    let params = params.unwrap_or(&empty);
    let method_text = match (server, method) {
        (Server::Agents(_), None | Some(Json::Null | Json::Bool(false))) => return None,
        (Server::Agents(_), Some(Json::String(method))) if method.is_empty() => return None,
        (Server::Agents(_), Some(Json::Number(number))) if number.as_f64() == Some(0.0) => {
            return None;
        }
        (_, Some(Json::String(method))) => method.clone(),
        (_, Some(other)) => js_string(other),
        (Server::Phone, None) => "undefined".to_owned(),
    };
    let answer = match method_text.as_str() {
        "initialize" => Ok(initialize(server, params)),
        "notifications/initialized" | "notifications/cancelled" => return None,
        "ping" => Ok(Json::Object(Vec::new())),
        "tools/list" => Ok(match server {
            Server::Agents(agents) => tools(agents.listed.clone()),
            Server::Phone => tools(catalog().phone.tools.clone()),
        }),
        "tools/call" => {
            let name = match (server, params.get("name")) {
                (_, Some(Json::String(name))) => name.clone(),
                (Server::Phone, Some(Json::Null) | None) => String::new(),
                (Server::Agents(_), None) => "undefined".to_owned(),
                (_, Some(other)) => js_string(other),
            };
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or(Json::Object(Vec::new()));
            match server {
                Server::Agents(agents) => {
                    let runs = resolved_tool(&name, &arguments);
                    if agents.available.iter().any(|tool| tool_name(tool) == runs) {
                        #[cfg(unix)]
                        if let Some((text, is_error)) =
                            super::agents_call::call(&name, runs, &arguments, env)
                        {
                            return Some(reply(id, Ok(text_result(text, is_error))));
                        }
                        Ok(text_result(not_ported("agents", &name), true))
                    } else {
                        Err((-32602, format!("Unknown tool: {name}")))
                    }
                }
                Server::Phone => {
                    if name == "status" {
                        #[cfg(unix)]
                        let result = super::phone::status(env);
                        #[cfg(not(unix))]
                        let result = text_result(not_ported("phone", &name), true);
                        Ok(result)
                    } else if catalog()
                        .phone
                        .tools
                        .iter()
                        .any(|tool| tool_name(tool) == name)
                    {
                        Ok(text_result(not_ported("phone", &name), true))
                    } else {
                        Err((-32602, format!("Unknown tool: {name}")))
                    }
                }
            }
        }
        _ if id.is_some() => Err((-32601, format!("Method not found: {method_text}"))),
        _ => return None,
    };
    Some(reply(id, answer))
}

/// Serves one MCP stdio session: newline-delimited JSON-RPC 2.0, one answer per request, in order.
pub fn serve(
    kind: StdioServer,
    env: &dyn Fn(&str) -> Option<String>,
    mut input: impl BufRead,
    mut output: impl Write,
) -> io::Result<()> {
    let server = match kind {
        #[cfg(unix)]
        StdioServer::Data => return super::proxy::serve(env, input, output),
        StdioServer::Agents => Server::Agents(agents_tools(env).map_err(|unported| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                format!("the Rust agents server does not support {unported:?}"),
            )
        })?),
        StdioServer::Phone => Server::Phone,
    };
    let mut line = Vec::new();
    loop {
        line.clear();
        let read =
            io::Read::take(&mut input, MAX_LINE_BYTES as u64 + 1).read_until(b'\n', &mut line)?;
        if read == 0 {
            return Ok(());
        }
        if line.last() != Some(&b'\n') && line.len() > MAX_LINE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "MCP frame exceeded the size limit",
            ));
        }
        let text = String::from_utf8_lossy(&line);
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<Json>(text) else {
            continue;
        };
        if let Some(answer) = handle(&server, &message, env) {
            serde_json::to_writer(&mut output, &answer)?;
            output.write_all(b"\n")?;
            output.flush()?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(kind: StdioServer, input: &str) -> io::Result<String> {
        let mut out = Vec::new();
        serve(kind, &|_| None, input.as_bytes(), &mut out)?;
        Ok(String::from_utf8(out).unwrap())
    }

    #[test]
    fn an_oversized_frame_ends_the_session() {
        let frame = format!("{}\n", " ".repeat(MAX_LINE_BYTES + 1));
        assert_eq!(
            run(StdioServer::Phone, &frame).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn a_listed_tool_is_refused_as_not_ported_and_an_unlisted_one_as_unknown() {
        let out = run(
            StdioServer::Phone,
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"tap\"}}\n\
             {\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"nope\"}}\n",
        )
        .unwrap();
        let lines: Vec<serde_json::Value> = out
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines[0]["result"]["isError"], true);
        assert_eq!(lines[1]["error"]["code"], -32602);
    }
}
