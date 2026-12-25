//! Speaking a line with the voice providers whose address `OMB_ELEVENLABS_API`, `OMB_DEEPSEEK_SPEECH_API`,
//! `OMB_GEMINI_TTS_API`, `OMB_XAI_TTS_API` and `OMB_FISH_AUDIO_API` can move (pinned Node `server/tts/*.ts`). A provider
//! with no such variable (OpenAI, Cartesia, Chatterbox, this computer's own voices) and an included voice relay are not
//! served here.
//!
//! Security invariant: a key leaves in the one request it belongs to and never enters an answer, an error or a log.
use crate::js_data::trim;
use crate::json_input;
use crate::media_http::{Fault, Interrupted, Reply, Request, exchange};
use crate::settings_credentials::setting;
use crate::settings_status::media_connection_key;
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::time::Duration;

const ELEVENLABS_API: &str = "https://api.elevenlabs.io/v1";
const DEEPSEEK_API: &str = "https://api.deepseek.com/v1";
const GEMINI_API: &str = "https://generativelanguage.googleapis.com/v1beta";
const XAI_API: &str = "https://api.x.ai/v1";
const FISH_API: &str = "https://api.fish.audio";
const DEFAULT_GEMINI_MODEL: &str = "gemini-3.8-flash-lite-tts";
const FISH_MODELS: [&str; 4] = ["s2.1-pro", "s3-pro-free", "s2.1-pro-free", "drama-3"];
const GEMINI_VOICES: [&str; 30] = [
    "Zephyr",
    "Puck",
    "Charon",
    "Kore",
    "Fenrir",
    "Leda",
    "Orus",
    "Aoede",
    "Callirrhoe",
    "Autonoe",
    "Enceladus",
    "Iapetus",
    "Umbriel",
    "Algieba",
    "Despina",
    "Erinome",
    "Algenib",
    "Rasalgethi",
    "Laomedeia",
    "Achernar",
    "Alnilam",
    "Schedar",
    "Gacrux",
    "Pulcherrima",
    "Achird",
    "Zubenelgenubi",
    "Vindemiatrix",
    "Sadachbia",
    "Sadaltager",
    "Sulafat",
];
const PROVIDERS: [&str; 9] = [
    "elevenlabs",
    "fish",
    "system",
    "chatterbox",
    "xai",
    "gemini",
    "openai",
    "deepseek",
    "cartesia",
];
const WITHIN: Duration = Duration::from_secs(60);
const SHARED_MAX: usize = 8 * 1024 * 1024;
const DEEPSEEK_MAX: usize = 32 * 1024 * 1024;
const TIMED_OUT: &str = "The operation was aborted due to timeout";
const UNREACHED: &str = "fetch failed";

pub struct Audio {
    pub bytes: Vec<u8>,
    pub mime: &'static str,
}

pub enum Spoken {
    Audio(Audio),
    Failed { status: u16, error: String },
    NotServed(&'static str),
}

fn failed(status: u16, error: impl Into<String>) -> Spoken {
    Spoken::Failed {
        status,
        error: error.into(),
    }
}

/// Node's `NoVoiceConfigured`, answered 409.
fn unset(error: &str) -> Spoken {
    failed(409, error)
}

fn slice_units(text: &str, count: usize) -> String {
    let mut kept = String::new();
    let mut used = 0;
    for character in text.chars() {
        used += character.len_utf16();
        if used > count {
            break;
        }
        kept.push(character);
    }
    kept
}

fn base(env: &impl Fn(&str) -> Option<String>, name: &str, default: &str) -> String {
    env(name)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| default.to_owned())
}

fn trimmed_slashes(url: String) -> String {
    url.trim_end_matches('/').to_owned()
}

fn text_of<'a>(value: &'a Value, field: &str) -> Option<&'a str> {
    value[field].as_str()
}

/// `voiceProvider`: the saved provider, else ElevenLabs (this computer's voices speak unpicked only on Windows).
fn provider(tts: &Value) -> &'static str {
    let saved = tts["provider"].as_str();
    PROVIDERS
        .iter()
        .find(|name| Some(**name) == saved)
        .copied()
        .unwrap_or("elevenlabs")
}

fn truthy(value: Option<Cow<'_, str>>) -> bool {
    value.is_some_and(|value| !value.is_empty())
}

