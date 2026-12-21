use super::claude_invocation::Entries;
use super::local_hosts::{Listing, merge, prefer_host_rows};
use super::probe_process::ProbeProcess;
use super::startup_catalog::ModelCatalog;
use crate::json_input;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, ChildStdout, Command};

const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;
const MAX_PIECE_BYTES: usize = 256 * 1024;
const MAX_REPLY_BYTES: u64 = 2 * MAX_FRAME_BYTES as u64;
const AGENT_DIR: &str = "PI_CODING_AGENT_DIR";

/// The `settings.json` entries of Pi 1.6.0 that choose a model and how to reach it. Security: never its packages,
/// extensions, skills or prompts, which run code or steer a bot.
const SETTINGS_KEPT: [&str; 9] = [
    "defaultProvider",
    "defaultModel",
    "defaultThinkingLevel",
    "transport",
    "retry",
    "httpProxy",
    "httpIdleTimeoutMs",
    "websocketConnectTimeoutMs",
    "shellPath",
];

fn agent_dir(env: &Entries<String>) -> Option<PathBuf> {
    let set = |name| env.get(name).filter(|value| !value.is_empty());
    let home = Path::new(set("HOME")?);
    let dir = match set(AGENT_DIR).map(String::as_str) {
        None => home.join(".pi/agent"),
        Some("~") => home.to_owned(),
        Some(named) => named
            .strip_prefix("~/")
            .map_or_else(|| PathBuf::from(named), |rest| home.join(rest)),
    };
    std::path::absolute(dir).ok()
}

/// The path with every folder that exists resolved, so two spellings of one folder compare equal.
fn resolved(path: &Path) -> PathBuf {
    let mut missing: Vec<OsString> = Vec::new();
    let mut existing = path;
    loop {
        if let Ok(mut real) = existing.canonicalize() {
            real.extend(missing.iter().rev());
            return real;
        }
        let (Some(parent), Some(name)) = (existing.parent(), existing.file_name()) else {
            return path.to_owned();
        };
        missing.push(name.to_owned());
        existing = parent;
    }
}

/// Points Pi at an agent folder of our own, brought up to date with the person's sign-in, providers and model settings.
/// `env` stays as it is where the person's folder is already ours or their sign-in cannot be linked.
pub fn use_own_agent_dir(env: &mut Entries<String>, data: &Path, instance: &str) {
    let Some(person) = agent_dir(env) else {
        return;
    };
    let own = data
        .join("providers/pi-own")
        .join(format!("{:x}", Sha256::digest(instance)))
        .join("agent");
    let (real, real_own) = (resolved(&person), resolved(&own));
    if real.starts_with(resolved(data)) || real_own.starts_with(&real) {
        return;
    }
    if seed(&person, &own).is_ok()
        && let Some(own) = own.to_str()
    {
        env.set(AGENT_DIR, own.to_owned());
    }
}

fn seed(person: &Path, own: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(own)?;
    link(&person.join("auth.json"), &own.join("auth.json"))?;
    let _ = link(&person.join("bin"), &own.join("bin"));
    let models = fs::read(person.join("models.json")).ok();
    copy_changed(own, "models.json", models.as_deref())?;
    copy_changed(
        own,
        "settings.json",
        kept_settings(&person.join("settings.json")).as_deref(),
    )
}

fn link(target: &Path, link: &Path) -> io::Result<()> {
    let Ok(want) = target.metadata() else {
        // A link left behind would send Pi's writes to a file that is gone.
        if link.symlink_metadata().is_ok() && link.metadata().is_err() {
            fs::remove_file(link)?;
        }
        return Ok(());
    };
    if link
        .metadata()
        .is_ok_and(|have| (have.dev(), have.ino()) == (want.dev(), want.ino()))
    {
        return Ok(());
    }
    if let Ok(stale) = link.symlink_metadata() {
        if stale.is_dir() {
            fs::remove_dir_all(link)?;
        } else {
            fs::remove_file(link)?;
        }
    }
    symlink(target, link)
}

