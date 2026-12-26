//! A conversation's turn on an engine that isn't Claude: its prompt and cursor, and the driver's events written as the
//! rows and frames a Claude turn leaves.
use super::{
    Began, BeganHook, RunningTurn,
    asks::{Asks, Vote},
    control::ActiveTurns,
    engine_link::Launch,
    reply,
    steer::{SteerRequest, Steering},
};
use crate::workspace::{
    audit,
    claude_turn::{ClaudeResultFailure, Delivery, EngineEnd},
    history::{Completion, TurnUsage},
};
use omb_backend::{
    acp, chat_api,
    codex::{self, Decision, Respond, SteerOutcome},
    engine::{
        claude_invocation::{
            AGENTS_TOKEN_PLACEHOLDER, BotRecord, DATA_TOKEN_PLACEHOLDER, Entries, Host,
            PHONE_TOKEN_PLACEHOLDER, StdioMount, ThreadRecord, model_selection, resume_cursor,
        },
        droid_catalog::usage_data_on,
        prompt::{
            PromptWorkspace, Role, TranscriptLine, TurnInput, build, build_for_claude,
            recovery_text,
        },
    },
    harness_mcp::Kind,
    registry::{confirm_bot_turn_cursor, note_bot_turn_dispatched},
    template_privacy::redact_credentials,
    thread_link::{ThreadLink, last_change_request},
    workspace_lease::WorkspaceLease,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io,
    path::PathBuf,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot, watch};

/// The app-servers this server process keeps between turns.
static WARM: LazyLock<Arc<codex::Warm>> = LazyLock::new(|| {
    Arc::new(codex::Warm::from_env(
        |name| std::env::var(name).ok(),
        codex::box_bytes(),
    ))
});

/// The digest of the provider settings each conversation's kept process was launched under.
static LAUNCHED_UNDER: LazyLock<Mutex<HashMap<String, [u8; 32]>>> = LazyLock::new(Mutex::default);

pub(super) fn held(thread: &str) -> Vec<codex::Held> {
    WARM.held(thread)
}

pub(super) fn settings_unchanged(lease: &WorkspaceLease, thread: &str) -> bool {
    let now = lease
        .open_root()
        .and_then(|root| crate::workspace::provider_settings::read_config(&root));
    let launched = LAUNCHED_UNDER.lock().expect("kept settings lock");
    matches!((now, launched.get(thread)), (Ok(now), Some(then)) if <[u8; 32]>::from(Sha256::digest(&now)) == *then)
}

pub(super) async fn compact(
    instance: &str,
    thread: &str,
    data_dir: &std::path::Path,
    stop: impl std::future::Future<Output = ()>,
) -> Result<(), &'static str> {
    codex::compact(&WARM, (instance, thread), data_dir, stop).await
}

/// Ends what was kept for these conversations, or for all of them.
pub(super) async fn close_kept(threads: Option<&[String]>) {
    let Some(warm) = LazyLock::get(&WARM) else {
        return;
    };
    match threads {
        Some(threads) => warm.close_threads(threads).await,
        None => warm.close_all().await,
    }
}

pub(super) struct Inputs<'a> {
    pub lease: &'a WorkspaceLease,
    pub host: &'a Host,
    pub config: &'a Value,
    pub workspace: &'a PromptWorkspace,
    pub input: &'a TurnInput<'a>,
    pub bot: &'a BotRecord,
    pub thread: &'a ThreadRecord,
    pub instance_id: String,
    pub acp: Option<acp::Engine>,
    pub api: Option<chat_api::Engine>,
    pub transcript: Vec<omb_backend::engine::prompt::TranscriptLine>,
    pub private_folder: &'a str,
    pub pictures: Vec<Value>,
    pub has_current_picture: bool,
    pub mounts: Vec<(&'static str, StdioMount)>,
}

pub(super) struct Built {
    pub turn: Value,
    pub launch: Launch,
    pub instance_id: String,
    pub rewound: bool,
}

/// The turn as the ACP drivers take it: one system text, OpenMausBot's own agents and data servers.
fn acp_turn(mut turn: Value, bot: &str) -> Value {
    let system = ["systemStable", "systemVolatile"]
        .iter()
        .filter_map(|half| turn[*half].as_str())
        .collect::<String>();
    let fields = turn.as_object_mut().expect("turn object");
    for split in [
        "systemStable",
        "systemVolatile",
        "systemRoster",
        "systemStableLayout",
        "mentionTurn",
    ] {
        fields.shift_remove(split);
    }
    fields.insert("system".into(), json!(system));
    fields.insert("botId".into(), json!(bot));
    if let Some(mounts) = fields
        .get_mut("integrations")
        .and_then(Value::as_object_mut)
    {
        mounts.retain(|name, _| matches!(name.as_str(), "agents" | "data"));
    }
    turn
}

/// The turn as the API drivers take it: the ACP shape, with the conversation so far as messages and no session.
fn api_turn(turn: Value, bot: &str, history: &[TranscriptLine], variant: Option<&str>) -> Value {
    let mut turn = acp_turn(turn, bot);
    let fields = turn.as_object_mut().expect("turn object");
    for unused in ["effort", "resumeCursor", "recoveryText"] {
        fields.shift_remove(unused);
    }
    let transcript: Vec<_> = history
        .iter()
        .map(|line| {
            let role = match line.role {
                Role::User => "user",
                Role::Assistant => "assistant",
            };
            json!({"role": role, "text": line.text})
        })
        .collect();
    fields.insert("transcript".into(), Value::Array(transcript));
    if let Some(variant) = variant {
        fields.insert("variant".into(), json!(variant));
    }
    turn
}