/// Node's `includedService` for the voice relay: both its address and its token are set.
fn included_voice(env: &impl Fn(&str) -> Option<String>) -> bool {
    let api = env("OMB_CLOUD_VOICE_URL").map(|url| trim(&url).trim_end_matches('/').to_owned());
    let token = env("OMB_CLOUD_VOICE_TOKEN").map(|token| trim(&token).to_owned());
    api.is_some_and(|api| !api.is_empty()) && token.is_some_and(|token| !token.is_empty())
}

/// `systemVoices.speaksWithoutPick`: only the Windows desktop app reads with a default voice.
fn speaks_without_pick(env: &impl Fn(&str) -> Option<String>) -> bool {
    cfg!(target_os = "windows") && env("OMB_DESKTOP_PARENT").as_deref() == Some("1")
}

/// Pinned Node's `voiceProvider`, and whether an ElevenLabs credential (the person's key or the included relay) is there.
fn voice_provider(config: &Value, env: &impl Fn(&str) -> Option<String>) -> (&'static str, bool) {
    let tts = &config["tts"];
    let elevenlabs = truthy(setting(tts, "key", "OMB_TTS_KEY", env)) || included_voice(env);
    let saved = tts["provider"].as_str();
    let provider = match PROVIDERS.iter().find(|name| Some(**name) == saved) {
        Some(provider) => provider,
        None if speaks_without_pick(env) && !elevenlabs => "system",
        None => "elevenlabs",
    };
    (provider, elevenlabs)
}

/// A Fish Audio key as `loadConfig` leaves it: saved, from the environment, or the one saved with the live call.
fn fish_key_ready(config: &Value, env: &impl Fn(&str) -> Option<String>) -> bool {
    let saved = setting(&config["tts"], "fishKey", "OMB_FISH_AUDIO_API_KEY", env);
    let blank = saved.as_deref().is_none_or(|key| trim(key).is_empty());
    let live = config["live"]["keyFor"] == "fish"
        && config["live"]["key"]
            .as_str()
            .is_some_and(|key| !trim(key).is_empty());
    truthy(saved) || blank && live
}

const OPENAI_VOICES: [&str; 10] = [
    "alloy", "ash", "ballad", "coral", "echo", "sage", "shimmer", "verse", "marin", "cedar",
];

