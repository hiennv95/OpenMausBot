use super::settings_credentials::{owner_credential_fields, setting};
use crate::engine::EFFORT_LEVELS;
use crate::js_data::{is_whitespace, number, trim};
use serde_json::{Map, Value, json};

mod browser_profiles;
mod compat_headers;
mod helpers;
mod image;
#[cfg(any(target_os = "linux", test))]
mod linux_threads;
mod live;
mod media;
mod tts;
mod video;
mod vps;

pub fn stored_avatar_url(url: &str) -> bool {
    let Some((name, extension)) = url
        .strip_prefix("/api/attachments/")
        .and_then(|file| file.rsplit_once('.'))
    else {
        return false;
    };
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        && matches!(extension, "png" | "jpg" | "gif" | "webp")
}

fn profile(config: &Value) -> Value {
    let mut result = json!({
        "name": config["name"].as_str().unwrap_or_default(),
        "email": config["email"].as_str().unwrap_or_default(),
        "aboutMe": config["aboutMe"].as_str()
            .filter(|text| text.chars().take(24_001).count() <= 24_000)
            .unwrap_or_default(),
    });
    if let Some(avatar) = config["avatarUrl"]
        .as_str()
        .filter(|url| stored_avatar_url(url))
    {
        result["avatarUrl"] = json!(avatar);
    }
    result
}

fn sign_in_list(stored: &Value, from_env: Option<String>, limit: usize) -> Vec<String> {
    if let Some(value) = from_env {
        let named: Vec<_> = value
            .split(|c| c == ',' || is_whitespace(c))
            .filter(|entry| !entry.is_empty())
            .map(str::to_lowercase)
            .collect();
        if !named.is_empty() {
            return named;
        }
    }
    stored
        .as_array()
        .filter(|entries| entries.len() <= limit)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|entry| entry.chars().take(321).count() <= 320)
        .map(str::to_owned)
        .collect()
}

fn bounded_text(value: &Value, max: usize) -> Option<&str> {
    let text = trim(value.as_str()?);
    (text.chars().take(max + 1).count() <= max).then_some(text)
}

fn bounded_int(value: &Value, min: u32, max: u32) -> Option<u32> {
    let value = bounded_number(value, min, max)?;
    (value.fract() == 0.0).then_some(value as u32)
}

fn bounded_number(value: &Value, min: u32, max: u32) -> Option<f64> {
    let value = value.as_f64()?;
    (f64::from(min)..=f64::from(max))
        .contains(&value)
        .then_some(value)
}

fn billing(config: &Value) -> Value {
    let currency = config["currency"]
        .as_str()
        .filter(|code| code.len() == 3 && code.bytes().all(|byte| byte.is_ascii_uppercase()))
        .unwrap_or("USD");
    let prices: Map<String, Value> = config["prices"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(id, _)| {
            !id.is_empty() && id.chars().take(161).count() <= 160 && *id != "__proto__"
        })
        .filter_map(|(id, price)| {
            let input = &price["inputPerMillion"];
            let output = &price["outputPerMillion"];
            bounded_number(input, 0, 1_000_000)?;
            bounded_number(output, 0, 1_000_000)?;
            let mut row = json!({ "inputPerMillion": input, "outputPerMillion": output });
            if bounded_number(&price["cachedInputPerMillion"], 0, 1_000_000).is_some() {
                row["cachedInputPerMillion"] = price["cachedInputPerMillion"].clone();
            }
            Some((id.clone(), row))
        })
        .collect();
    json!({ "currency": currency, "prices": prices })
}

/// The key `imageProviderKey` finds for an image provider; `None` when none is saved.
pub fn image_provider_key(
    config: &Value,
    env: &impl Fn(&str) -> Option<String>,
    provider: &str,
) -> Option<String> {
    image::provider_key(config, env, provider)
}

/// `connectionKey`: the key saved for a media connection (openai, gemini, openrouter, xai, modelgo).
pub fn media_connection_key(
    config: &Value,
    env: &impl Fn(&str) -> Option<String>,
    provider: &str,
) -> Option<String> {
    media::Connections::read(config, env)
        .key(provider)
        .map(str::to_owned)
}