pub(super) fn prepare(inputs: Inputs<'_>) -> io::Result<Built> {
    let Inputs {
        lease,
        host,
        config,
        workspace,
        input,
        bot,
        thread,
        instance_id,
        acp,
        api,
        transcript,
        private_folder,
        pictures,
        has_current_picture,
        mounts,
    } = inputs;
    // An API engine is sent the conversation as messages, so none of it is put in the turn's words.
    let prompt = match api {
        Some(_) => build(workspace, input),
        None => build_for_claude(workspace, input, thread, &instance_id, true),
    }
    .map_err(io::Error::other)?;
    let selection = model_selection(bot, thread).map_err(io::Error::other)?;
    let (fresh, external) =
        thread.replay_reasons(&instance_id, input.history.has_prior_user_message());
    let cursor = (prompt.allow_resume && !thread.rewound && !fresh && !external)
        .then(|| resume_cursor(thread, &instance_id))
        .flatten();
    let recovery = cursor.and_then(|_| recovery_text(input, &transcript));
    let cwd = input
        .cwd
        .and_then(|path| path.to_str())
        .unwrap_or(private_folder);
    let layout: Vec<_> = prompt
        .layout
        .iter()
        .map(|(id, length, label)| json!([id, length, label]))
        .collect();
    let model = selection
        .as_ref()
        .map(|selection| selection.model.clone())
        .filter(|model| !model.is_empty());
    let effort = selection
        .as_ref()
        .and_then(|selection| selection.effort.clone())
        .filter(|effort| !effort.is_empty());
    let mut turn = json!({
        "threadId": thread.thread_id, "text": prompt.text, "cwd": cwd, "approvalMode": "ask",
        "system": prompt.stable, "systemStable": prompt.stable, "systemVolatile": prompt.volatile,
        "systemRoster": prompt.roster, "systemStableLayout": layout, "mentionTurn": false,
    });
    for (key, value) in [
        ("model", model),
        ("effort", effort),
        ("resumeCursor", cursor.map(str::to_owned)),
        ("recoveryText", recovery),
    ] {
        if let Some(value) = value {
            turn[key] = json!(value);
        }
    }
    if !pictures.is_empty() {
        turn["images"] = Value::Array(pictures);
    }
    turn["integrations"] = Value::Object(
        mounts
            .into_iter()
            .map(|(name, mount)| {
                let mut env =
                    serde_json::Map::from_iter([("ELECTRON_RUN_AS_NODE".to_owned(), json!("1"))]);
                env.extend(
                    mount
                        .env
                        .iter()
                        .map(|(key, value)| (key.to_owned(), json!(value))),
                );
                (
                    name.to_owned(),
                    json!({"command": mount.command, "args": mount.args, "env": env}),
                )
            })
            .collect(),
    );
    let entry = &config["instances"][instance_id.as_str()];
    let settings = if entry["config"].is_object() {
        entry["config"].to_string()
    } else {
        "{}".to_owned()
    };
    let instance_env: Entries<String> = entry["environment"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned())))
        .collect();
    let version =
        crate::environment::version_for(host.env.get("OMB_APP_VERSION").map(String::as_str));
    let launch = match acp {
        None if api.is_some() => {
            let engine = api.expect("an API engine");
            let chosen = match &thread.model_selection {
                Some(selection) if !selection.is_null() => Some(selection),
                _ => bot.model_selection.as_ref(),
            };
            turn = api_turn(
                turn,
                input.bot_id,
                &input.history.transcript,
                chosen.and_then(|selection| selection["variant"].as_str()),
            );
            Launch::Api {
                engine,
                host: chat_api::Host {
                    instance_id: instance_id.clone(),
                    home: PathBuf::from(&host.home),
                    env: host.env.clone(),
                    instance_env,
                    augmented_path: host.augmented_path.clone(),
                    max_turn_tool_calls: config["maxTurnToolCalls"]
                        .as_u64()
                        .and_then(|calls| usize::try_from(calls).ok()),
                },
                config: chat_api::Config::parse(&settings).map_err(io::Error::other)?,
            }
        }
        Some(engine) => {
            turn = acp_turn(turn, input.bot_id);
            Launch::Acp {
                only_replayed_images: !has_current_picture,
                engine,
                host: acp::Host {
                    instance_id: instance_id.clone(),
                    data_dir: lease.configured_directory().to_owned(),
                    home: PathBuf::from(&host.home),
                    env: host.env.clone(),
                    instance_env,
                    augmented_path: host.augmented_path.clone(),
                    engine_tag: host.engine_tag.clone(),
                    version,
                    usage_data: usage_data_on(config, &host.env),
                    pi_extension: None,
                    // Security: bots always ask before a command runs, so an engine that can't ask is refused.
                    unasked_commands: false,
                },
                config: acp::Config::parse(&settings).map_err(io::Error::other)?,
            }
        }
        None => Launch::Codex {
            host: codex::Host {
                instance_id: instance_id.clone(),
                data_dir: lease.configured_directory().to_owned(),
                home: PathBuf::from(&host.home),
                env: host.env.clone(),
                instance_env,
                augmented_path: host.augmented_path.clone(),
                engine_tag: host.engine_tag.clone(),
                version,
                notice_plan: true,
                team_cloud: false,
                timing: codex::Timing::default(),
            },
            config: codex::Config::parse(&settings).map_err(io::Error::other)?,
        },
    };
    Ok(Built {
        turn,
        launch,
        instance_id,
        rewound: thread.rewound,
    })
}

/// The turn with a capability minted for each of OpenMausBot's servers it mounts; the tokens go in the process environment only.
fn mount_tokens(
    harness: &crate::workspace::HarnessLink,
    began: &Began,
    turn: &Value,
) -> io::Result<String> {
    let mut text = turn.to_string();
    for (placeholder, kind) in [
        (AGENTS_TOKEN_PLACEHOLDER, Kind::Agents),
        (PHONE_TOKEN_PLACEHOLDER, Kind::Phone),
        (DATA_TOKEN_PLACEHOLDER, Kind::Data),
    ] {
        if text.contains(placeholder) {
            let token = harness
                .capabilities
                .mint(&began.bot, &began.thread, &began.generation, kind)
                .map_err(|_| io::Error::other("could not issue an MCP capability"))?;
            text = text.replace(placeholder, &token);
        }
    }
    Ok(text)
}

/// What the turn came to, for the settlement the Claude turn's end shares.
pub(super) struct Finished {
    pub end: io::Result<EngineEnd>,
    pub ran: bool,
    pub link: Option<ThreadLink>,
}

