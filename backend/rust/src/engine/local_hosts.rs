use super::claude_invocation::Entries;
use crate::json_input;
use axum::body::{Body, to_bytes};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::net::Ipv4Addr;
use std::path::Path;
use std::time::Duration;
use tokio::net::TcpStream;

const MAX_REPLY_BYTES: usize = 8 * 1024 * 1024;
const REPLY_DEADLINE: Duration = Duration::from_millis(1200);

struct LocalHost {
    id: &'static str,
    label: &'static str,
    port: u16,
    key: Option<&'static str>,
    key_env: Option<&'static str>,
    loaded_path: Option<&'static str>,
}

const fn host(id: &'static str, label: &'static str, port: u16, key: &'static str) -> LocalHost {
    LocalHost {
        id,
        label,
        port,
        key: Some(key),
        key_env: None,
        loaded_path: None,
    }
}

const HOSTS: [LocalHost; 6] = [
    LocalHost {
        loaded_path: Some("/v1/models/status"),
        ..host("omlx", "oMLX", 8080, "omlx")
    },
    LocalHost {
        loaded_path: Some("/api/ps"),
        ..host("ollama", "Ollama", 11434, "ollama")
    },
    host("exo", "EXO", 52415, "exo"),
    LocalHost {
        loaded_path: Some("/api/v0/models"),
        ..host("lmstudio", "LM Studio", 1234, "lm-studio")
    },
    LocalHost {
        key: None,
        key_env: Some("UNSLOTH_STUDIO_AUTH_TOKEN"),
        ..host("unsloth", "Unsloth", 8888, "")
    },
    LocalHost {
        key_env: Some("RAPID_MLX_API_KEY"),
        ..host("rapid_mlx", "Rapid-MLX", 8000, "rapid-mlx")
    },
];

const HOST_ALIASES: [&str; 2] = ["local_ollama", "unsloth_api"];

/// Every id Node's `LOCAL_HOSTS` lists, aliases included.
pub const LOCAL_HOST_IDS: [&str; 8] = [
    "omlx",
    "ollama",
    "local_ollama",
    "exo",
    "lmstudio",
    "unsloth",
    "unsloth_api",
    "rapid_mlx",
];

/// The local server and model of a `host::model` pick.
pub fn pick_host(id: &str) -> Option<(&str, &str)> {
    is_host_pick(id).then(|| id.split_once("::")).flatten()
}

/// The OpenAI-compatible address of a local server, by any of its ids.
pub fn host_base_url(id: &str) -> Option<String> {
    let id = match id {
        "local_ollama" => "ollama",
        "unsloth_api" => "unsloth",
        other => other,
    };
    let host = HOSTS.iter().find(|host| host.id == id)?;
    Some(format!("http://127.0.0.1:{}/v1", host.port))
}

/// A model list as the picker holds it, before it is checked for the cache.
#[derive(Clone, Debug, PartialEq)]
pub struct Listing {
    pub default: String,
    pub options: Vec<Map<String, Value>>,
}

fn option_id(option: &Map<String, Value>) -> &str {
    option["id"].as_str().unwrap_or_default()
}

fn model_id(id: &str) -> bool {
    let word = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    let mut bytes = id.bytes();
    bytes.next().is_some_and(word)
        && bytes.all(|byte| word(byte) || matches!(byte, b'.' | b'/' | b':' | b'+' | b'@' | b'-'))
}

fn is_host_pick(id: &str) -> bool {
    id.split_once("::").is_some_and(|(host, model)| {
        (HOSTS.iter().any(|known| known.id == host) || HOST_ALIASES.contains(&host))
            && model_id(model)
    })
}

/// The model without the `-omb-<n>k` suffix that names one of our context windows on Ollama.
fn picked_name(id: &str) -> &str {
    id.rsplit_once("-omb-")
        .filter(|(_, window)| {
            window.strip_suffix('k').is_some_and(|digits| {
                !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
            })
        })
        .map_or(id, |(model, _)| model)
}