pub enum Voices {
    List(Vec<Value>),
    NotServed(&'static str),
}

fn voice_list(ids: &[&str], label: impl Fn(&str) -> String) -> Voices {
    Voices::List(
        ids.iter()
            .map(|id| json!({ "id": id, "label": label(id) }))
            .collect(),
    )
}

/// Pinned Node's `listVoices(cfg)`: no key means no voices; the lists Node knows without asking a provider are given
/// here, and a list Node asks a provider or this computer for is not served.
pub fn list_voices(config: &Value, env: &impl Fn(&str) -> Option<String>) -> Voices {
    let tts = &config["tts"];
    let (provider, elevenlabs) = voice_provider(config, env);
    match provider {
        "cartesia" if truthy(setting(tts, "cartesiaKey", "OMB_CARTESIA_API_KEY", env)) => {
            Voices::NotServed("the Cartesia voice list")
        }
        "gemini" if media_connection_key(config, env, "gemini").is_some() => {
            voice_list(&GEMINI_VOICES, str::to_owned)
        }
        "openai" if truthy(setting(&config["openai"], "key", "OMB_OPENAI_API_KEY", env)) => {
            voice_list(&OPENAI_VOICES, |id| {
                let mut chars = id.chars();
                chars.next().map_or(String::new(), |first| {
                    first.to_uppercase().chain(chars).collect()
                })
            })
        }
        "deepseek" if deepseek_key(config, env).is_some() => {
            voice_list(&["stella", "tide"], |id| {
                if id == "stella" {
                    "Stella (female)"
                } else {
                    "Tide (male)"
                }
                .to_owned()
            })
        }
        "xai" if truthy(setting(&config["xai"], "key", "XAI_API_KEY", env)) => {
            Voices::NotServed("the Grok voice list")
        }
        "system" if cfg!(any(target_os = "macos", target_os = "windows")) => {
            Voices::NotServed("this computer's voice list")
        }
        "chatterbox"
            if tts["baseUrl"]
                .as_str()
                .is_some_and(|url| !trim(url).is_empty()) =>
        {
            Voices::NotServed("the Chatterbox voice list")
        }
        "fish" if fish_key_ready(config, env) => Voices::NotServed("the Fish Audio voice list"),
        "elevenlabs" if elevenlabs => Voices::NotServed("the ElevenLabs voice list"),
        _ => Voices::List(Vec::new()),
    }
}

/// Pinned Node's `voiceReady(cfg, voiceId)` on the configuration `loadConfig` builds: whether a line can be spoken now.
pub fn voice_ready(
    config: &Value,
    env: &impl Fn(&str) -> Option<String>,
    voice: Option<&str>,
) -> bool {
    let tts = &config["tts"];
    let (provider, elevenlabs) = voice_provider(config, env);
    // `loadConfig` gives an ElevenLabs workspace with no voice the preset one.
    let mut saved_voice = text_of(tts, "voice").map(str::to_owned);
    if let Some(preset) = env("OMB_TTS_DEFAULT_VOICE").map(|preset| trim(&preset).to_owned())
        && !preset.is_empty()
        && saved_voice
            .as_deref()
            .is_none_or(|voice| trim(voice).is_empty())
        && matches!(
            tts.get("provider"),
            None | Some(Value::Null) | Some(Value::String(_))
        )
        && tts["provider"].as_str().unwrap_or("elevenlabs") == "elevenlabs"
    {
        saved_voice = Some(preset);
    }
    let picked = voice
        .filter(|voice| !voice.is_empty())
        .or(saved_voice.as_deref().filter(|voice| !voice.is_empty()));
    match provider {
        "gemini" => {
            media_connection_key(config, env, "gemini").is_some()
                && picked.is_some_and(|voice| GEMINI_VOICES.contains(&voice))
        }
        "cartesia" => {
            truthy(setting(tts, "cartesiaKey", "OMB_CARTESIA_API_KEY", env)) && picked.is_some()
        }
        "openai" => {
            truthy(setting(&config["openai"], "key", "OMB_OPENAI_API_KEY", env)) && picked.is_some()
        }
        "deepseek" => {
            let voice = match voice {
                Some(voice) if matches!(voice, "stella" | "tide") => Some(voice),
                _ => saved_voice.as_deref(),
            };
            deepseek_key(config, env).is_some() && matches!(voice, Some("stella" | "tide"))
        }
        "xai" => truthy(setting(&config["xai"], "key", "XAI_API_KEY", env)) && picked.is_some(),
        "system" => {
            cfg!(any(target_os = "macos", target_os = "windows"))
                && (picked.is_some() || speaks_without_pick(env))
        }
        "chatterbox" => {
            tts["baseUrl"]
                .as_str()
                .is_some_and(|url| !trim(url).is_empty())
                && picked.is_some()
        }
        "fish" => fish_key_ready(config, env) && picked.is_some(),
        _ => elevenlabs && picked.is_some(),
    }
}

/// `speak(cfg, text, voiceId)` for the providers served here.
pub async fn speak(
    config: &Value,
    env: &impl Fn(&str) -> Option<String>,
    text: &str,
    voice: Option<&str>,
) -> Spoken {
    let tts = &config["tts"];
    let chosen = voice.filter(|voice| !voice.is_empty());
    let saved_voice = text_of(tts, "voice").filter(|voice| !voice.is_empty());
    let picked = chosen.or(saved_voice);
    match provider(tts) {
        "elevenlabs" => {
            if env("OMB_CLOUD_VOICE_URL").is_some_and(|url| !trim(&url).is_empty())
                && env("OMB_CLOUD_VOICE_TOKEN").is_some_and(|token| !trim(&token).is_empty())
            {
                return Spoken::NotServed("the included voice relay");
            }
            let key = setting(tts, "key", "OMB_TTS_KEY", env)
                .map(|key| key.into_owned())
                .filter(|key| !key.is_empty() && !trim(key).is_empty());
            let Some(key) = key else {
                return unset(
                    "Add an ElevenLabs key in Settings on the computer to turn on voice.",
                );
            };
            let Some(voice) = picked else {
                return unset("Pick a voice in the agent profile.");
            };
            elevenlabs(
                &base(env, "OMB_ELEVENLABS_API", ELEVENLABS_API),
                &key,
                voice,
                text,
            )
            .await
        }
        "deepseek" => {
            let key = deepseek_key(config, env);
            let voice = match chosen {
                Some(voice) if matches!(voice, "stella" | "tide") => voice,
                _ => saved_voice.unwrap_or(""),
            };
            deepseek(
                &trimmed_slashes(base(env, "OMB_DEEPSEEK_SPEECH_API", DEEPSEEK_API)),
                key.as_deref(),
                voice,
                text,
            )
            .await
        }
        "gemini" => {
            let Some(key) = media_connection_key(config, env, "gemini") else {
                return unset("Add a Gemini API key in Settings to use Gemini voice.");
            };
            let Some(voice) = picked else {
                return unset("Pick a voice in the agent profile.");
            };
            let model = text_of(tts, "model");
            gemini(
                &trimmed_slashes(base(env, "OMB_GEMINI_TTS_API", GEMINI_API)),
                &key,
                voice,
                model,
                text,
            )
            .await
        }
        "xai" => {
            let key = setting(&config["xai"], "key", "XAI_API_KEY", env)
                .map(|key| key.into_owned())
                .filter(|key| !key.is_empty());
            let Some(key) = key else {
                return unset("Add an xAI key in Settings to use Grok voice.");
            };
            let Some(voice) = picked else {
                return unset("Pick a voice in the agent profile.");
            };
            grok(
                &trimmed_slashes(base(env, "OMB_XAI_TTS_API", XAI_API)),
                &key,
                voice,
                text,
            )
            .await
        }
        "fish" => {
            let key = setting(tts, "fishKey", "OMB_FISH_AUDIO_API_KEY", env)
                .map(|key| key.into_owned())
                .filter(|key| !key.is_empty());
            if key.is_none() && config["live"]["keyFor"] == "fish" {
                return Spoken::NotServed("a Fish Audio key saved with the live call");
            }
            let Some(key) = key else {
                return unset("Add a Fish Audio key in Settings on the computer to turn on voice.");
            };
            let Some(voice) = picked else {
                return unset("Pick a voice in the agent profile.");
            };
            let Some(synthesis) = fish_synthesis(&tts["fishSynthesis"]) else {
                return Spoken::NotServed("this Fish Audio synthesis setting");
            };
            let model = match tts["fishModel"].as_str() {
                None if tts.get("fishModel").is_none_or(Value::is_null) => "s2.1-pro",
                Some(model) if FISH_MODELS.contains(&model) => model,
                _ => return Spoken::NotServed("this Fish Audio model"),
            };
            fish(
                &trimmed_slashes(base(env, "OMB_FISH_AUDIO_API", FISH_API)),
                &key,
                voice,
                model,
                synthesis,
                text,
            )
            .await
        }
        _ => Spoken::NotServed("this voice provider"),
    }
}

fn deepseek_key(config: &Value, env: &impl Fn(&str) -> Option<String>) -> Option<String> {
    setting(&config["deepseek"], "key", "OMB_DEEPSEEK_API_KEY", env)
        .map(|key| key.into_owned())
        .filter(|key| !key.is_empty())
}

fn encode_component(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

async fn post(
    url: &str,
    headers: Vec<(&str, String)>,
    body: &Value,
    limit: usize,
) -> Result<Reply, Fault> {
    exchange(
        Request {
            method: "POST",
            url,
            headers,
            body: serde_json::to_vec(body).unwrap_or_default(),
        },
        WITHIN,
        limit,
    )
    .await
}

fn fault_text(fault: &Fault) -> &'static str {
    match fault {
        Fault::Unreachable => UNREACHED,
        Fault::TimedOut => TIMED_OUT,
    }
}

fn parsed(reply: &Reply) -> Value {
    reply
        .body
        .as_ref()
        .ok()
        .and_then(|bytes| json_input::from_slice::<Value>(bytes).ok())
        .unwrap_or(Value::Null)
}

fn mime_of(reply: &Reply) -> String {
    reply
        .header("content-type")
        .unwrap_or_default()
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}

fn nonempty<'a>(value: &'a Value, path: &[&str]) -> Option<&'a str> {
    let mut at = value;
    for step in path {
        at = &at[*step];
    }
    at.as_str().filter(|text| !trim(text).is_empty())
}