/// Node's `narrateTool`: what the voice says while a tool runs.
fn narrate(title: &str) -> Option<String> {
    let name = title.trim();
    let name = match name.strip_prefix("mcp__") {
        Some(rest) => rest.split_once("__").map_or(name, |(_, tool)| tool).trim(),
        None => name,
    };
    if name.is_empty() {
        return None;
    }
    let lower = name.to_lowercase();
    if lower.starts_with("auto-approved:") || lower.starts_with("error:") {
        return None;
    }
    let verbs: [(&[&str], &str); 15] = [
        (
            &[
                "bash",
                "shell",
                "terminal",
                "run_command",
                "execute",
                "computer_exec",
            ],
            "running a command",
        ),
        (&["read", "read_file", "view"], "reading a file"),
        (&["write", "create_file"], "writing a file"),
        (
            &["edit", "apply_patch", "str_replace", "multiedit"],
            "editing a file",
        ),
        (&["grep", "search", "glob", "find"], "searching"),
        (&["web_search", "websearch"], "searching the web"),
        (&["web_fetch", "webfetch", "fetch"], "reading a page"),
        (&["screenshot"], "looking at the screen"),
        (
            &[
                "click",
                "type_text",
                "press_key",
                "scroll",
                "computer_batch",
            ],
            "using the computer",
        ),
        (&["open_url"], "opening a page"),
        (&["list_bots"], "checking who's around"),
        (&["trigger"], "working on an automation"),
        (&["trigger_info"], "checking automations"),
        (&["delete_trigger"], "deleting an automation"),
        (&["ask_bot"], "asking a teammate"),
    ];
    if let Some((_, phrase)) = verbs
        .iter()
        .find(|(names, _)| names.contains(&lower.as_str()))
    {
        return Some((*phrase).to_owned());
    }
    let short: String = shorten_paths(name).chars().take(40).collect();
    short
        .chars()
        .all(|c| {
            c.is_alphanumeric() && c.is_ascii() || matches!(c, '_' | ' ' | '.' | ':' | '/' | '-')
        })
        .then(|| format!("running {short}"))
}

/// `shortenPaths`: a path with folders before a file name with an extension reads as the file name.
fn shorten_paths(text: &str) -> String {
    let word = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '@' | '-');
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut at = 0;
    while at < chars.len() {
        let mut end = at;
        let mut last_slash = None;
        while end < chars.len() && (word(chars[end]) || chars[end] == '/') {
            if chars[end] == '/' {
                last_slash = Some(end);
            }
            end += 1;
        }
        match last_slash {
            Some(slash) if end > at => {
                let file: String = chars[slash + 1..end].iter().collect();
                let extension = file.rsplit_once('.').map(|(_, extension)| extension);
                if extension.is_some_and(|e| {
                    (1..=6).contains(&e.len())
                        && e.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                }) && chars[at..slash].iter().any(|c| *c != '/')
                {
                    out.push_str(&file);
                } else {
                    out.extend(&chars[at..end]);
                }
                at = end;
            }
            _ if end > at => {
                out.extend(&chars[at..end]);
                at = end;
            }
            _ => {
                out.push(chars[at]);
                at += 1;
            }
        }
    }
    out
}

const PROGRESS_FRAME: Duration = Duration::from_millis(400);

/// Node's `ProgressGate`: a status-line report reads once per change and at most one per frame; a waiting one is dropped
/// when the thread says anything newer.
#[derive(Default)]
struct Gate {
    shown: String,
    sent_at: Option<Instant>,
    pending: Option<Value>,
    timer: bool,
}