/// `customImageUrl`: the normalised Custom address, or an empty string.
pub fn custom_image_url(config: &Value) -> String {
    image::custom_url(config)
}

/// Whether any media connection (OpenAI, Gemini, OpenRouter, xAI, ModelGo) has a key.
pub fn any_media_key(config: &Value, env: &impl Fn(&str) -> Option<String>) -> bool {
    media::any_connected(config, env)
}

/// The provider `videoProvider` picks, and whether its key is connected.
pub fn video_provider(
    config: &Value,
    env: &impl Fn(&str) -> Option<String>,
    chosen: Option<&str>,
) -> (String, bool) {
    let view = video::status(config, env);
    let provider = chosen
        .map(str::to_owned)
        .unwrap_or_else(|| view["provider"].as_str().unwrap_or("openrouter").to_owned());
    let ready = view["connections"][provider.as_str()] == true;
    (provider, ready)
}

/// Effective decision and admin activity retention, with the operator override applied first.
pub fn decision_retention_days(
    override_days: Option<&str>,
    stored_days: impl FnOnce() -> Option<f64>,
) -> u32 {
    let valid = |days: &f64| (1.0..=3650.0).contains(days) && days.fract() == 0.0;
    override_days
        .map(number)
        .filter(valid)
        .or_else(|| stored_days().filter(valid))
        .map(|days| days as u32)
        .unwrap_or(180)
}

fn onboarding(config: &Value) -> Value {
    let hints: Vec<_> = config["hintsSeen"]
        .as_array()
        .filter(|hints| hints.len() <= 100)
        .into_iter()
        .flatten()
        .filter_map(|hint| bounded_text(hint, 60).filter(|text| !text.is_empty()))
        .collect();
    let mut result = json!({
        "completedAt": bounded_text(&config["completedAt"], 40).unwrap_or_default(),
        "version": bounded_int(&config["version"], 0, 1_000).unwrap_or_default(),
        "reelSeen": config["reelSeen"] == true,
        "hintsSeen": hints,
    });
    if let Some(first) = bounded_text(&config["firstTurnAt"], 40).filter(|text| !text.is_empty()) {
        result["firstTurnAt"] = json!(first);
    }
    result
}

fn recovery_backup(config: &Value) -> Option<Value> {
    let required = |key: &str, max: usize| {
        let text = trim(config.get(key)?.as_str()?);
        (!text.is_empty() && text.chars().take(max + 1).count() <= max).then_some(text)
    };
    let mut backup = json!({
        "instanceId": required("instanceId", 200)?,
        "model": required("model", 500)?,
    });
    let effort = config["effort"]
        .as_str()
        .filter(|effort| EFFORT_LEVELS.contains(effort));
    let variant = config["variant"].as_str().filter(|id| {
        !id.is_empty()
            && trim(id) == *id
            && id.encode_utf16().take(257).count() <= 256
            && !id.chars().any(char::is_control)
    });
    match (effort, variant) {
        (Some(_), Some(_)) => return None,
        (Some(effort), None) => backup["effort"] = json!(effort),
        (None, Some(variant)) => backup["variant"] = json!(variant),
        (None, None) => {}
    }
    Some(backup)
}

fn automatic_recovery(config: &Value) -> Value {
    let invalid = || json!({ "enabled": false });
    let Some(enabled) = config["enabled"].as_bool() else {
        return invalid();
    };
    recovery_backup(&config["backup"])
        .map(|backup| json!({ "enabled": enabled, "backup": backup }))
        .unwrap_or_else(invalid)
}