async fn elevenlabs(api: &str, key: &str, voice: &str, text: &str) -> Spoken {
    let beyond_flash = text.chars().any(|character| {
        matches!(character as u32,
            0x0E00..=0x0E7F | 0x0980..=0x09FF | 0x0590..=0x05FF | 0x10A0..=0x10FF | 0x1C90..=0x1CBF
            | 0x0530..=0x058F | 0x0A80..=0x0AFF | 0x0A00..=0x0A7F | 0x0C00..=0x0C7F | 0x0C80..=0x0CFF | 0x0D00..=0x0D7F)
    });
    let model = if beyond_flash {
        "eleven_v3"
    } else {
        "eleven_flash_v2_5"
    };
    let url = format!(
        "{api}/text-to-speech/{}/stream?output_format=mp3_44100_64",
        encode_component(voice)
    );
    let headers = vec![
        ("xi-api-key", key.to_owned()),
        ("content-type", "application/json".to_owned()),
        ("accept", "audio/mpeg".to_owned()),
    ];
    let reply = match post(
        &url,
        headers,
        &json!({ "text": text, "model_id": model }),
        usize::MAX >> 1,
    )
    .await
    {
        Ok(reply) => reply,
        Err(fault) => return failed(502, fault_text(&fault)),
    };
    if !(200..300).contains(&reply.status) {
        let body = parsed(&reply);
        return failed(502, eleven_message(reply.status, "speaking", &body));
    }
    match &reply.body {
        Err(_) => failed(502, "terminated"),
        Ok(bytes) if bytes.is_empty() => failed(502, "speaking failed: the audio came back empty"),
        Ok(bytes) => Spoken::Audio(Audio {
            bytes: bytes.clone(),
            mime: "audio/mpeg",
        }),
    }
}