/// Node's `progressKey`: two reports that read the same on screen share it.
fn progress_key(event: &Value) -> String {
    let mut parts: Vec<String> = [
        "turnId", "itemId", "activity", "tool", "file", "target", "detail",
    ]
    .iter()
    .map(|key| event[*key].as_str().unwrap_or_default().to_owned())
    .collect();
    let size = event["bytes"]
        .as_f64()
        .filter(|bytes| *bytes >= 1024.0)
        .map(|bytes| {
            if bytes < 1024.0 * 1024.0 {
                format!("{}kb", (bytes / 1024.0).floor())
            } else {
                format!("{}mb", (bytes / (1024.0 * 1024.0) * 10.0).floor() / 10.0)
            }
        });
    parts.push(size.unwrap_or_default());
    let quiet = &event["quiet"];
    parts.push(format!(
        "{}{}",
        quiet["kind"].as_str().unwrap_or_default(),
        quiet["at"]
    ));
    let tail: Vec<_> = event["tail"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    parts.push(tail.join("\n"));
    parts.join("|")
}

fn offer(turn: &Arc<RunningTurn>, provider: &str, gate: &Arc<Mutex<Gate>>, event: Value) {
    let mut held = gate.lock().expect("progress gate");
    if progress_key(&event) == held.shown {
        held.pending = None;
        return;
    }
    let wait = held.sent_at.map_or(Duration::ZERO, |at| {
        (at + PROGRESS_FRAME).saturating_duration_since(Instant::now())
    });
    if wait.is_zero() {
        held.pending = None;
        held.shown = progress_key(&event);
        held.sent_at = Some(Instant::now());
        drop(held);
        turn.runtime(provider, &turn.created_at, event);
        return;
    }
    held.pending = Some(event);
    if held.timer {
        return;
    }
    held.timer = true;
    let (turn, provider, gate) = (turn.clone(), provider.to_owned(), gate.clone());
    tokio::spawn(async move {
        tokio::time::sleep(wait).await;
        let mut held = gate.lock().expect("progress gate");
        held.timer = false;
        if let Some(event) = held.pending.take() {
            held.shown = progress_key(&event);
            held.sent_at = Some(Instant::now());
            drop(held);
            turn.runtime(&provider, &turn.created_at, event);
        }
    });
}

fn supersede(gate: &Arc<Mutex<Gate>>) {
    let mut held = gate.lock().expect("progress gate");
    held.pending = None;
    held.shown.clear();
}

/// The cards of the requests the driver opened, and the way a person's answer reaches it.
struct Cards {
    asks: Arc<Asks>,
    rows: Mutex<HashMap<String, Value>>,
    /// Requests a person's answer is in flight for, with the words they gave.
    answering: Mutex<HashMap<String, Option<String>>>,
    answers: mpsc::UnboundedSender<Answer>,
    over: watch::Receiver<bool>,
}

struct Answer {
    request: String,
    decision: Decision,
    message: Option<String>,
    reply: oneshot::Sender<Respond>,
}

struct Seen {
    gate: Arc<Mutex<Gate>>,
    tails: super::codex_live::Tails,
    usage: Option<TurnUsage>,
    context: (Option<u64>, Option<u64>),
    completed: Option<Value>,
}

pub(super) async fn run(
    turn: &Arc<RunningTurn>,
    prepared: super::prepare::PreparedEngine,
    (harness, began_hooks, brief): (
        &crate::workspace::HarnessLink,
        &Arc<std::sync::Mutex<Vec<BeganHook>>>,
        String,
    ),
    (turns, audit, steering): (
        Arc<ActiveTurns>,
        Arc<audit::Audit>,
        mpsc::Receiver<SteerRequest>,
    ),
    stop: &mut (impl std::future::Future<Output = ()> + Unpin),
) -> Finished {
    let provider_kind = prepared.launch.kind();
    let _ = turn.driver.set(provider_kind);
    let engine_name = prepared.launch.name();
    if matches!(prepared.launch, Launch::Codex { .. }) {
        LAUNCHED_UNDER.lock().expect("kept settings lock").insert(
            turn.target.thread.clone(),
            Sha256::digest(prepared.check.settings()).into(),
        );
    }
    let generation = harness.capabilities.begin_turn(&turn.target.thread);
    let ended = EndTurn(
        harness.capabilities.clone(),
        turn.target.thread.clone(),
        generation.clone(),
    );
    let began = Began {
        bot: turn.target.bot_id.clone(),
        thread: turn.target.thread.clone(),
        generation,
        turn: turn.turn_id.clone(),
        brief,
    };
    let hooks = began_hooks.lock().expect("began hooks").clone();
    for hook in hooks {
        hook(began.clone()).await;
    }
    let env = prepared
        .launch
        .env()
        .iter()
        .map(|(key, value)| (key.to_owned(), value.clone()))
        .collect();
    let mut reply_stream = reply::Stream::new(&env);
    let held: Vec<String> = reply_stream
        .held_credentials()
        .into_iter()
        .map(str::to_owned)
        .collect();
    *turn.credentials.lock().expect("turn credentials lock") = held.clone();

    let (owner, check, lease) = (
        turn.clone(),
        prepared.check.clone(),
        turn.conversations.writable.lease.clone(),
    );
    let checked = tokio::task::spawn_blocking(move || {
        let held = lease.blocking_lock();
        owner.ensure_pending(&held)?;
        check.run(&held)
    })
    .await
    .unwrap_or_else(|cause| Err(io::Error::other(cause)));
    if let Err(cause) = checked {
        drop(ended);
        return Finished {
            end: Err(cause),
            ran: false,
            link: None,
        };
    }
    let started = mount_tokens(harness, &began, &prepared.turn);
    let described = match started {
        Ok(turn) => turn,
        Err(cause) => {
            drop(ended);
            return Finished {
                end: Err(cause),
                ran: false,
                link: None,
            };
        }
    };
    let (tx, mut events) = mpsc::unbounded_channel::<Value>();
    let signed_out_facts = (prepared.check.clone(), prepared.instance_id.clone());
    let sent = tokio::select! {
        biased;
        () = &mut *stop => {
            drop(ended);
            return Finished { end: Ok(EngineEnd::Stopped(None)), ran: false, link: None };
        }
        sent = prepared.launch.start(&described, tx, WARM.clone()) => sent,
    };
    let handle = match sent {
        Ok(handle) => handle,
        // Node's row for an API engine that refused the turn before any request: its words, on an unsent message.
        Err(cause) if chat_api::Engine::from_kind(provider_kind).is_some() => {
            drop(ended);
            let held: Vec<&str> = held.iter().map(String::as_str).collect();
            *turn.reason.lock().expect("turn reason") = Some((
                redact_credentials(&cause.to_string(), &held),
                json!({"unsent": true, "startRefused": true}),
            ));
            return Finished {
                end: Err(cause),
                ran: true,
                link: None,
            };
        }
        Err(cause) => {
            drop(ended);
            return Finished {
                end: Err(cause),
                ran: false,
                link: None,
            };
        }
    };
    let (over_tx, over) = watch::channel(false);
    let (answers, mut answered) = mpsc::unbounded_channel::<Answer>();
    let cards = Arc::new(Cards {
        asks: Arc::new(Asks {
            turn: turn.clone(),
            turns,
            audit,
            provider: prepared.instance_id.clone(),
            held: held.clone(),
            cwd: prepared.turn["cwd"].as_str().map(str::to_owned),
            turn_allowed: Mutex::default(),
        }),
        rows: Mutex::default(),
        answering: Mutex::default(),
        answers,
        over,
    });
    let mut steering = Steering::new(turn.clone(), steering);
    let mut seen = Seen {
        gate: Arc::default(),
        tails: Default::default(),
        usage: None,
        context: (None, None),
        completed: None,
    };
    let mut ran = false;
    let mut link = None;
    let mut interrupt = None;
    let mut recorded = false;
    let mut setup = None;
    let mut failure: Option<io::Error> = None;
    let mut after_delta = None;
    loop {
        let event = tokio::select! {
            biased;
            () = &mut *stop, if interrupt.is_none() => {
                interrupt = Some(tokio::spawn(handle.interrupt()));
                continue;
            }
            Some(answer) = answered.recv() => {
                let reply = handle.respond(&answer.request, answer.decision, answer.message.as_deref());
                tokio::spawn(async move {
                    let _ = answer.reply.send(reply.await);
                });
                continue;
            }
            Some(request) = steering.next(), if interrupt.is_none() => {
                steering
                    .deliver(request, async |prompt| match handle.steer(&prompt).await {
                        SteerOutcome::Steered => Delivery::Sent,
                        SteerOutcome::Refused => Delivery::Refused,
                        SteerOutcome::Indeterminate => Delivery::Indeterminate,
                    })
                    .await;
                continue;
            }
            () = async {
                match seen.tails.next_due() {
                    Some(due) => tokio::time::sleep_until(due.into()).await,
                    None => std::future::pending().await,
                }
            } => {
                for frame in seen.tails.due(&held) {
                    offer(turn, &prepared.instance_id, &seen.gate, frame);
                }
                continue;
            }
            event = async {
                match after_delta.take() {
                    Some(event) => Some(event),
                    None => events.recv().await,
                }
            } => event,
        };
        let Some(mut event) = event else { break };
        after_delta = merge_deltas(&mut event, &mut events).await;
        ran = true;
        if !recorded && let Some(group) = handle.leader() {
            let owner = turn.clone();
            let saved = tokio::task::spawn_blocking(move || {
                let held = owner.conversations.writable.lease.blocking_lock();
                owner.conversations.writable.messages.record_runner(
                    &held,
                    &owner.target.thread,
                    &group,
                )
            })
            .await
            .map_err(io::Error::other)
            .and_then(|saved| saved);
            recorded = true;
            if let Err(cause) = saved {
                failure = Some(cause);
                break;
            }
        }
        let kind = event["type"].as_str().unwrap_or_default().to_owned();
        if kind == "runtime.error" && event["setup"] == true {
            setup = event["message"].as_str().map(str::to_owned);
        }
        if interrupt.is_none()
            && let Some(change) = super::takeover::Change::for_event(&event, setup.as_deref())
        {
            let model = prepared.turn["model"].as_str().unwrap_or_default();
            super::takeover::record(turn, &prepared.instance_id, model, change).await;
        }
        let outcome = observe(
            turn,
            &prepared.instance_id,
            prepared.rewound,
            &mut (&mut reply_stream, &mut seen, &mut link),
            &cards,
            event,
            (&held, interrupt.is_some()),
        )
        .await;
        if let Err(cause) = outcome {
            failure = Some(cause);
            break;
        }
        if kind == "turn.completed" {
            break;
        }
    }
    let pressed = interrupt.is_some();
    if failure.is_some() && interrupt.is_none() {
        interrupt = Some(tokio::spawn(handle.interrupt()));
    }
    if let Some(interrupt) = interrupt {
        let _ = interrupt.await;
    }
    handle.join().await;
    let _ = over_tx.send(true);
    drop(ended);
    // Codex names a stopped turn after the last error it reported; the person's Stop still ends it quietly.
    let stopped = pressed || interrupt_requested(&seen);
    if failure.is_none() && !stopped {
        settle_signed_out(
            turn,
            &signed_out_facts,
            engine_name,
            seen.completed.as_ref(),
        )
        .await;
    }
    let end = match (failure, seen.completed.take()) {
        (Some(cause), _) => Err(cause),
        (None, Some(done)) => {
            let completion = Completion {
                usage: seen.usage.take(),
                cost: done["cost"].as_f64(),
                context_tokens: seen.context.0,
                context_window: seen.context.1,
                previewed: true,
            };
            if done["ok"] == true {
                Ok(EngineEnd::Completed(completion))
            } else if stopped {
                if let Some(reason) = done["stopReason"].as_str() {
                    let mut held = turn.reason.lock().expect("turn reason");
                    let (_, facts) = held.get_or_insert_with(|| (String::new(), json!({})));
                    facts["stopReason"] = json!(reason);
                }
                let cost = completion.cost;
                *turn.interrupted.lock().expect("interrupted") = Some(completion);
                Ok(EngineEnd::Stopped(cost))
            } else {
                Err(io::Error::other(ClaudeResultFailure {
                    completion,
                    stop_reason: done["stopReason"].as_str().map(str::to_owned),
                }))
            }
        }
        (None, None) => Err(io::Error::other(format!(
            "{engine_name} ended without a result"
        ))),
    };
    Finished { end, ran, link }
}

/// A turn the engine refused for want of a sign-in: Node marks its request unsent and, once a stretch, says so in the conversation.
async fn settle_signed_out(
    turn: &Arc<RunningTurn>,
    (check, instance): &(super::prepare::Check, String),
    engine_name: &'static str,
    done: Option<&Value>,
) {
    let Some(done) = done.filter(|done| done["ok"] != true) else {
        return;
    };
    let signed_out = turn
        .reason
        .lock()
        .expect("turn reason")
        .as_ref()
        .is_some_and(|(said, _)| {
            super::codex_notice::signed_out_stop(done["stopReason"].as_str(), said)
        });
    if !signed_out {
        return;
    }
    let (owner, check, instance) = (turn.clone(), check.clone(), instance.clone());
    let unsent = done["unsent"] == true;
    let told = tokio::task::spawn_blocking(move || {
        let held = owner.conversations.writable.lease.blocking_lock();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |at| u64::try_from(at.as_millis()).unwrap_or(0));
        super::codex_notice::signed_out(
            &held,
            check.roster(),
            &check.config(),
            (&owner.target.bot_id, &instance, engine_name),
            now,
        )
    })
    .await
    .map_err(io::Error::other)
    .and_then(|told| told);
    let notice = told.unwrap_or_else(|cause| {
        eprintln!("engine sign-out notice: {cause}");
        None
    });
    if let Some((_, facts)) = turn.reason.lock().expect("turn reason").as_mut()
        && let Some(facts) = facts.as_object_mut()
    {
        if unsent {
            facts.insert("unsent".into(), json!(true));
        }
        if let Some(notice) = notice {
            facts.insert(
                "notice".into(),
                json!({"name": format!("notice: {notice}"), "ok": true, "setup": true}),
            );
        }
    }
}