fn privacy_status(config: &Value, env: &impl Fn(&str) -> Option<String>) -> Value {
    let setting = |name| env(name).map(|value| trim(&value).to_ascii_lowercase());
    let is_off = |value: &str| matches!(value, "0" | "false" | "off" | "no");
    let grid_forced = matches!(
        setting("OMB_OFF_THE_GRID").as_deref(),
        Some("1" | "true" | "on" | "yes")
    );
    let mut status = json!({
        "offTheGrid": grid_forced || config["offTheGrid"] == true,
        "usageDataChoice": config["usageData"] != false,
        "dailyCheckinChoice": config["dailyCheckin"] != false,
        "usageData": false,
        "dailyCheckin": false,
    });
    if grid_forced {
        status["offTheGridForcedBy"] = json!("OMB_OFF_THE_GRID");
    }
    if setting("OMB_TELEMETRY").as_deref().is_some_and(is_off) {
        status["usageDataForcedBy"] = json!("OMB_TELEMETRY");
    } else if setting("DO_NOT_TRACK")
        .as_deref()
        .is_some_and(|value| !value.is_empty() && !is_off(value))
    {
        status["usageDataForcedBy"] = json!("DO_NOT_TRACK");
    }
    if setting("OMB_DAILY_CHECKIN").as_deref().is_some_and(is_off) {
        status["dailyCheckinForcedBy"] = json!("OMB_DAILY_CHECKIN");
    }
    status
}

/// Node's `connectionMode` without the managed broker, which this backend does not reach.
fn composio(status: &mut Value, saved: &Value, key: &str) {
    let personal = &saved["personal"];
    let text = |field: &str| personal[field].as_str().filter(|text| !text.is_empty());
    let chosen = text("orgId").is_some() && text("projectId").is_some();
    let is_personal = trim(key).starts_with("uak_");
    if is_personal {
        let name = text("orgName").map(trim).filter(|name| !name.is_empty());
        status["personal"] = json!({ "orgName": name.or(text("orgId")).unwrap_or_default() });
        if !chosen {
            status["personal"]["choose"] = json!(true);
        }
    }
    let connected = status["configured"] == true && (!is_personal || chosen);
    status["configured"] = json!(connected);
    status["mode"] = json!(if connected {
        "self-hosted"
    } else {
        "unavailable"
    });
}

fn thread_titles(config: &Value) -> Value {
    let model = &config["model"];
    let selected = bounded_text(&model["instanceId"], 200)
        .zip(bounded_text(&model["model"], 500))
        .filter(|(instance, model)| !instance.is_empty() && !model.is_empty())
        .map(|(instance, model)| json!({ "instanceId": instance, "model": model }));
    json!({
        "model": selected,
        "followUp": config["followUp"] == true,
        // Engines that can write a title: this backend asks none.
        "instances": [],
    })
}

pub fn safety_floor_enabled(config: &Value, setting: Option<&str>) -> bool {
    !cfg!(windows)
        && (setting.is_some_and(|value| trim(value) == "1")
            || config["safetyFloor"]["enabled"] == true)
}

/// How many threads one bot may run at once when another bot starts the work: pinned Node's `maxConcurrentChildThreads`
/// without a bot's own number. Where Node's memory gate decides there is no default, and the ceiling stands.
pub fn bot_thread_limit(config: &Value, env: &impl Fn(&str) -> Option<String>) -> u32 {
    bounded_int(&config["threads"]["maxConcurrentPerBot"], 1, 16)
        .or_else(|| default_thread_limit(env))
        .unwrap_or(16)
}