fn eleven_message(status: u16, what: &str, body: &Value) -> String {
    let theirs = [
        nonempty(body, &["detail"]),
        nonempty(body, &["detail", "message"]),
        nonempty(body, &["message"]),
    ]
    .into_iter()
    .flatten()
    .next()
    .map(|text| trim(text).to_owned())
    .unwrap_or_default();
    match status {
        401 | 403 => "ElevenLabs rejected that key. If it's a restricted key, give it the Voices and Text to Speech permissions — or paste an unrestricted one.".to_owned(),
        429 if !theirs.is_empty() => theirs,
        429 => "ElevenLabs is rate-limiting this account — wait a moment and try again.".to_owned(),
        402 if !theirs.is_empty() => theirs,
        402 => "ElevenLabs says this account is out of credit.".to_owned(),
        _ if !theirs.is_empty() => format!("{what} failed: {theirs}"),
        _ => format!("{what} failed ({status})"),
    }
}

fn deepseek_refusal(status: u16) -> Spoken {
    match status {
        401 | 403 => failed(
            409,
            "DeepSeek rejected the API key. Check the DeepSeek key in Settings → AI → Other services.",
        ),
        402 => failed(
            502,
            "The DeepSeek account has insufficient balance for speech.",
        ),
        429 => failed(
            502,
            "DeepSeek is rate-limiting speech. Wait a moment and try again.",
        ),
        400 | 413 | 422 => failed(400, "DeepSeek could not read that text aloud."),
        500.. => failed(
            502,
            "DeepSeek speech is unavailable right now. Try again later.",
        ),
        _ => failed(502, format!("DeepSeek speech failed (HTTP {status}).")),
    }
}

async fn deepseek(api: &str, key: Option<&str>, voice: &str, text: &str) -> Spoken {
    let Some(key) = key else {
        return failed(
            409,
            "Add a DeepSeek API key in Settings → AI → Other services to use DeepSeek voice.",
        );
    };
    if !matches!(voice, "stella" | "tide") {
        return failed(409, "Choose Stella or Tide as the DeepSeek voice.");
    }
    let spoken = trim(text);
    if spoken.is_empty() {
        return failed(400, "There is no text to read aloud.");
    }
    if spoken.chars().count() > 10_000 {
        return failed(413, "DeepSeek reads at most 10000 characters at once.");
    }
    let body =
        json!({ "text": spoken, "voice_id": voice, "format": "wav", "filter_markdown": true });
    let headers = vec![
        ("authorization", format!("Bearer {key}")),
        ("content-type", "application/json".to_owned()),
        ("accept", "audio/wav".to_owned()),
    ];
    let reply = match post(&format!("{api}/tools/tts"), headers, &body, DEEPSEEK_MAX).await {
        Ok(reply) => reply,
        Err(Fault::TimedOut) => return failed(504, "DeepSeek speech timed out. Try again."),
        Err(Fault::Unreachable) => {
            return failed(502, "Could not reach DeepSeek. Check your connection.");
        }
    };
    if !(200..300).contains(&reply.status) {
        return deepseek_refusal(reply.status);
    }
    if !matches!(
        mime_of(&reply).as_str(),
        "audio/wav" | "audio/x-wav" | "audio/wave"
    ) {
        return failed(
            502,
            "DeepSeek returned an unexpected audio format. Try again later.",
        );
    }
    let encoded = reply
        .header("content-encoding")
        .map(|value| trim(value).to_ascii_lowercase());
    let declared = match encoded.as_deref() {
        None | Some("") | Some("identity") => reply
            .header("content-length")
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or(0),
        _ => 0,
    };
    if declared > DEEPSEEK_MAX {
        return failed(502, "DeepSeek returned too large a speech response.");
    }
    let bytes = match reply.body {
        Err(Interrupted::TooLarge) => {
            return failed(502, "DeepSeek returned too large a speech response.");
        }
        Err(Interrupted::Cut) => return failed(502, "DeepSeek speech was interrupted. Try again."),
        Ok(bytes) => bytes,
    };
    if declared != 0 && bytes.len() != declared {
        return failed(502, "DeepSeek speech was interrupted. Try again.");
    }
    if bytes.is_empty() {
        return failed(502, "DeepSeek returned empty audio. Try again.");
    }
    let bytes = normalize_streaming_wav(bytes);
    if !whole_wav(&bytes) {
        return failed(502, "DeepSeek returned incomplete audio. Try again.");
    }
    Spoken::Audio(Audio {
        bytes,
        mime: "audio/wav",
    })
}