/// Node's event bus hands on a reply's text in pieces at least this long in time.
const DELTA_MERGE: Duration = Duration::from_millis(50);

/// Adds the deltas of the same stream that arrive in time to `first`; returns the event that ended them.
async fn merge_deltas(
    first: &mut Value,
    events: &mut mpsc::UnboundedReceiver<Value>,
) -> Option<Value> {
    if first["type"] != "content.delta" {
        return None;
    }
    let until = tokio::time::Instant::now() + DELTA_MERGE;
    let stream = ["type", "turnId", "itemId", "streamKind", "synthetic"];
    while let Ok(Some(next)) = tokio::time::timeout_at(until, events.recv()).await {
        if stream.iter().any(|key| next[*key] != first[*key]) {
            return Some(next);
        }
        let (Some(text), Some(more)) = (first["delta"].as_str(), next["delta"].as_str()) else {
            return Some(next);
        };
        first["delta"] = json!(format!("{text}{more}"));
    }
    None
}

fn interrupt_requested(seen: &Seen) -> bool {
    seen.completed
        .as_ref()
        .is_some_and(|done| done["stopReason"] == "interrupted")
}

/// Ends the turn's capabilities when the turn is over, as dropping a Claude launch does.
struct EndTurn(Arc<omb_backend::harness_mcp::Capabilities>, String, String);