fn default_thread_limit(env: &impl Fn(&str) -> Option<String>) -> Option<u32> {
    #[cfg(target_os = "macos")]
    {
        if env("OMB_DESKTOP_PARENT").as_deref() != Some("1")
            && let Some(setting) = env("OMB_TURNS_MAX_RUNNING")
        {
            let setting = trim(&setting);
            if setting.eq_ignore_ascii_case("auto")
                || (!setting.is_empty()
                    && setting != "0"
                    && setting.bytes().all(|byte| byte.is_ascii_digit()))
            {
                return None;
            }
        }
        static MEMORY: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
        let bytes = (*MEMORY.get_or_init(|| {
            let result = std::process::Command::new("/usr/sbin/sysctl")
                .args(["-n", "hw.memsize"])
                .output()
                .ok()?;
            if !result.status.success() {
                return None;
            }
            std::str::from_utf8(&result.stdout)
                .ok()?
                .trim()
                .parse()
                .ok()
        }))?;
        const GIB: u64 = 1024 * 1024 * 1024;
        Some((bytes.saturating_add(GIB) / (2 * GIB)).clamp(3, 16) as u32)
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        use std::sync::OnceLock;
        fn read(path: &[u8]) -> Option<Vec<u8>> {
            std::fs::read(std::ffi::OsStr::from_bytes(path)).ok()
        }
        static LIMITED: OnceLock<bool> = OnceLock::new();
        static BOX_BYTES: OnceLock<u64> = OnceLock::new();
        linux_threads::default_threads(
            env,
            || *LIMITED.get_or_init(|| linux_threads::container_limited(&read)),
            || {
                *BOX_BYTES.get_or_init(|| {
                    use rustix::process::{Resource, getrlimit};
                    let info = rustix::system::sysinfo();
                    #[allow(
                        clippy::useless_conversion,
                        reason = "sysinfo's totalram is 32 bits wide on 32-bit targets"
                    )]
                    let total = u64::from(info.totalram).wrapping_mul(u64::from(info.mem_unit));
                    linux_threads::box_bytes(&linux_threads::Host {
                        read: &read,
                        rlimits: [
                            getrlimit(Resource::As).current,
                            getrlimit(Resource::Data).current,
                        ],
                        sysinfo_total: Some(total),
                        page_size: rustix::param::page_size() as u64,
                    })
                })
            },
        )
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = env;
        None
    }
}

fn opencode_provider_key_names(keys: &Value) -> Vec<&str> {
    const RESERVED: &[&str] = &[
        "BOX_TOKEN",
        "CEREBRAS_API_KEY",
        "COMPOSIO_API_KEY",
        "CURSOR_API_KEY",
        "CURSOR_AUTH_TOKEN",
        "FACTORY_API_KEY",
        "GREENFERENCE_API_KEY",
        "META_API_KEY",
        "MISTRAL_API_KEY",
        "MODELGO_API_KEY",
        "OPENAI_COMPAT_API_KEY",
        "QODER_PERSONAL_ACCESS_TOKEN",
        "XAI_API_KEY",
    ];
    let mut names: Vec<_> = keys
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(name, value)| {
            let value = value.as_str()?.as_bytes();
            if value.is_empty()
                || value.len() > 4096
                || !value.iter().all(|b| (33..=126).contains(b))
            {
                return None;
            }
            if name.starts_with("OMB_")
                || name.starts_with("OPENCODE_")
                || RESERVED.contains(&name.as_str())
            {
                return None;
            }
            let valid = ["_API_KEY", "_KEY", "_TOKEN"].iter().any(|suffix| {
                name.strip_suffix(suffix).is_some_and(|prefix| {
                    (1..=60).contains(&prefix.len())
                        && prefix.as_bytes()[0].is_ascii_uppercase()
                        && prefix
                            .bytes()
                            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
                })
            });
            valid.then_some(name.as_str())
        })
        .collect();
    names.sort_unstable();
    names.truncate(20);
    names
}