/// Copies the person's file when it changed since the last copy; one they never had leaves ours alone.
fn copy_changed(own: &Path, name: &str, contents: Option<&[u8]>) -> io::Result<()> {
    let mark = own.join(format!(".{name}.from"));
    let hash = contents.map(|contents| format!("{:x}", Sha256::digest(contents)));
    if hash == fs::read_to_string(&mark).ok() {
        return Ok(());
    }
    let (Some(contents), Some(hash)) = (contents, hash) else {
        let _ = fs::remove_file(own.join(name));
        return fs::remove_file(mark);
    };
    for (path, bytes) in [(own.join(name), contents), (mark, hash.as_bytes())] {
        let mut staged = tempfile::NamedTempFile::new_in(own)?;
        staged.write_all(bytes)?;
        staged.persist(path)?;
    }
    Ok(())
}

fn kept_settings(path: &Path) -> Option<Vec<u8>> {
    let mut settings: Map<String, Value> = json_input::from_slice(&fs::read(path).ok()?).ok()?;
    let kept: Map<_, _> = SETTINGS_KEPT
        .iter()
        .filter_map(|key| Some(((*key).to_owned(), settings.get_mut(*key)?.take())))
        .collect();
    let mut text = serde_json::to_vec_pretty(&kept).ok()?;
    text.push(b'\n');
    Some(text)
}

fn default_model(env: &Entries<String>) -> String {
    let read = || {
        let settings = fs::read(agent_dir(env)?.join("settings.json")).ok()?;
        let settings: Value = json_input::from_slice(&settings).ok()?;
        let part = |key: &str| settings[key].as_str().filter(|part| !part.is_empty());
        Some(format!(
            "{}/{}",
            part("defaultProvider")?,
            part("defaultModel")?
        ))
    };
    read().unwrap_or_default()
}

pub struct Refreshed {
    pub catalog: ModelCatalog,
    /// Whether Pi itself gave the list. One it did not give is read again at the next start.
    pub confirmed: bool,
}

/// Pi's models and those of the model servers on this computer, over `saved` when Pi gives none.
/// `cli` is `None` when Pi is not installed.
pub async fn refresh(
    cli: Option<&Path>,
    env: &Entries<String>,
    saved: Option<&ModelCatalog>,
    deadline: Duration,
    cancel: impl Future<Output = ()>,
) -> io::Result<Option<Refreshed>> {
    let work = async {
        let listed = match cli {
            Some(cli) => read(cli, env, deadline).await.ok().flatten(),
            None => None,
        };
        let confirmed = listed.is_some();
        let base = listed.unwrap_or_else(|| Listing {
            default: saved.map_or_else(String::new, |saved| saved.default.clone()),
            options: saved.map_or_else(Vec::new, |saved| saved.options().to_vec()),
        });
        let merged = prefer_host_rows(merge(base, env).await);
        ModelCatalog::from_value(json!({"default": merged.default, "options": merged.options}))
            .map(|catalog| Refreshed { catalog, confirmed })
    };
    tokio::select! {
        biased;
        () = cancel => Err(io::ErrorKind::Interrupted.into()),
        refreshed = work => Ok(refreshed),
    }
}

async fn read(
    cli: &Path,
    env: &Entries<String>,
    deadline: Duration,
) -> io::Result<Option<Listing>> {
    let mut probe = ProbeProcess::spawn(
        Command::new(cli)
            .args(["--mode", "rpc", "--no-session"])
            .env_clear()
            .envs(env.iter())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null()),
    )?;
    let mut input = probe.take_stdin().expect("piped Pi stdin");
    let output = probe.take_stdout().expect("piped Pi stdout");
    let result = tokio::time::timeout(deadline, ask(&mut input, output)).await;
    probe.finish().await?;
    let Some(frame) = result?? else {
        return Ok(None);
    };
    Ok(listing(&frame, default_model(env)))
}