fn le32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn le16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

/// `readWav(bytes) !== undefined`: a complete RIFF/WAVE file with a fmt chunk and a data chunk that fits.
fn whole_wav(bytes: &[u8]) -> bool {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return false;
    }
    let mut fmt: Option<(u16, u16, u32, u16)> = None;
    let mut at = 12usize;
    while at + 8 <= bytes.len() {
        let size = le32(bytes, at + 4) as usize;
        let body = at + 8;
        if body + size > bytes.len() {
            return false;
        }
        if &bytes[at..at + 4] == b"fmt " && size >= 16 {
            fmt = Some((
                le16(bytes, body),
                le16(bytes, body + 2),
                le32(bytes, body + 4),
                le16(bytes, body + 14),
            ));
        } else if &bytes[at..at + 4] == b"data" {
            let Some((_, channels, rate, bits)) = fmt else {
                return false;
            };
            if channels == 0 || rate == 0 || bits == 0 || size == 0 {
                return false;
            }
            let frame = usize::from(channels) * usize::from(bits).div_ceil(8);
            return size % frame == 0;
        }
        at = body + size + (size % 2);
    }
    false
}

fn normalize_streaming_wav(mut bytes: Vec<u8>) -> Vec<u8> {
    if bytes.len() < 12
        || &bytes[0..4] != b"RIFF"
        || &bytes[8..12] != b"WAVE"
        || le32(&bytes, 4) != 0xffff_ffff
    {
        return bytes;
    }
    let mut at = 12usize;
    while at + 8 <= bytes.len() {
        let size = le32(&bytes, at + 4);
        let body = at + 8;
        if &bytes[at..at + 4] == b"data" && size == 0xffff_ffff {
            let total = bytes.len();
            bytes[4..8].copy_from_slice(&((total - 8) as u32).to_le_bytes());
            bytes[at + 4..at + 8].copy_from_slice(&((total - body) as u32).to_le_bytes());
            return bytes;
        }
        if body + size as usize > bytes.len() {
            break;
        }
        at = body + size as usize + (size as usize % 2);
    }
    bytes
}

async fn gemini(api: &str, key: &str, voice: &str, model: Option<&str>, text: &str) -> Spoken {
    if !GEMINI_VOICES.contains(&voice) {
        return failed(502, "Pick a Gemini voice from the voice list.");
    }
    let model = match model.map(trim) {
        Some(model) if !model.is_empty() => model,
        _ => DEFAULT_GEMINI_MODEL,
    };
    let body = json!({
        "model": model,
        "input": [{ "type": "user_input", "content": [{ "type": "text", "text": text }] }],
        "response_format": { "type": "audio" },
        "generation_config": { "speech_config": [{ "voice": voice }] },
    });
    let headers = vec![
        ("x-goog-api-key", key.to_owned()),
        ("content-type", "application/json".to_owned()),
    ];
    let reply = match post(
        &format!("{api}/interactions"),
        headers,
        &body,
        SHARED_MAX * 8,
    )
    .await
    {
        Ok(reply) => reply,
        Err(_) => {
            return failed(
                502,
                "Could not reach Gemini speech generation. Check your connection and try again.",
            );
        }
    };
    match reply.status {
        200..=299 => {}
        401 | 403 => {
            return failed(
                502,
                "Gemini rejected the API key or its speech permissions. Check the key in Settings.",
            );
        }
        429 => {
            return failed(
                502,
                "Gemini speech quota exceeded. Check your plan or try again later.",
            );
        }
        status => {
            return failed(
                502,
                format!(
                    "Gemini speech generation failed (HTTP {status}). Check the model and try again."
                ),
            );
        }
    }
    let invalid = || failed(502, "Gemini returned an invalid speech response.");
    let answer = parsed(&reply);
    let Some(steps) = answer["steps"].as_array() else {
        return invalid();
    };
    let mut last: Option<&Value> = None;
    for step in steps {
        if !step["type"].is_string() {
            return invalid();
        }
        let content = &step["content"];
        if !(content.is_null() || content.as_array().is_some()) {
            return invalid();
        }
        for part in content.as_array().into_iter().flatten() {
            if !part["type"].is_string()
                || !(part["data"].is_null() || part["data"].is_string())
                || !(part["mime_type"].is_null() || part["mime_type"].is_string())
            {
                return invalid();
            }
            if step["type"] == "model_output" && part["type"] == "audio" {
                last = Some(part);
            }
        }
    }
    let data = last
        .and_then(|part| part["data"].as_str())
        .filter(|data| !data.is_empty() && base64_shape(data));
    let Some(data) = data else {
        return failed(502, "Gemini returned empty or invalid audio.");
    };
    use base64::Engine as _;
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data) else {
        return failed(502, "Gemini returned empty or invalid audio.");
    };
    if let Some(mime) = last.and_then(|part| part["mime_type"].as_str())
        && !mime.is_empty()
        && mime
            .split(';')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase()
            != "audio/wav"
    {
        return failed(502, "Gemini returned an unexpected audio format.");
    }
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return failed(502, "Gemini returned invalid WAV audio.");
    }
    Spoken::Audio(Audio {
        bytes,
        mime: "audio/wav",
    })
}