/// Owner settings fields derived from the standalone workspace config and credential environment.
pub fn owner_settings_fields(
    document: &str,
    env: impl Fn(&str) -> Option<String>,
) -> serde_json::Result<Map<String, Value>> {
    let config = serde_json::from_str::<Value>(document)?;
    let budgets = &config["budgets"];
    let mut budget = Map::new();
    if bounded_number(&budgets["monthlyUsd"], 0, 1_000_000).is_some() {
        budget.insert("monthlyUsd".into(), budgets["monthlyUsd"].clone());
    }
    if let Some(percent) = bounded_int(&budgets["warnAtPercent"], 1, 100) {
        budget.insert("warnAtPercent".into(), json!(percent));
    }
    let keep_warm = &config["cacheKeepWarm"];
    let vm = &config["localVm"];
    let features = &config["features"];
    let skills_library = features["skillsLibrary"] == true;
    let share_learned_skills = if skills_library {
        features["shareLearnedSkills"]
            .as_str()
            .filter(|mode| matches!(*mode, "off" | "ask" | "auto"))
            .unwrap_or("ask")
    } else {
        "off"
    };
    let effort = config["newBots"]["effort"]
        .as_str()
        .filter(|effort| EFFORT_LEVELS.contains(effort));
    let teammate_skills = config["teammateSkills"]
        .as_str()
        .map(|mode| trim(mode).to_lowercase())
        .filter(|mode| matches!(mode.as_str(), "apply" | "ask" | "off"));
    let rules = config["everyBotRules"]
        .as_str()
        .filter(|rules| rules.chars().take(24_001).count() <= 24_000)
        .unwrap_or_default();
    let mut fields = owner_credential_fields(&config, &env);
    let (decider, helpers) = helpers::status(&config, &env);
    fields.insert("decider".into(), decider);
    fields.insert("helpers".into(), helpers);
    fields.insert("imageGen".into(), image::status(&config, &env));
    fields.insert("videoGen".into(), video::status(&config, &env));
    fields.get_mut("opencodeGo").expect("credential fields")["providerKeys"] = json!(
        opencode_provider_key_names(&config["opencodeGo"]["providerKeys"])
    );
    let compat = fields.get_mut("openaiCompat").expect("credential fields");
    compat["url"] = json!(env("OPENAI_COMPAT_URL").unwrap_or_else(|| {
        config["openaiCompat"]["url"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }));
    if let Some(headers) = compat_headers::summary(document) {
        compat["customHeaders"] = headers;
    }
    fields.get_mut("anthropic").expect("credential fields")["everyClaudeBot"] =
        json!(config["anthropic"]["everyClaudeBot"] != false);
    if let Some(url) = config["postiz"]["url"]
        .as_str()
        .filter(|url| !url.is_empty())
    {
        fields.get_mut("postiz").expect("credential fields")["url"] = json!(url);
    }
    fields.get_mut("hindsight").expect("credential fields")["enabled"] =
        json!(config["hindsight"]["enabled"] == true);
    let composio_key = setting(&config["composio"], "apiKey", "COMPOSIO_API_KEY", &env);
    composio(
        fields.get_mut("composio").expect("credential fields"),
        &config["composio"],
        composio_key.as_deref().unwrap_or_default(),
    );
    let threads = &config["threads"];
    let saved_limit = bounded_int(&threads["maxConcurrentPerBot"], 1, 16);
    if let Some(limit) = saved_limit.or_else(|| default_thread_limit(&env)) {
        let mut status = json!({ "maxConcurrentPerBot": limit });
        if saved_limit.is_some() {
            if let Some(bytes) = threads["eventLogMaxBytes"].as_f64().filter(|bytes| {
                (262_144.0..=4_294_967_296.0).contains(bytes) && bytes.fract() == 0.0
            }) {
                status["eventLogMaxBytes"] = json!(bytes as u64);
            }
            if let Some(days) = bounded_int(&threads["eventLogRetentionDays"], 1, 3650) {
                status["eventLogRetentionDays"] = json!(days);
            }
        }
        fields.insert("threads".into(), status);
    }
    fields.extend([
        ("budgets".into(), Value::Object(budget)),
        ("vps".into(), vps::status(&config)),
        ("browserProfiles".into(), json!(browser_profiles::status(&config["browserProfiles"]))),
        ("billing".into(), billing(&config["billing"])),
        ("privacy".into(), privacy_status(&config["privacy"], &env)),
        ("safetyFloor".into(), json!({
            "enabled": safety_floor_enabled(&config, env("OMB_SAFETY_FLOOR").as_deref()),
        })),
        ("decisions".into(), json!({
            "retentionDays": decision_retention_days(env("OMB_DECISION_RETENTION_DAYS").as_deref(), || config["decisions"]["retentionDays"].as_f64()),
        })),
        ("localVm".into(), json!({
            "mode": vm["mode"].as_str().filter(|mode| matches!(*mode, "shared" | "per-bot" | "pool")).unwrap_or("shared"),
            "maxInstances": bounded_int(&vm["maxInstances"], 1, 8).unwrap_or(2),
            "idleTimeoutMinutes": bounded_int(&vm["idleTimeoutMinutes"], 5, 1_440).unwrap_or(480),
            "preserveInstalledApps": vm["preserveInstalledApps"] == true,
        })),
        ("newBots".into(), effort.map_or_else(|| json!({}), |effort| json!({ "effort": effort }))),
        ("automaticRecovery".into(), automatic_recovery(&config["automaticRecovery"])),
        ("teammateSkills".into(), json!(teammate_skills.as_deref().unwrap_or("apply"))),
        ("threadTitles".into(), thread_titles(&config["threadTitles"])),
        ("computerName".into(), json!(bounded_text(&config["computerName"], 63).unwrap_or_default())),
        ("language".into(), json!(config["language"].as_str().unwrap_or_default())),
        ("everyBotRules".into(), json!(rules)),
        ("rooms".into(), json!({
            "turnTimeoutMinutes": bounded_int(&config["rooms"]["turnTimeoutMinutes"], 1, 1_440).unwrap_or(5),
        })),
        ("mcp".into(), json!({
            "callTimeoutMinutes": bounded_int(&config["mcp"]["callTimeoutMinutes"], 1, 60).unwrap_or(10),
        })),
        ("cacheKeepWarm".into(), json!({
            "enabled": keep_warm["enabled"] == true,
            "windowMinutes": if keep_warm["enabled"].is_boolean() {
                bounded_int(&keep_warm["windowMinutes"], 15, 1_440).unwrap_or(180)
            } else {
                180
            },
        })),
        ("features".into(), json!({
            "skillAuthoring": features["skillAuthoring"] != false,
            "skillReview": features["skillReview"] == true,
            "skillReviewSteps": bounded_int(&features["skillReviewSteps"], 3, 100).unwrap_or(10),
            "skillsLibrary": skills_library,
            "shareLearnedSkills": share_learned_skills,
            "browser": features["browser"] != false,
            "sharedComputers": features["sharedComputers"] == true,
            "claudeUserMcp": features["claudeUserMcp"] == true,
            "continueAfterLimit": features["continueAfterLimit"] == true,
            "claudeUserSkills": features["claudeUserSkills"] == true,
            "autoRecall": features["autoRecall"] != false,
            "roomMemoryCapture": features["roomMemoryCapture"] == true,
            "parallelRoomJobs": features["parallelRoomJobs"] != false,
            "savedSteps": features["savedSteps"] != false,
            "savedStepsHere": false,
            "skillBurger": features["skillBurger"] != false,
            "usbPhoneTakeover": features["usbPhoneTakeover"] == true,
            "showToolCalls": features["showToolCalls"] == true,
            "threadTabs": features["threadTabs"] == true,
            "suggestedReplies": features["suggestedReplies"] != false,
            "promotions": features["promotions"] != false,
            "pointAndAsk": features["pointAndAsk"] == true,
        })),
        ("onboarding".into(), onboarding(&config["onboarding"])),
        ("live".into(), live::status(&config, &env)),
        ("tts".into(), tts::status(&config, env("OMB_DESKTOP_PARENT").as_deref() == Some("1"))),
        ("profile".into(), profile(&config["profile"])),
        ("signIn".into(), json!({
            "admins": sign_in_list(&config["signIn"]["admins"], env("OMB_SIGNIN_EMAILS"), 500),
            "members": sign_in_list(&config["signIn"]["members"], env("OMB_SIGNIN_MEMBER_EMAILS"), 5_000),
        })),
    ]);
    Ok(fields)
}

/// `deciderReady(cfg, "roomRouting")`: a small model picks who answers a plain message in a room.
pub fn decides_rooms(config: &Value, env: impl Fn(&str) -> Option<String>) -> bool {
    let (decider, _) = helpers::status(config, &env);
    decider["configured"] == true
        && decider["enabled"] == true
        && decider["jobs"]["roomRouting"] == true
}