async fn ask(input: &mut ChildStdin, output: ChildStdout) -> io::Result<Option<Value>> {
    // omp splits a frame over 1 MiB only for a client that negotiated protocol 2; Pi ignores the request.
    for frame in [
        json!({"id": "negotiate", "type": "negotiate_protocol", "protocolVersion": 2}),
        json!({"id": "catalog", "type": "get_available_models"}),
    ] {
        input.write_all(format!("{frame}\n").as_bytes()).await?;
    }
    let mut output = BufReader::new(output.take(MAX_REPLY_BYTES));
    let mut pieces = Pieces::default();
    let mut line = Vec::new();
    loop {
        line.clear();
        if output.read_until(b'\n', &mut line).await? == 0 || line.last() != Some(&b'\n') {
            return Ok(None);
        }
        if line.len() > MAX_FRAME_BYTES {
            continue;
        }
        let Ok(frame) = json_input::from_slice::<Value>(&line) else {
            continue;
        };
        let frame = if frame["type"] == "rpc_chunk" {
            pieces.accept(&frame)
        } else {
            Some(frame)
        };
        if let Some(frame) = frame.filter(|frame| frame["command"] == "get_available_models") {
            return Ok(Some(frame));
        }
    }
}

/// One frame omp sends in base64 pieces. Any inconsistency drops the pieces read so far.
#[derive(Default)]
struct Pieces {
    id: String,
    count: u64,
    length: u64,
    next: u64,
    bytes: Vec<u8>,
}

impl Pieces {
    fn accept(&mut self, piece: &Value) -> Option<Value> {
        let mut so_far = std::mem::take(self);
        let id = piece["chunkId"].as_str().filter(|id| !id.is_empty())?;
        let index = piece["index"].as_u64()?;
        let count = piece["count"].as_u64()?;
        let length = piece["byteLength"].as_u64()?;
        if !(2..=(MAX_FRAME_BYTES / MAX_PIECE_BYTES) as u64).contains(&count)
            || length > MAX_FRAME_BYTES as u64
        {
            return None;
        }
        if so_far.id != id {
            so_far = Self {
                id: id.to_owned(),
                count,
                length,
                ..Self::default()
            };
        }
        let data = STANDARD.decode(piece["data"].as_str()?).ok()?;
        if (so_far.count, so_far.length, so_far.next) != (count, length, index)
            || data.is_empty()
            || data.len() > MAX_PIECE_BYTES
            || (so_far.bytes.len() + data.len()) as u64 > length
        {
            return None;
        }
        so_far.bytes.extend(data);
        so_far.next += 1;
        if so_far.next < count {
            *self = so_far;
            return None;
        }
        (so_far.bytes.len() as u64 == length)
            .then(|| json_input::from_slice(&so_far.bytes).ok())
            .flatten()
    }
}

fn listing(frame: &Value, default: String) -> Option<Listing> {
    if frame["type"] != "response" || frame["success"] != true {
        return None;
    }
    let mut options = Vec::new();
    for model in frame["data"]["models"].as_array().into_iter().flatten() {
        let part = |key: &str| model[key].as_str().filter(|part| !part.is_empty());
        let (Some(provider), Some(id)) = (part("provider"), part("id")) else {
            continue;
        };
        let mut option = Map::from_iter([
            ("id".to_owned(), json!(format!("{provider}/{id}"))),
            (
                "label".to_owned(),
                match &model["name"] {
                    Value::Null => json!(id),
                    name => name.clone(),
                },
            ),
            ("custom".to_owned(), json!(true)),
            ("provider".to_owned(), json!(provider)),
        ]);
        let window = &model["contextWindow"];
        if window.as_f64().is_some_and(|size| size > 0.0) {
            option.insert("contextWindow".to_owned(), window.clone());
        }
        options.push(option);
    }
    let default = if default.is_empty() {
        options.first()?["id"].as_str()?.to_owned()
    } else {
        default
    };
    (!options.is_empty()).then_some(Listing { default, options })
}