impl Drop for EndTurn {
    fn drop(&mut self) {
        self.0.end_turn(&self.1, &self.2);
    }
}

async fn observe(
    turn: &Arc<RunningTurn>,
    provider: &str,
    rewound: bool,
    (stream, seen, link): &mut (&mut reply::Stream, &mut Seen, &mut Option<ThreadLink>),
    cards: &Arc<Cards>,
    event: Value,
    (held, stopped): (&[String], bool),
) -> io::Result<()> {
    let kind = event["type"].as_str().unwrap_or_default().to_owned();
    let kind = kind.as_str();
    if matches!(
        kind,
        "turn.started"
            | "content.delta"
            | "item.started"
            | "item.completed"
            | "request.opened"
            | "turn.completed"
    ) {
        supersede(&seen.gate);
    }
    let scope = format!("{}:", turn.turn_id);
    let mut event = event;
    let text_item = (kind == "content.delta" && event["streamKind"] == "assistant_text")
        || (kind == "item.completed" && event["itemType"] == "assistant_text");
    if text_item
        && let Some(item) = event["itemId"]
            .as_str()
            .filter(|item| !item.starts_with(&scope))
    {
        event["itemId"] = json!(format!("{scope}{item}"));
    }
    match kind {
        "turn.progress" => {
            let event = seen.tails.progress(event);
            offer(turn, provider, &seen.gate, event);
        }
        // Never published as it is: a command's output leaves only as the masked tail of its step.
        "item.output" => {
            let item = event["itemId"].as_str().unwrap_or_default();
            seen.tails.output(
                item,
                event["text"].as_str().unwrap_or_default(),
                event["whole"] == true,
            );
        }
        "context.compacted" => {
            turn.runtime(provider, &turn.created_at, event);
            activity_compaction(turn).await?;
        }
        "request.opened" => request_opened(cards, event).await?,
        "request.resolved" => {
            let id = event["requestId"].as_str().unwrap_or_default().to_owned();
            let row = cards.rows.lock().expect("cards").get(&id).cloned();
            turn.runtime(provider, &turn.created_at, event.clone());
            if let Some(row) = row {
                let person = cards.answering.lock().expect("cards").remove(&id);
                let row = cards.asks.codex_resolved(row, &event, person).await?;
                cards.rows.lock().expect("cards").insert(id, row);
            }
        }
        "turn.retrying" => {
            let name = format!(
                "retrying — attempt {}/{RETRY_MAX_ATTEMPTS} in {}s — {}",
                event["attempt"].as_u64().unwrap_or(0) + 1,
                (event["delayMs"].as_f64().unwrap_or(0.0) / 1000.0).round(),
                event["reason"].as_str().unwrap_or_default(),
            );
            turn.runtime(provider, &turn.created_at, event);
            activity_row(turn, json!({"name": name, "ok": true}), false).await?;
        }
        "runtime.notice" => {
            let message = event["message"].as_str().unwrap_or_default();
            let kept: String = message.chars().take(400).collect();
            let mut tool = json!({"name": format!("notice: {kept}"), "ok": true});
            if let Some(key) = event["text"]["key"].as_str() {
                tool["nameCode"] = json!(key);
                if event["text"]["params"].is_object() {
                    tool["nameParams"] = event["text"]["params"].clone();
                }
            }
            turn.runtime(provider, &turn.created_at, event);
            activity_row(turn, tool, false).await?;
        }
        "runtime.error" => {
            if let Some(message) = event["message"].as_str() {
                let safe = redact_credentials(
                    message,
                    &held.iter().map(String::as_str).collect::<Vec<_>>(),
                );
                let facts: serde_json::Map<String, Value> = ["setup", "terminal", "limitResetsAt"]
                    .iter()
                    .filter(|key| !event[**key].is_null())
                    .map(|key| ((*key).to_owned(), event[*key].clone()))
                    .collect();
                turn.runtime(provider, &turn.created_at, event);
                if stopped {
                    return Ok(());
                }
                let tool =
                    crate::workspace::history::failure_tool(&safe, &Value::Object(facts.clone()));
                let mut facts = facts;
                facts.insert("written".into(), json!(true));
                *turn.reason.lock().expect("turn reason") = Some((safe, Value::Object(facts)));
                activity_row(turn, tool, false).await?;
            } else {
                turn.runtime(provider, &turn.created_at, event);
            }
        }
        "session.started" => {
            if let Some(session) = event["sessionId"].as_str() {
                let owner = turn.clone();
                let (provider, session) = (provider.to_owned(), session.to_owned());
                tokio::task::spawn_blocking(move || {
                    let held = owner.conversations.writable.lease.blocking_lock();
                    confirm_bot_turn_cursor(
                        &held,
                        &owner.target.bot_id,
                        &owner.target.thread,
                        &provider,
                        &session,
                        rewound,
                    )
                })
                .await
                .map_err(io::Error::other)??;
            } else if turn
                .driver
                .get()
                .is_some_and(|kind| chat_api::Engine::from_kind(kind).is_some())
            {
                // An API engine has no session to name, yet the conversation is now its engine's.
                let owner = turn.clone();
                let provider = provider.to_owned();
                tokio::task::spawn_blocking(move || {
                    let held = owner.conversations.writable.lease.blocking_lock();
                    note_bot_turn_dispatched(
                        &held,
                        &owner.target.bot_id,
                        &owner.target.thread,
                        &provider,
                        rewound,
                    )
                })
                .await
                .map_err(io::Error::other)??;
            }
            turn.runtime(provider, &turn.created_at, event);
        }
        "item.started" if event["itemType"] == "tool" => {
            tool_started(turn, seen, provider, event).await?;
        }
        "item.completed" if event["itemType"] == "tool" => {
            seen.tails
                .completed(event["itemId"].as_str().unwrap_or_default());
            tool_completed(turn, provider, event, held).await?;
        }
        "content.delta" if event["streamKind"] == "assistant_text" => {
            let delta = stream.delta(event["delta"].as_str().unwrap_or_default().to_owned());
            if !delta.is_empty() {
                let mut event = event;
                event["delta"] = json!(delta);
                turn.runtime(provider, &turn.created_at, event);
            }
        }
        "item.completed" if event["itemType"] == "assistant_text" => {
            stream.finish_item();
            let credentials: Vec<_> = stream.held_credentials();
            let text = reply::finished(event["text"].as_str().unwrap_or_default(), &credentials);
            if let Some(found) = last_change_request(&text) {
                **link = ThreadLink::parse(found);
            }
            let item = event["itemId"].as_str().unwrap_or_default().to_owned();
            let (owner, provider) = (turn.clone(), provider.to_owned());
            tokio::task::spawn_blocking(move || owner.commit_reply(&provider, &text, &item))
                .await
                .map_err(io::Error::other)??;
        }
        "thread.token-usage.updated" => {
            seen.context = (
                event["contextTokens"].as_u64(),
                event["contextWindow"].as_u64(),
            );
            turn.runtime(provider, &turn.created_at, event);
        }
        "turn.completed" => {
            if event["ok"] == true {
                *turn.reason.lock().expect("turn reason") = None;
            }
            if let Some(usage) = event.get("usage").filter(|usage| usage.is_object()) {
                seen.usage = Some(TurnUsage {
                    input: usage["input"].as_u64().unwrap_or(0),
                    output: usage["output"].as_u64().unwrap_or(0),
                    cached_input: usage["cachedInput"].as_u64(),
                });
            }
            seen.completed = Some(event);
        }
        _ => turn.runtime(provider, &turn.created_at, event),
    }
    Ok(())
}

