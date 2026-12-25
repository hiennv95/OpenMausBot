//! A Codex instance's part of a turn: the prompt and cursor its driver is handed, and the app-servers kept between turns.
use super::engine_turn::{Built, EngineHost, Inputs, instance_env, integrations, settings_of};
use omb_backend::{
    codex,
    engine::{
        claude_invocation::{model_selection, resume_cursor},
        prompt::{build_for_claude, recovery_text},
    },
    workspace_lease::WorkspaceLease,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io,
    path::PathBuf,
    sync::{Arc, LazyLock, Mutex},
};

/// The app-servers this server process keeps between turns.
static WARM: LazyLock<Arc<codex::Warm>> = LazyLock::new(|| {
    Arc::new(codex::Warm::from_env(
        |name| std::env::var(name).ok(),
        codex::box_bytes(),
    ))
});

/// The digest of the provider settings each conversation's kept process was launched under.
static LAUNCHED_UNDER: LazyLock<Mutex<HashMap<String, [u8; 32]>>> = LazyLock::new(Mutex::default);

pub(super) fn launched_under(thread: &str, settings: &[u8]) {
    let mut launched = LAUNCHED_UNDER.lock().expect("kept settings lock");
    launched.insert(thread.to_owned(), Sha256::digest(settings).into());
}

/// A driver that keeps its app-server for the conversation's next turn.
pub(super) fn driver(host: codex::Host, config: codex::Config) -> codex::Driver {
    codex::Driver::new(host, config).keeping(WARM.clone())
}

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
        transcript,
        private_folder,
        pictures,
        mounts,
    } = inputs;
    let prompt =
        build_for_claude(workspace, input, thread, &instance_id, true).map_err(io::Error::other)?;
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
    turn["integrations"] = integrations(mounts);
    let entry = &config["instances"][instance_id.as_str()];
    let settings = settings_of(entry);
    let instance_env = instance_env(entry);
    let version =
        crate::environment::version_for(host.env.get("OMB_APP_VERSION").map(String::as_str));
    Ok(Built {
        turn,
        engine: EngineHost::Codex {
            host: Box::new(codex::Host {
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
            }),
            config: codex::Config::parse(&settings).map_err(io::Error::other)?,
        },
        instance_id,
        rewound: thread.rewound,
    })
}