fn is_context_name(id: &str) -> bool {
    picked_name(id).len() != id.len()
}

fn base_name(id: &str) -> &str {
    id.split(':').next().unwrap_or(id)
}

#[derive(Default)]
struct Ids {
    ordered: Vec<String>,
    seen: HashSet<String>,
}

impl Ids {
    fn add(&mut self, id: &str) {
        if self.seen.insert(id.to_owned()) {
            self.ordered.push(id.to_owned());
        }
    }
}

struct Page {
    host: &'static LocalHost,
    ids: Vec<String>,
    loaded: HashSet<String>,
    windows: HashMap<String, Value>,
}

fn records(payload: &Value) -> &[Value] {
    [payload, &payload["data"], &payload["models"]]
        .into_iter()
        .find_map(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn listed_ids(payload: &Value) -> Vec<String> {
    records(payload)
        .iter()
        .filter_map(|record| {
            if let Some(id) = record.as_str() {
                return model_id(id).then_some(id);
            }
            let id = if record["id"].is_null() {
                &record["name"]
            } else {
                &record["id"]
            }
            .as_str()?;
            let lower = id.to_lowercase();
            (model_id(id)
                && !is_context_name(id)
                && !["embed", "bge-", "nomic"]
                    .iter()
                    .any(|word| lower.contains(word)))
            .then_some(id)
        })
        .map(str::to_owned)
        .collect()
}

/// Rapid-MLX also serves embedding and rerank models; only its own chat models are picks.
fn rapid_ids(payload: &Value) -> Vec<String> {
    records(payload)
        .iter()
        .filter(|record| {
            record["owned_by"] == "rapid-mlx"
                && record["capabilities"]
                    .as_array()
                    .is_some_and(|kinds| kinds.iter().any(|kind| kind == "text"))
        })
        .filter_map(|record| {
            if record["id"].is_null() {
                &record["name"]
            } else {
                &record["id"]
            }
            .as_str()
        })
        .filter(|id| model_id(id) && !is_context_name(id))
        .map(str::to_owned)
        .collect()
}

fn window(value: &Value) -> Option<&Value> {
    value
        .as_f64()
        .is_some_and(|size| size > 0.0)
        .then_some(value)
}

fn smaller(current: Option<&Value>, next: &Value) -> Value {
    match current {
        Some(current) if current.as_f64() < next.as_f64() => current.clone(),
        _ => next.clone(),
    }
}

fn running_windows(running: &Value) -> HashMap<String, Value> {
    let mut windows = HashMap::new();
    for row in running["models"].as_array().into_iter().flatten() {
        let id = row["model"].as_str().or_else(|| row["name"].as_str());
        let (Some(id), Some(size)) = (
            id.filter(|id| !id.is_empty()),
            window(&row["context_length"]),
        ) else {
            continue;
        };
        let picked = picked_name(id);
        windows.insert(id.to_owned(), size.clone());
        windows.insert(picked.to_owned(), size.clone());
        let base = base_name(picked);
        let least = smaller(windows.get(base), size);
        windows.insert(base.to_owned(), least);
    }
    windows
}

fn loaded_ids(catalog: &Value, extra: &Value) -> Ids {
    let known: HashSet<_> = listed_ids(catalog).into_iter().collect();
    let served = |raw: Vec<&str>| {
        let mut loaded = Ids::default();
        for id in raw.into_iter().map(picked_name) {
            let base = base_name(id);
            if model_id(id) && (known.is_empty() || known.contains(id) || known.contains(base)) {
                loaded.add(id);
                if known.contains(base) {
                    loaded.add(base);
                }
            }
        }
        loaded
    };
    let loaded = served(running_ids(extra));
    if !loaded.ordered.is_empty() {
        return loaded;
    }
    served(
        catalog["default_model"]
            .as_str()
            .into_iter()
            .chain(
                catalog["data"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|row| row["loaded"] == true || state(row) == "loaded")
                    .filter_map(|row| row["id"].as_str()),
            )
            .collect(),
    )
}

fn state(row: &Value) -> String {
    row["state"].as_str().unwrap_or_default().to_lowercase()
}

/// oMLX's `/v1/models/status` flags each model, and its `default_model` is only the configured one.
fn running_ids(extra: &Value) -> Vec<&str> {
    let rows = extra["models"]
        .as_array()
        .or_else(|| extra["data"].as_array())
        .map_or(&[][..], Vec::as_slice);
    let flagged = rows
        .iter()
        .any(|row| row.get("loaded").is_some() || row.get("state").is_some());
    let default = extra["default_model"].as_str().filter(|_| !flagged);
    let running = rows.iter().filter_map(|row| {
        if let Some(id) = row.as_str() {
            return (!flagged).then_some(id);
        }
        let id = ["name", "model", "id"]
            .iter()
            .find_map(|key| row[*key].as_str().filter(|id| !id.is_empty()))?;
        let state = state(row);
        let stopped = row["loaded"] == false || matches!(state.as_str(), "not-loaded" | "unloaded");
        let running =
            row["loaded"] == true || matches!(state.as_str(), "loaded" | "idle") || !flagged;
        (running && !stopped).then_some(id)
    });
    default.into_iter().chain(running).collect()
}

fn page(host: &'static LocalHost, catalog: &Value, extra: &Value, native: &Value) -> Page {
    if host.id == "lmstudio"
        && let Some(models) = native["models"].as_array()
    {
        return native_page(host, models);
    }
    if host.id == "rapid_mlx" {
        return Page {
            host,
            ids: rapid_ids(catalog),
            loaded: HashSet::new(),
            windows: HashMap::new(),
        };
    }
    let loaded = loaded_ids(if catalog.is_null() { extra } else { catalog }, extra);
    let mut ids = Ids::default();
    for id in listed_ids(catalog)
        .iter()
        .chain(&listed_ids(extra))
        .chain(&loaded.ordered)
    {
        ids.add(id);
    }
    Page {
        host,
        ids: ids.ordered,
        loaded: loaded.seen,
        windows: running_windows(extra),
    }
}

fn native_page(host: &'static LocalHost, models: &[Value]) -> Page {
    let mut page = Page {
        host,
        ids: Vec::new(),
        loaded: HashSet::new(),
        windows: HashMap::new(),
    };
    for row in models {
        let Some(key) = row["key"]
            .as_str()
            .filter(|key| row["type"] == "llm" && model_id(key))
        else {
            continue;
        };
        let instances = row["loaded_instances"]
            .as_array()
            .map_or(&[][..], Vec::as_slice);
        let size = instances
            .iter()
            .filter_map(|instance| window(&instance["config"]["context_length"]))
            .fold(None, |least: Option<Value>, next| {
                Some(smaller(least.as_ref(), next))
            })
            .or_else(|| window(&row["max_context_length"]).cloned());
        page.ids.push(key.to_owned());
        if !instances.is_empty() {
            page.loaded.insert(key.to_owned());
        }
        if let Some(size) = size {
            page.windows.insert(key.to_owned(), size);
        }
    }
    page
}

fn unsloth_key(env: &Entries<String>) -> Option<String> {
    let home = env.get("HOME").filter(|home| !home.is_empty())?;
    let saved = std::fs::read(Path::new(home).join(".unsloth/studio/auth/agent_api_key.json"));
    let saved: Value = json_input::from_slice(&saved.ok()?).ok()?;
    let text = |value: &Value| {
        value
            .as_str()
            .filter(|token| !token.is_empty())
            .map(str::to_owned)
    };
    let token = |row: &Value| {
        [&row["minted"], &row["saved"]]
            .into_iter()
            .find_map(|bucket| {
                text(bucket).or_else(|| bucket.as_array().into_iter().flatten().find_map(text))
            })
            .or_else(|| text(&row["api_key"]))
    };
    let servers = &saved["servers"];
    ["http://127.0.0.1:8888", "http://localhost:8888"]
        .iter()
        .find_map(|url| token(&servers[*url]))
        .or_else(|| {
            servers
                .as_object()
                .into_iter()
                .flat_map(Map::values)
                .find_map(token)
        })
        .or_else(|| text(&saved["api_key"]))
}

fn host_key(host: &LocalHost, env: &Entries<String>) -> String {
    host.key_env
        .and_then(|name| env.get(name))
        .filter(|key| !key.is_empty())
        .cloned()
        .or_else(|| host.key.map(str::to_owned))
        .or_else(|| unsloth_key(env))
        .unwrap_or_else(|| "local".to_owned())
}

async fn get(port: u16, path: &str, key: Option<&str>) -> Option<(u16, Value)> {
    let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await.ok()?;
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await.ok()?;
    let mut request = hyper::Request::get(path)
        .header("host", format!("127.0.0.1:{port}"))
        .header("accept", "*/*");
    if let Some(key) = key {
        request = request.header("authorization", format!("Bearer {key}"));
    }
    let request = request.body(Body::empty()).ok()?;
    let exchange = async {
        let response = sender.send_request(request).await.ok()?;
        let status = response.status();
        if !status.is_success() {
            return Some((status.as_u16(), Value::Null));
        }
        let body = to_bytes(Body::new(response.into_body()), MAX_REPLY_BYTES)
            .await
            .ok()?;
        Some((status.as_u16(), json_input::from_slice(&body).ok()?))
    };
    tokio::pin!(connection);
    tokio::pin!(exchange);
    tokio::select! {
        biased;
        reply = &mut exchange => reply,
        _ = &mut connection => exchange.await,
    }
}

async fn read(host: &LocalHost, path: &str, env: &Entries<String>) -> Value {
    let rapid = host.id == "rapid_mlx";
    let exchange = async {
        let key = (!rapid).then(|| host_key(host, env));
        let reply = get(host.port, path, key.as_deref()).await?;
        let key = host
            .key_env
            .and_then(|name| env.get(name))
            .filter(|key| rapid && !key.is_empty());
        let (Some(key), 401) = (key, reply.0) else {
            return Some(reply.1);
        };
        // Security: the key goes only to a server that answers `/health` as Rapid-MLX does.
        let (_, health) = get(host.port, "/health", None).await?;
        if !health["ready"].is_boolean()
            || !health["model_loaded"].is_boolean()
            || !health["engine_type"].is_string()
            || health.get("model_lifecycle").is_none()
        {
            return None;
        }
        Some(get(host.port, path, Some(key)).await?.1)
    };
    tokio::time::timeout(REPLY_DEADLINE, exchange)
        .await
        .ok()
        .flatten()
        .unwrap_or_default()
}

async fn probe(host: &'static LocalHost, env: &Entries<String>) -> Page {
    let optional = |path: Option<&'static str>| async move {
        match path {
            Some(path) => read(host, path, env).await,
            None => Value::Null,
        }
    };
    let (catalog, extra, native) = tokio::join!(
        read(host, "/v1/models", env),
        optional(host.loaded_path),
        optional((host.id == "lmstudio").then_some("/api/v1/models")),
    );
    page(host, &catalog, &extra, &native)
}

/// Adds what the model servers on this computer offer.
pub async fn merge(catalog: Listing, env: &Entries<String>) -> Listing {
    let pages = futures_util::future::join_all(
        HOSTS
            .iter()
            .filter(|host| host.id != "rapid_mlx" || cfg!(target_os = "macos"))
            .map(|host| probe(host, env)),
    )
    .await;
    merge_pages(catalog, &pages)
}

fn merge_pages(mut catalog: Listing, pages: &[Page]) -> Listing {
    catalog
        .options
        .retain(|option| !is_context_name(option_id(option)));
    let live: HashSet<_> = pages.iter().flat_map(|page| &page.ids).collect();
    catalog.options.retain(|option| {
        let id = option_id(option);
        is_host_pick(id)
            || option.get("custom") != Some(&Value::Bool(true))
            || !live.contains(&id.to_owned())
    });
    let mut places = HashMap::new();
    for (place, option) in catalog.options.iter().enumerate() {
        places.entry(option_id(option).to_owned()).or_insert(place);
    }
    for page in pages {
        for model in &page.ids {
            let id = format!("{}::{model}", page.host.id);
            let place = *places.entry(id.clone()).or_insert_with(|| {
                let label = format!("{model} ({})", page.host.label);
                let Value::Object(option) = json!({"id": id, "label": label, "custom": true})
                else {
                    unreachable!("a JSON object literal")
                };
                catalog.options.push(option);
                catalog.options.len() - 1
            });
            let option = &mut catalog.options[place];
            if page.loaded.contains(model) {
                option.insert("loaded".into(), Value::Bool(true));
            }
            if let Some(size) = page.windows.get(model) {
                option.insert("contextWindow".into(), size.clone());
            }
        }
    }
    catalog
}

/// Where an engine lists a local model both itself (`host/model`) and through its server, the server's row stays.
pub fn prefer_host_rows(mut catalog: Listing) -> Listing {
    let picks: HashSet<_> = catalog
        .options
        .iter()
        .map(option_id)
        .filter(|id| is_host_pick(id))
        .map(str::to_owned)
        .collect();
    if picks.is_empty() {
        return catalog;
    }
    let as_pick = |id: &str| {
        id.split_once('/')
            .filter(|(host, _)| !host.is_empty())
            .map(|(host, model)| format!("{host}::{model}"))
            .filter(|pick| picks.contains(pick))
    };
    catalog
        .options
        .retain(|option| is_host_pick(option_id(option)) || as_pick(option_id(option)).is_none());
    if !catalog.default.is_empty()
        && !catalog
            .options
            .iter()
            .any(|option| option_id(option) == catalog.default)
    {
        catalog.default = as_pick(&catalog.default).unwrap_or_else(|| {
            catalog
                .options
                .first()
                .map_or_else(String::new, |option| option_id(option).to_owned())
        });
    }
    catalog
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    const ORACLE: &str = r#"
import { mergeLocalInject } from './server/drivers/local-inject.ts';
import { preferPiInjectRows } from './server/drivers/pi-models.ts';
const { catalog, replies } = JSON.parse(process.argv[1]);
const fetchImpl = async (url) => {
  const { port, pathname } = new URL(url);
  const reply = replies[port + pathname];
  return reply === undefined ? new Response('', { status: 404 }) : new Response(JSON.stringify(reply));
};
const merged = await mergeLocalInject(catalog, { HOME: '/nonexistent' }, fetchImpl, 'darwin');
process.stdout.write(JSON.stringify(preferPiInjectRows(merged)));
"#;

    fn compare(catalog: &Value, replies: &Value) -> Value {
        let node = Command::new("node")
            .args(["--input-type=module", "-e", ORACLE])
            .arg(json!({"catalog": catalog, "replies": replies}).to_string())
            .current_dir(crate::test_upstream::root())
            .output()
            .unwrap();
        assert!(
            node.status.success(),
            "{}",
            String::from_utf8_lossy(&node.stderr)
        );
        let expected: Value = serde_json::from_slice(&node.stdout).unwrap();
        let reply = |host: &LocalHost, path: &str| replies[format!("{}{path}", host.port)].clone();
        let pages: Vec<_> = HOSTS
            .iter()
            .map(|host| {
                page(
                    host,
                    &reply(host, "/v1/models"),
                    &host
                        .loaded_path
                        .map_or(Value::Null, |path| reply(host, path)),
                    &reply(host, "/api/v1/models"),
                )
            })
            .collect();
        let listing = Listing {
            default: catalog["default"].as_str().unwrap().to_owned(),
            options: serde_json::from_value(catalog["options"].clone()).unwrap(),
        };
        let actual = prefer_host_rows(merge_pages(listing, &pages));
        assert_eq!(
            json!({"default": actual.default, "options": actual.options}),
            expected
        );
        expected
    }

    #[test]
    fn models_of_local_servers_join_the_list_like_pinned_node() {
        let catalog = json!({"default": "ollama/qwen3:8b", "options": [
            {"id": "ollama/qwen3:8b", "label": "Qwen", "custom": true, "provider": "ollama"},
            {"id": "openai/gpt-4o", "label": "GPT", "custom": true, "provider": "openai"},
            {"id": "gemma", "label": "Gemma", "custom": true},
            {"id": "gemma-kept", "label": "Kept"},
            {"id": "x:latest-omb-32k", "label": "Window name", "custom": true},
            {"id": "ollama::qwen3:8b", "label": "Saved pick", "custom": true},
            {"id": "local_ollama::old", "label": "Alias pick", "custom": true},
        ]});
        let merged = compare(
            &catalog,
            &json!({
                "8080/v1/models": {"data": [{"id": "gemma"}, {"id": "gemma-kept"}, {"id": "bge-m3"}, {"id": "-bad"}]},
                "8080/v1/models/status": {"default_model": "gemma", "models": [
                    {"id": "gemma", "loaded": false}, {"id": "gemma-kept", "loaded": true}]},
                "11434/v1/models": {"data": [{"id": "qwen3:8b"}, {"id": "llama3"}, {"id": "llama3:latest-omb-32k"}]},
                "11434/api/ps": {"models": [
                    {"name": "llama3:latest-omb-32k", "model": "llama3:latest-omb-32k", "context_length": 32768},
                    {"name": "llama3:70b", "context_length": 8192}, {"name": "qwen3:8b", "context_length": 0}]},
                "52415/v1/models": ["exo-model", "exo-model", 7, null],
                "1234/v1/models": {"data": [{"id": "ignored"}]},
                "1234/api/v1/models": {"models": [
                    {"type": "llm", "key": "loaded", "max_context_length": 9000,
                     "loaded_instances": [{"config": {"context_length": 4096}}, {"config": {"context_length": 2048}}]},
                    {"type": "llm", "key": "idle", "max_context_length": 9000, "loaded_instances": []},
                    {"type": "embedding", "key": "vectors"}]},
                "8888/v1/models": {"default_model": "sloth", "data": [{"id": "sloth"}, {"id": "other", "state": "LOADED"}]},
                "8000/v1/models": {"data": [
                    {"id": "embed-chat", "owned_by": "rapid-mlx", "capabilities": ["text"]},
                    {"id": "ranker", "owned_by": "rapid-mlx", "capabilities": ["rerank"]},
                    {"id": "foreign", "owned_by": "someone", "capabilities": ["text"]}]},
            }),
        );
        assert_eq!(merged["default"], "ollama::qwen3:8b");
        assert!(merged["options"].as_array().unwrap().len() > 10);
    }

    #[test]
    fn an_older_lm_studio_and_silent_servers_match_pinned_node() {
        let catalog = json!({"default": "lmstudio/gone", "options": [
            {"id": "lmstudio/a", "label": "A", "custom": true}, {"id": "b/c", "label": "C", "custom": true}]});
        compare(&catalog, &json!({}));
        compare(
            &catalog,
            &json!({
                "1234/v1/models": {"data": [{"id": "a"}, {"id": "b"}]},
                "1234/api/v0/models": {"data": [
                    {"id": "a", "state": "not-loaded"}, {"id": "b", "state": "loaded"}, {"id": "extra", "state": "idle"}]},
            }),
        );
    }
}