/// Node's `redactBotAuthored` over a tool row: its name, summary and their params.
fn bot_authored(mut tool: Value, held: &[String]) -> Value {
    let held: Vec<&str> = held.iter().map(String::as_str).collect();
    for key in ["name", "summary"] {
        if let Some(text) = tool[key].as_str() {
            tool[key] = json!(redact_credentials(text, &held));
        }
    }
    for key in ["nameParams", "summaryParams"] {
        if let Some(params) = tool.get_mut(key).and_then(Value::as_object_mut) {
            for value in params.values_mut() {
                if let Some(text) = value.as_str() {
                    *value = json!(redact_credentials(text, &held));
                }
            }
        }
    }
    tool
}

async fn request_opened(cards: &Arc<Cards>, event: Value) -> io::Result<()> {
    let id = event["requestId"].as_str().unwrap_or_default().to_owned();
    let Some(ask) = cards.asks.codex_open(&event).await? else {
        if !cards.rows.lock().expect("cards").contains_key(&id) {
            let (reply, _) = oneshot::channel();
            let _ = cards.answers.send(Answer {
                request: id,
                decision: Decision::Deny,
                message: None,
                reply,
            });
        }
        return Ok(());
    };
    cards
        .rows
        .lock()
        .expect("cards")
        .insert(id.clone(), ask.row);
    let cards = cards.clone();
    tokio::spawn(async move {
        let mut over = cards.over.clone();
        let vote = tokio::select! {
            vote = ask.votes => vote.ok(),
            _ = over.wait_for(|over| *over) => None,
        };
        if let Some(vote) = vote {
            person_answered(&cards, id, vote).await;
        }
    });
    Ok(())
}

async fn person_answered(cards: &Cards, id: String, vote: Vote) {
    let decision = if vote.words {
        Decision::Answer
    } else if vote.allow {
        Decision::Allow
    } else {
        Decision::Deny
    };
    let words = vote.words.then(|| vote.message.clone());
    cards
        .answering
        .lock()
        .expect("cards")
        .insert(id.clone(), words.clone().flatten());
    let (reply, outcome) = oneshot::channel();
    let sent = cards
        .answers
        .send(Answer {
            request: id.clone(),
            decision,
            message: vote.message.clone(),
            reply,
        })
        .is_ok();
    let outcome = if sent {
        outcome.await.unwrap_or(Respond::Unavailable)
    } else {
        Respond::Unavailable
    };
    let delivered = outcome != Respond::Unavailable;
    let mut saved = true;
    if delivered {
        let row = cards.rows.lock().expect("cards").get(&id).cloned();
        if let (Some(row), true) = (row, vote.allow && vote.remember) {
            saved = cards.asks.codex_remember(&row).await.is_ok();
        }
    } else {
        cards.answering.lock().expect("cards").remove(&id);
        let row = cards.rows.lock().expect("cards").get(&id).cloned();
        if let Some(row) = row
            && let Ok(row) = cards.asks.codex_unavailable(row).await
        {
            cards.rows.lock().expect("cards").insert(id, row);
        }
    }
    let _ = vote.delivered.send(delivered && saved);
}

const RETRY_MAX_ATTEMPTS: u64 = 3;

/// `turn_id`: a retry line is not tied to its turn, as Node leaves it.
async fn activity_row(turn: &Arc<RunningTurn>, tool: Value, tied: bool) -> io::Result<()> {
    let tool = bot_authored(
        tool,
        &turn.credentials.lock().expect("turn credentials lock"),
    );
    let turn_id = if tied {
        json!(turn.turn_id)
    } else {
        Value::Null
    };
    append(
        turn,
        json!({"kind": "activity", "tool": tool, "turnId": turn_id}),
    )
    .await
}