/// `^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$`.
fn base64_shape(data: &str) -> bool {
    let bytes = data.as_bytes();
    let alphabet = |byte: &u8| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/');
    let (body, tail) = match bytes.len() % 4 {
        0 if bytes.ends_with(b"==") => (&bytes[..bytes.len() - 2], 2),
        0 if bytes.ends_with(b"=") => (&bytes[..bytes.len() - 1], 3),
        0 => (bytes, 0),
        _ => return false,
    };
    let _ = tail;
    if bytes.ends_with(b"==") && bytes.len() < 4 || bytes.ends_with(b"=") && bytes.len() < 4 {
        return false;
    }
    body.iter().all(alphabet)
}

fn grok_refusal(status: u16) -> String {
    match status {
        401 | 403 => {
            "xAI rejected the key or its TTS permissions. Check the xAI key in Settings.".to_owned()
        }
        402 => "The xAI account needs credits to generate speech.".to_owned(),
        429 => "xAI is rate-limiting speech. Wait a moment and try again.".to_owned(),
        404 => "xAI could not find that voice. Refresh the voice list and select a voice again."
            .to_owned(),
        _ => format!("Grok voice failed (HTTP {status}). Try again later."),
    }
}

async fn grok(api: &str, key: &str, voice: &str, text: &str) -> Spoken {
    let body = json!({ "text": text, "voice_id": voice, "language": "auto", "output_format": { "codec": "mp3" } });
    let headers = vec![
        ("authorization", format!("Bearer {key}")),
        ("content-type", "application/json".to_owned()),
        ("accept", "audio/mpeg".to_owned()),
    ];
    let reply = match post(&format!("{api}/tts"), headers, &body, usize::MAX >> 1).await {
        Ok(reply) => reply,
        Err(Fault::TimedOut) => return failed(502, "Grok voice timed out. Try again."),
        Err(Fault::Unreachable) => {
            return failed(502, "Could not reach Grok voice. Check your connection.");
        }
    };
    if !(200..300).contains(&reply.status) {
        return failed(502, grok_refusal(reply.status));
    }
    if !matches!(mime_of(&reply).as_str(), "audio/mpeg" | "audio/mp3") {
        return failed(
            502,
            "Grok returned an unexpected audio format. Try again later.",
        );
    }
    match reply.body {
        Err(_) => failed(502, "Grok audio download was interrupted. Try again."),
        Ok(bytes) if bytes.is_empty() => failed(502, "Grok returned empty audio. Try again."),
        Ok(bytes) => Spoken::Audio(Audio {
            bytes,
            mime: "audio/mpeg",
        }),
    }
}

fn fish_synthesis(saved: &Value) -> Option<Map<String, Value>> {
    let mut kept = Map::new();
    let fields = match saved {
        Value::Null => Map::new(),
        Value::Object(fields) => fields.clone(),
        _ => return None,
    };
    for (name, value) in &fields {
        let number = value.as_f64();
        let ok = match name.as_str() {
            "temperature" | "topP" => number.is_some_and(|number| (0.0..=1.0).contains(&number)),
            "speed" => number.is_some_and(|number| (0.5..=2.0).contains(&number)),
            "mp3Bitrate" => number.is_some_and(|number| number == 64.0 || number == 128.0),
            _ => true,
        };
        if !ok {
            return None;
        }
        kept.insert(name.clone(), value.clone());
    }
    Some(kept)
}

