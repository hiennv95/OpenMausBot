use super::EFFORT_LEVELS;
use super::probe_process::ProbeProcess;
use super::startup_catalog::ModelCatalog;
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::io;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Take};
use tokio::process::{ChildStdin, ChildStdout, Command};

const MAX_RESPONSE_BYTES: u64 = 4 * 1024 * 1024;

pub fn select_native_model(catalog: &mut ModelCatalog, model: &str, explicit_openai: bool) {
    if catalog.options.iter().any(|row| row["id"] == model) {
        catalog.default = model.to_owned();
    } else if explicit_openai && model_id(model) {
        let id = format!("openai::{model}");
        if !catalog.options.iter().any(|row| row["id"] == id) {
            catalog.options.push(Map::from_iter([
                ("id".into(), json!(id)),
                ("label".into(), json!(model)),
                ("custom".into(), json!(true)),
            ]));
        }
        catalog.default = id;
    }
}

pub fn is_native_openai_row(row: &Map<String, Value>) -> bool {
    row.len() == 3
        && row.get("custom") == Some(&Value::Bool(true))
        && row
            .get("id")
            .and_then(Value::as_str)
            .and_then(|id| id.strip_prefix("openai::"))
            .is_some_and(|model| {
                model_id(model) && row.get("label").and_then(Value::as_str) == Some(model)
            })
}

pub async fn read(command: &mut Command, deadline: Duration) -> io::Result<Option<ModelCatalog>> {
    read_until(command, deadline, std::future::pending()).await
}

pub async fn read_until(
    command: &mut Command,
    deadline: Duration,
    cancel: impl Future<Output = ()>,
) -> io::Result<Option<ModelCatalog>> {
    let mut probe = ProbeProcess::spawn(
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null()),
    )?;
    let mut input = probe.take_stdin().expect("piped Codex stdin");
    let stdout = probe.take_stdout().expect("piped Codex stdout");
    let mut output = BufReader::new(stdout.take(MAX_RESPONSE_BYTES));
    let result = tokio::select! {
        biased;
        _ = cancel => Err(io::ErrorKind::Interrupted.into()),
        result = tokio::time::timeout(deadline, discover(&mut input, &mut output)) => {
            result.unwrap_or_else(|error| Err(error.into()))
        }
    };
    probe.finish().await?;
    drop(input);
    drop(output);
    result
}

async fn discover(
    input: &mut ChildStdin,
    output: &mut BufReader<Take<ChildStdout>>,
) -> io::Result<Option<ModelCatalog>> {
    send(
        input,
        json!({"jsonrpc":"2.0", "id":1, "method":"initialize",
               "params":{"clientInfo":{"name":"openmausbot","version":"1"}}}),
    )
    .await?;
    if reply(output, 1).await?.is_none() {
        return Ok(None);
    }
    send(
        input,
        json!({"jsonrpc":"2.0","method":"initialized","params":{}}),
    )
    .await?;
    let mut cursor: Option<String> = None;
    let mut cursors = HashSet::new();
    let mut catalog = Catalog::default();
    let mut id = 2;
    loop {
        send(
            input,
            json!({"jsonrpc":"2.0","id":id,"method":"model/list","params":{"cursor":cursor,"limit":100}}),
        )
        .await?;
        let Some(page) = reply(output, id).await? else {
            return Ok(None);
        };
        if let Some(rows) = page["data"].as_array() {
            for row in rows {
                catalog.add(row);
            }
        }
        cursor = page["nextCursor"]
            .as_str()
            .filter(|next| !next.is_empty() && cursors.insert(next.to_string()))
            .map(str::to_owned);
        if cursor.is_none() {
            return Ok(catalog.finish());
        }
        id += 1;
    }
}

async fn send(input: &mut ChildStdin, message: Value) -> io::Result<()> {
    let mut line = serde_json::to_vec(&message)?;
    line.push(b'\n');
    input.write_all(&line).await
}

async fn reply(output: &mut BufReader<Take<ChildStdout>>, id: u64) -> io::Result<Option<Value>> {
    let mut line = Vec::new();
    loop {
        line.clear();
        if output.read_until(b'\n', &mut line).await? == 0 || line.last() != Some(&b'\n') {
            return Err(if output.get_ref().limit() == 0 {
                io::ErrorKind::FileTooLarge
            } else {
                io::ErrorKind::UnexpectedEof
            }
            .into());
        }
        let Ok(mut message) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        if message["id"].as_u64() == Some(id) {
            return Ok(message["error"].is_null().then(|| message["result"].take()));
        }
    }
}

#[derive(Default)]
struct Catalog {
    default: Option<String>,
    ids: HashSet<String>,
    options: Vec<Value>,
}

fn word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn model_id(id: &str) -> bool {
    let mut bytes = id.bytes();
    bytes.next().is_some_and(word)
        && bytes.all(|byte| word(byte) || matches!(byte, b'.' | b'/' | b':' | b'+' | b'-'))
}

fn tier_id(id: &str) -> bool {
    let mut bytes = id.bytes();
    bytes.next().is_some_and(|byte| byte.is_ascii_alphabetic())
        && bytes.all(|byte| word(byte) || byte == b'-')
}

impl Catalog {
    fn add(&mut self, row: &Value) {
        let Some(id) = row["id"].as_str().filter(|id| model_id(id)) else {
            return;
        };
        if row["hidden"] == true || !self.ids.insert(id.to_owned()) {
            return;
        }
        let label = row["displayName"]
            .as_str()
            .filter(|label| !label.trim().is_empty())
            .unwrap_or(id);
        let efforts: HashSet<_> = row["supportedReasoningEfforts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| {
                item.as_str().or_else(|| {
                    if item["reasoningEffort"].is_null() {
                        item["effort"].as_str()
                    } else {
                        item["reasoningEffort"].as_str()
                    }
                })
            })
            .collect();
        let efforts: Vec<_> = EFFORT_LEVELS
            .into_iter()
            .filter(|level| efforts.contains(level))
            .collect();
        let mut option = json!({"id": id, "label": label});
        if !efforts.is_empty() {
            option["effortLevels"] = json!(efforts);
        }
        if row["isDefault"] == true {
            self.default = Some(id.to_owned());
        }
        self.options.push(option.clone());
        if id.rsplit_once('+').is_some_and(|(_, tier)| tier_id(tier)) {
            return;
        }
        for tier in row["serviceTiers"].as_array().into_iter().flatten() {
            let Some(tier_id) = tier["id"].as_str().filter(|id| tier_id(id)) else {
                continue;
            };
            let name = tier["name"].as_str().unwrap_or_default().trim();
            if !name.to_ascii_lowercase().contains("fast") || row["defaultServiceTier"] == tier_id {
                continue;
            }
            let qualified = format!("{id}+{tier_id}");
            if self.ids.insert(qualified.clone()) {
                option["id"] = json!(qualified);
                option["label"] = json!(format!("{label} · {name}"));
                self.options.push(option.clone());
            }
        }
    }

    fn finish(self) -> Option<ModelCatalog> {
        let default = self
            .default
            .as_deref()
            .or_else(|| self.options.first()?["id"].as_str())?;
        ModelCatalog::from_value(json!({"default": default, "options": self.options}))
    }
}