async fn append(turn: &Arc<RunningTurn>, body: Value) -> io::Result<()> {
    let owner = turn.clone();
    tokio::task::spawn_blocking(move || {
        let held = owner.conversations.writable.lease.blocking_lock();
        let row = owner.conversations.writable.messages.append_turn_row(
            &held,
            &owner.target,
            &owner.turn_id,
            &owner.request_id,
            body,
        )?;
        let mut state = owner
            .conversations
            .app
            .workspace
            .state
            .lock()
            .expect("workspace lock");
        owner.message(&mut state, "message", &row, &row);
        Ok(())
    })
    .await
    .map_err(io::Error::other)?
}

/// Node's row for a session the engine compacted by itself.
async fn activity_compaction(turn: &Arc<RunningTurn>) -> io::Result<()> {
    append(
        turn,
        json!({"kind": "compaction", "engineCompaction": true, "turnId": Value::Null}),
    )
    .await
}

async fn tool_started(
    turn: &Arc<RunningTurn>,
    seen: &mut Seen,
    provider: &str,
    event: Value,
) -> io::Result<()> {
    let mut event = event;
    let name = event["title"].as_str().unwrap_or("tool").to_owned();
    let step =
        super::live_step::tool_step(&name, event["summary"].as_str(), event["input"].as_str());
    if let Some(step) = &step {
        event["step"] = step.clone();
    }
    let mut tool = serde_json::Map::new();
    tool.insert("name".into(), json!(name));
    if let Some(spoken) = narrate(&name) {
        tool.insert("spoken".into(), json!(spoken));
    }
    if let Some(step) = &step {
        tool.insert("step".into(), step.clone());
    }
    if let Some(summary) = event["summary"].as_str() {
        tool.insert("summary".into(), json!(summary));
    }
    if let Some(input) = event["input"].as_str() {
        tool.insert("input".into(), json!(input));
    }
    let item = event["itemId"]
        .as_str()
        .or_else(|| event["eventId"].as_str())
        .unwrap_or_default();
    tool.insert("itemId".into(), json!(item));
    let tool = Value::Object(tool);
    let progress = event["itemId"].clone();
    if let (Some(item), Some(step)) = (progress.as_str(), &step) {
        seen.tails.started(item, step);
    }
    turn.runtime(provider, &turn.created_at, event);
    activity_row(turn, tool, true).await?;
    if let Some(step) = step {
        let mut shown = json!({"type": "turn.progress", "itemId": progress});
        for key in ["activity", "target", "detail"] {
            if !step[key].is_null() {
                shown[key] = step[key].clone();
            }
        }
        offer(turn, provider, &seen.gate, shown);
    }
    Ok(())
}

async fn tool_completed(
    turn: &Arc<RunningTurn>,
    provider: &str,
    event: Value,
    held: &[String],
) -> io::Result<()> {
    let item = event["itemId"].as_str().unwrap_or_default().to_owned();
    let ok = event["ok"] != false;
    let output = event["output"].as_str().map(|output| {
        redact_credentials(output, &held.iter().map(String::as_str).collect::<Vec<_>>())
    });
    turn.runtime(provider, &turn.created_at, event);
    let owner = turn.clone();
    tokio::task::spawn_blocking(move || {
        let held = owner.conversations.writable.lease.blocking_lock();
        let row = owner.conversations.writable.messages.complete_tool(
            &held,
            (&owner.target.thread, &owner.turn_id, &owner.request_id),
            &item,
            (ok, output.as_deref()),
        )?;
        if let Some(row) = row {
            let mut state = owner
                .conversations
                .app
                .workspace
                .state
                .lock()
                .expect("workspace lock");
            owner.message(&mut state, "message.patch", &row, &row);
        }
        Ok::<_, io::Error>(())
    })
    .await
    .map_err(io::Error::other)?
}

#[cfg(test)]
mod merge_tests {
    use super::*;

    #[tokio::test]
    async fn deltas_of_one_stream_merge_until_anything_else_arrives() {
        let delta = |item: &str, text: &str| json!({"type": "content.delta", "streamKind": "assistant_text", "itemId": item, "delta": text});
        let (tx, mut events) = mpsc::unbounded_channel();
        let mut first = delta("a", "he");
        tx.send(delta("a", "ron")).unwrap();
        tx.send(delta("b", "x")).unwrap();
        let ended = merge_deltas(&mut first, &mut events).await;
        assert_eq!(first["delta"], "heron");
        assert_eq!(ended, Some(delta("b", "x")));
    }
}

#[cfg(test)]
mod acp_tests {
    use super::*;

    fn turn() -> Value {
        json!({
            "threadId": "t", "text": "hi", "approvalMode": "ask", "system": "S", "systemStable": "S",
            "systemVolatile": "V", "systemRoster": "R", "systemStableLayout": [["a", 1, "A"]], "mentionTurn": false,
            "integrations": {
                "agents": { "command": "x", "args": [], "env": {} },
                "phone": { "command": "x", "args": [], "env": {} },
            },
        })
    }

    #[test]
    fn the_acp_drivers_take_the_turn_they_are_handed() {
        let shaped = acp_turn(turn(), "b");
        assert!(shaped["integrations"].get("phone").is_none());
        let parsed = acp::Turn::parse(&shaped.to_string()).unwrap();
        assert_eq!(parsed.system.as_deref(), Some("SV"));
        assert_eq!(parsed.bot_id.as_deref(), Some("b"));
        assert_eq!(parsed.mcp.len(), 1);
    }

    #[test]
    fn the_api_drivers_take_the_turn_they_are_handed_at_ask_only() {
        let mut full = turn();
        for key in ["effort", "resumeCursor", "recoveryText", "cwd", "model"] {
            full[key] = json!("x");
        }
        let history = [TranscriptLine {
            role: Role::User,
            text: "earlier".into(),
        }];
        let shaped = api_turn(full, "b", &history, None);
        assert_eq!(shaped["approvalMode"], "ask");
        assert_eq!(
            shaped["transcript"],
            json!([{"role": "user", "text": "earlier"}])
        );
        assert!(shaped["integrations"].get("phone").is_none());
        chat_api::Turn::parse(&shaped.to_string()).unwrap();
    }
}