fn fish_message(status: u16, action: &str, body: &Value) -> String {
    let detail = [
        nonempty(body, &["detail"]),
        nonempty(body, &["detail", "message"]),
        nonempty(body, &["message"]),
        nonempty(body, &["error"]),
    ]
    .into_iter()
    .flatten()
    .next()
    .map(|text| slice_units(trim(text), 240))
    .unwrap_or_default();
    match status {
        401 | 403 => {
            "Fish Audio rejected that API key, or the key cannot access voice models.".to_owned()
        }
        402 if !detail.is_empty() => detail,
        402 => "Fish Audio says this account has insufficient balance.".to_owned(),
        429 if !detail.is_empty() => detail,
        429 => "Fish Audio is rate-limiting this account — wait a moment and try again.".to_owned(),
        _ if !detail.is_empty() => format!("{action} failed: {detail}"),
        _ => format!("{action} failed ({status})"),
    }
}

async fn fish(
    api: &str,
    key: &str,
    voice: &str,
    model: &str,
    synthesis: Map<String, Value>,
    text: &str,
) -> Spoken {
    let mut body = Map::new();
    body.insert("text".into(), json!(text));
    body.insert("reference_id".into(), json!(voice));
    body.insert("format".into(), json!("mp3"));
    body.insert("sample_rate".into(), json!(44_100));
    body.insert(
        "mp3_bitrate".into(),
        synthesis.get("mp3Bitrate").cloned().unwrap_or(json!(64)),
    );
    body.insert("latency".into(), json!("normal"));
    if let Some(value) = synthesis.get("temperature") {
        body.insert("temperature".into(), value.clone());
    }
    if let Some(value) = synthesis.get("topP") {
        body.insert("top_p".into(), value.clone());
    }
    if let Some(value) = synthesis.get("speed") {
        body.insert("prosody".into(), json!({ "speed": value }));
    }
    let headers = vec![
        ("authorization", format!("Bearer {key}")),
        ("content-type", "application/json".to_owned()),
        ("accept", "audio/mpeg".to_owned()),
        ("model", model.to_owned()),
    ];
    let reply = match post(
        &format!("{api}/v1/tts"),
        headers,
        &Value::Object(body),
        SHARED_MAX,
    )
    .await
    {
        Ok(reply) => reply,
        Err(_) => {
            return failed(
                502,
                "Couldn't reach Fish Audio to generate speech — check your connection.",
            );
        }
    };
    if !(200..300).contains(&reply.status) {
        let text = match &reply.body {
            Ok(bytes) if !bytes.is_empty() => {
                let text = String::from_utf8_lossy(bytes).into_owned();
                json_input::from_str::<Value>(&text).unwrap_or_else(|_| json!({ "message": text }))
            }
            _ => Value::Null,
        };
        return failed(502, fish_message(reply.status, "speaking", &text));
    }
    match reply.body {
        Err(Interrupted::TooLarge) => failed(502, "the speech was larger than 8 MB"),
        Err(Interrupted::Cut) => failed(502, "terminated"),
        Ok(bytes) => Spoken::Audio(Audio {
            bytes,
            mime: "audio/mpeg",
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_shape_is_the_pinned_expression() {
        for good in ["", "AAAA", "AAA=", "AA==", "AAAAAAAA"] {
            assert!(base64_shape(good), "{good}");
        }
        for bad in ["A", "AAA", "A=", "====", "AA=A", "AAAA=", "AAA*"] {
            assert!(!base64_shape(bad), "{bad}");
        }
    }

    #[test]
    fn units_cut_inside_a_surrogate_pair_like_slice() {
        assert_eq!(slice_units("😀a", 1), "");
        assert_eq!(slice_units("a😀", 2), "a");
    }

    #[test]
    fn a_streaming_wav_gets_its_sizes() {
        let mut wav = b"RIFF".to_vec();
        wav.extend(0xffff_ffffu32.to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend([1, 0, 1, 0, 0x80, 0xbb, 0, 0, 0, 0x77, 1, 0, 2, 0, 16, 0]);
        wav.extend(b"data");
        wav.extend(0xffff_ffffu32.to_le_bytes());
        wav.extend([0, 0, 0, 0]);
        assert!(!whole_wav(&wav));
        assert!(whole_wav(&normalize_streaming_wav(wav)));
    }
}
