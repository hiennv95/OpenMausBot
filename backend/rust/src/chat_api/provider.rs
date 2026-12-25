//! Which HTTP API an instance reaches, with which key, and what its requests carry. Pinned Node: `grok.ts`, `groq.ts`,
//! `cerebras.ts`, `mistral.ts`, `minimax.ts`, `meta.ts`, `modelgo.ts`, `greenference.ts`, `openai-compat.ts`.
use super::{Config, Host};
use serde_json::{Map, Value, json};
use std::time::Duration;
use url::{Host as UrlHost, Url};

/// One of the API engines, named by Node's driver kind.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Engine {
    OpenAiCompat,
    Grok,
    Groq,
    Cerebras,
    Mistral,
    MiniMax,
    Meta,
    ModelGo,
    Greenference,
}

const ENGINES: [(Engine, &str); 9] = [
    (Engine::OpenAiCompat, "openai-compat"),
    (Engine::Grok, "grok"),
    (Engine::Groq, "groq"),
    (Engine::Cerebras, "cerebras"),
    (Engine::Mistral, "mistral"),
    (Engine::MiniMax, "minimax"),
    (Engine::Meta, "meta"),
    (Engine::ModelGo, "modelgo"),
    (Engine::Greenference, "greenference"),
];

impl Engine {
    pub fn from_kind(kind: &str) -> Option<Self> {
        ENGINES
            .iter()
            .find(|(_, name)| *name == kind)
            .map(|(engine, _)| *engine)
    }

    pub fn kind(self) -> &'static str {
        ENGINES
            .iter()
            .find(|(engine, _)| *engine == self)
            .map_or("", |(_, name)| name)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::OpenAiCompat => "OpenAI-compatible",
            Self::Grok => "xAI",
            Self::Groq => "Groq",
            Self::Cerebras => "Cerebras",
            Self::Mistral => "Mistral",
            Self::MiniMax => "MiniMax",
            Self::Meta => "Meta",
            Self::ModelGo => "ModelGo",
            Self::Greenference => "Greenference",
        }
    }

    pub fn all() -> impl Iterator<Item = Self> {
        ENGINES.iter().map(|(engine, _)| *engine)
    }
}

const CUT_URL: &str = "https://openrouter.ai/api/v1";
const MINIMAX_DEPTHS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

pub(super) struct Provider {
    pub engine: Engine,
    /// The name `HTTP <status>` errors are said under.
    pub label: &'static str,
    /// Without its trailing slashes; `/chat/completions` is appended as text.
    pub url: String,
    /// Security: goes only into the `authorization` header of a request to `url`.
    pub key: String,
    pub missing_key: String,
    pub idle: Duration,
    /// Unset: only a cut stream is resent.
    pub retry_scale: Option<f64>,
    pub reasoning: bool,
    pub replay_field: &'static str,
    pub include_usage: bool,
    pub nudge: bool,
    pub computer_use: bool,
    /// A server on this machine or network, which gets the repeat guard and corrective rounds.
    pub local: bool,
    pub tools: bool,
    pub default_model: Option<String>,
    windows: &'static [(&'static str, u64)],
    /// OpenRouter's provider pin.
    pin: Option<String>,
}

/// `onThisNetwork`.
pub(super) fn on_this_network(url: &str) -> bool {
    let Ok(url) = Url::parse(url) else {
        return false;
    };
    let Some(host) = url.host() else {
        return false;
    };
    let v4 = |ip: std::net::Ipv4Addr| {
        let [a, b, ..] = ip.octets();
        a == 127 || a == 10 || (a == 192 && b == 168) || (a == 172 && (16..32).contains(&b))
    };
    match host {
        UrlHost::Domain(name) => {
            let name = name.strip_suffix('.').unwrap_or(name);
            name == "localhost" || name.ends_with(".local")
        }
        UrlHost::Ipv4(ip) => v4(ip),
        UrlHost::Ipv6(ip) => match ip.to_ipv4_mapped() {
            Some(mapped) => v4(mapped),
            None => ip.is_loopback() || (0xfc00..0xfe00).contains(&ip.segments()[0]),
        },
    }
}

/// The loopback names Node's strict engines accept over plain http.
fn literal_loopback(url: &Url) -> bool {
    matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
}

/// `isOpenAIAddress`.
pub(super) fn is_openai_address(url: &str) -> bool {
    Url::parse(url).is_ok_and(|url| {
        url.host_str()
            .is_some_and(|host| host == "api.openai.com" || host.ends_with(".api.openai.com"))
            && url.scheme() == "https"
            && url.path().trim_end_matches('/') == "/v1"
    })
}

fn host_under(url: &str, domain: &str) -> bool {
    Url::parse(url).is_ok_and(|url| {
        url.host_str().is_some_and(|host| {
            host == domain
                || host
                    .strip_suffix(domain)
                    .is_some_and(|rest| rest.ends_with('.'))
        })
    })
}

/// Claude behind a gateway: `claude-…`, `anthropic/claude-…`, `us.anthropic.claude-…`.
fn has_no_chat_template(model: &str) -> bool {
    let lower = model.to_ascii_lowercase();
    lower.match_indices("claude").any(|(at, _)| {
        let before = at == 0 || lower[..at].ends_with(['/', '.', ':']);
        before && lower[at + 6..].starts_with(['-', '_', '.'])
    })
}

/// Security: what may be sent a key at all. Plain http only to `plain`; no credentials, query or fragment in the address.
fn checked(url: &str, plain: bool, label: &str) -> Result<Url, String> {
    let parsed = Url::parse(url).map_err(|_| format!("{label}: the API address is not a URL."))?;
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(format!(
            "{label}: an API address with a sign-in, query or fragment is not supported."
        ));
    }
    match parsed.scheme() {
        "https" => Ok(parsed),
        "http" if plain => Ok(parsed),
        _ => Err(format!(
            "{label} requires HTTPS, except for a local test endpoint."
        )),
    }
}

fn text(map: &Map<String, Value>, key: &str) -> Option<String> {
    map.get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// The zod `url`/`model` pair of the engines with a fixed address.
fn fixed(map: &Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match map.get(key) {
        None => Ok(None),
        Some(Value::String(value)) if !value.trim().is_empty() => Ok(Some(value.trim().to_owned())),
        Some(_) => Err(format!("The engine setting {key:?} is not valid.")),
    }
}

fn retry_scale(host: &Host, name: &str) -> f64 {
    match host.env.get(name) {
        None => 1.0,
        Some(raw) => raw.trim().parse::<f64>().unwrap_or(0.0).max(0.0),
    }
}

/// `operatorEnvKey`: under the desktop app these hold the workspace's own keys.
fn operator_key<'a>(host: &'a Host, name: &str) -> Option<&'a String> {
    const STORED: [&str; 5] = [
        "MISTRAL_API_KEY",
        "CEREBRAS_API_KEY",
        "OPENAI_COMPAT_API_KEY",
        "OMB_OPENAI_API_KEY",
        "OMB_OPENROUTER_API_KEY",
    ];
    if host.env.get("OMB_DESKTOP_PARENT").is_some_and(|v| v == "1") && STORED.contains(&name) {
        return None;
    }
    host.env.get(name)
}

/// mmx-cli's own settings file, which MiniMax's driver also reads.
fn mmx(host: &Host) -> (String, String, String) {
    let fallback = (
        String::new(),
        "https://api.minimax.io/v1".to_owned(),
        String::new(),
    );
    let Ok(raw) = std::fs::read_to_string(host.home.join(".mmx").join("config.json")) else {
        return fallback;
    };
    let Ok(Value::Object(map)) = crate::json_input::from_str::<Value>(&raw) else {
        return fallback;
    };
    if ["api_key", "region", "base_url", "default_text_model"]
        .iter()
        .any(|key| map.get(*key).is_some_and(|value| !value.is_string()))
        || map
            .get("region")
            .is_some_and(|region| region != "global" && region != "cn")
    {
        return fallback;
    }
    let trimmed = |key: &str| map.get(key).and_then(Value::as_str).unwrap_or("").trim();
    let url = match trimmed("base_url") {
        "" if map.get("region").is_some_and(|region| region == "cn") => {
            "https://api.minimaxi.com/v1".to_owned()
        }
        "" => fallback.1.clone(),
        base => v1(base),
    };
    (
        trimmed("api_key").to_owned(),
        url,
        trimmed("default_text_model").to_owned(),
    )
}

fn v1(value: &str) -> String {
    let root = value.trim().trim_end_matches('/');
    if root.ends_with("/v1") {
        root.to_owned()
    } else {
        format!("{root}/v1")
    }
}

impl Provider {
    pub fn resolve(host: &Host, engine: Engine, config: &Config) -> Result<Self, String> {
        let map = &config.0;
        let tools = match map.get("tools") {
            None => true,
            Some(Value::Bool(tools)) => *tools,
            Some(_) => return Err("tools must be a boolean".into()),
        };
        let instance = |name: &str| host.instance_env.get(name).cloned();
        let mut provider = Self {
            engine,
            label: "upstream",
            url: String::new(),
            key: String::new(),
            missing_key: String::new(),
            idle: Duration::from_secs(180),
            retry_scale: None,
            reasoning: false,
            replay_field: "reasoning_content",
            include_usage: true,
            nudge: false,
            computer_use: true,
            local: false,
            tools,
            default_model: None,
            windows: &[],
            pin: None,
        };
        match engine {
            Engine::OpenAiCompat => provider.compatible(host, map)?,
            Engine::Grok => {
                provider.label = "xAI";
                provider.url = map
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or("https://api.x.ai/v1")
                    .to_owned();
                checked(
                    &provider.url,
                    on_this_network(&provider.url),
                    provider.label,
                )?;
                let name = map
                    .get("apiKeyEnv")
                    .and_then(Value::as_str)
                    .unwrap_or("XAI_API_KEY");
                provider.key = instance(name)
                    .or_else(|| host.env.get(name).cloned())
                    .unwrap_or_default();
                provider.missing_key =
                    format!("Save an xAI API key in Settings → AI → Providers, or set {name}.");
                provider.idle = Duration::from_secs(120);
                provider.retry_scale = Some(retry_scale(host, "FAKE_GROK_RETRY_SCALE"));
                provider.include_usage = false;
                provider.default_model = Some("grok-4.7".into());
                provider.windows = &[("grok-4.7", 500_000)];
            }
            Engine::MiniMax => {
                provider.label = "MiniMax";
                let (file_key, file_url, file_model) = mmx(host);
                let configured = map
                    .get("url")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|url| !url.is_empty())
                    .map(str::to_owned)
                    .or_else(|| {
                        host.env
                            .get("MINIMAX_BASE_URL")
                            .map(|url| url.trim().to_owned())
                            .filter(|url| !url.is_empty())
                    });
                provider.url = configured.map_or(file_url, |url| v1(&url));
                checked(
                    &provider.url,
                    on_this_network(&provider.url),
                    provider.label,
                )?;
                let set = |value: Option<String>| {
                    value
                        .map(|value| value.trim().to_owned())
                        .filter(|value| !value.is_empty())
                };
                provider.key = set(instance("MINIMAX_API_KEY"))
                    .or_else(|| set(host.env.get("MINIMAX_API_KEY").cloned()))
                    .unwrap_or(file_key);
                provider.missing_key = "no MiniMax key — save one in Settings → AI → Providers, or set MINIMAX_API_KEY".into();
                provider.reasoning = true;
                provider.computer_use = false;
                provider.windows = &[
                    ("MiniMax-M4", 1_000_000),
                    ("MiniMax-M3.1-Flash", 1_000_000),
                    ("MiniMax-M3", 1_000_000),
                    ("MiniMax-M2.7", 204_800),
                    ("MiniMax-M2.7-highspeed", 204_800),
                ];
                provider.default_model = Some(
                    if provider.windows.iter().any(|(id, _)| *id == file_model) {
                        file_model
                    } else {
                        "MiniMax-M3".into()
                    },
                );
            }
            _ => provider.hosted(host, map)?,
        }
        provider.url = if engine == Engine::Grok {
            provider.url
        } else {
            provider.url.trim_end_matches('/').to_owned()
        };
        Ok(provider)
    }

    /// The engines with one fixed address each.
    fn hosted(&mut self, host: &Host, map: &Map<String, Value>) -> Result<(), String> {
        struct Fixed {
            label: &'static str,
            url: &'static str,
            env: &'static str,
            missing: &'static str,
            model: Option<&'static str>,
            windows: &'static [(&'static str, u64)],
        }
        let spec = match self.engine {
            Engine::Groq => Fixed {
                label: "Groq",
                url: "https://api.groq.com/openai/v1",
                env: "GROQ_API_KEY",
                missing: "Save a Groq API key in Settings → AI → Providers, or set GROQ_API_KEY.",
                model: Some("openai/gpt-oss-120b"),
                windows: &[
                    ("openai/gpt-oss-120b", 131_072),
                    ("openai/gpt-oss-20b", 131_072),
                ],
            },
            Engine::Cerebras => Fixed {
                label: "Cerebras",
                url: "https://api.cerebras.ai/v1",
                env: "CEREBRAS_API_KEY",
                missing: "Save a Cerebras API key in Settings → AI → Providers, or set CEREBRAS_API_KEY.",
                model: Some("gpt-oss-120b"),
                windows: &[("gpt-oss-120b", 65_536), ("qwen-3.8-27b", 65_536)],
            },
            Engine::Mistral => Fixed {
                label: "Mistral",
                url: "https://api.mistral.ai/v1",
                env: "MISTRAL_API_KEY",
                missing: "Save a Mistral API key in Settings → AI → Providers, or set MISTRAL_API_KEY.",
                model: Some("mistral-large-latest"),
                windows: &[],
            },
            Engine::Meta => Fixed {
                label: "Meta",
                url: "https://api.meta.ai/v1",
                env: "META_API_KEY",
                missing: "Save a Meta Model API key in Settings → AI → Providers, or set META_API_KEY.",
                model: Some("muse-wonder-1.0"),
                windows: &[
                    ("muse-wonder-1.0", 1_048_576),
                    ("muse-spark-1.3", 1_048_576),
                    ("muse-spark-1.3-contributor", 1_048_576),
                ],
            },
            Engine::ModelGo => Fixed {
                label: "ModelGo",
                url: "https://api.modelgo.ai/v1",
                env: "MODELGO_API_KEY",
                missing: "Save a ModelGo API key in Settings → AI → Providers, or set MODELGO_API_KEY.",
                model: None,
                windows: &[],
            },
            _ => Fixed {
                label: "Greenference",
                url: "https://llm.eu.greenference.com/v1",
                env: "GREENFERENCE_API_KEY",
                missing: "Save a Greenference API key in Settings → AI → Providers, or set GREENFERENCE_API_KEY.",
                model: Some("greenference/glm-5.3-flash"),
                windows: &[
                    ("greenference/glm-5.3-flash", 1_048_576),
                    ("greenference/qwen3.6-27b", 262_144),
                    ("greenference/gemma-4-31b-it", 262_144),
                    ("greenference/glm-4.7-flash", 131_072),
                    ("greenference/qwen3-14b", 41_000),
                ],
            },
        };
        self.label = spec.label;
        self.url = fixed(map, "url")?.map_or_else(
            || spec.url.to_owned(),
            |url| url.trim_end_matches('/').to_owned(),
        );
        let parsed = Url::parse(&self.url)
            .map_err(|_| format!("{}: the API address is not a URL.", spec.label))?;
        checked(&self.url, literal_loopback(&parsed), spec.label)?;
        let instance = host.instance_env.get(spec.env);
        // Security: for these, a workspace key goes only to the engine's own address.
        let workspace = match self.engine {
            Engine::Cerebras | Engine::Mistral => operator_key(host, spec.env),
            _ => host.env.get(spec.env).filter(|_| self.url == spec.url),
        };
        self.key = instance.or(workspace).map_or("", |key| key.trim()).into();
        self.missing_key = spec.missing.into();
        self.windows = spec.windows;
        self.default_model = fixed(map, "model")?.or_else(|| spec.model.map(str::to_owned));
        self.reasoning = self.engine != Engine::Mistral;
        if matches!(self.engine, Engine::Groq | Engine::Cerebras) {
            self.replay_field = "reasoning";
        }
        self.nudge = matches!(
            self.engine,
            Engine::Cerebras | Engine::ModelGo | Engine::Greenference
        );
        if self.engine == Engine::Meta {
            self.idle = Duration::from_secs(600);
        }
        Ok(())
    }

    fn compatible(&mut self, host: &Host, map: &Map<String, Value>) -> Result<(), String> {
        const DEFAULT_ENV: &str = "OPENAI_COMPAT_API_KEY";
        let name = text(map, "apiKeyEnv").unwrap_or_else(|| DEFAULT_ENV.into());
        let own = name == "OMB_OPENAI_API_KEY" || name == "OMB_OPENROUTER_API_KEY";
        let env_url = (!own)
            .then(|| host.env.get("OPENAI_COMPAT_URL"))
            .flatten()
            .filter(|url| !url.is_empty());
        let configured = map.get("url").and_then(Value::as_str);
        let bare = |url: &str| url.trim().trim_end_matches('/').to_owned();
        let inherits = !own
            && configured.is_none_or(|url| {
                url.trim().is_empty() || bare(url) == bare(env_url.map_or(CUT_URL, String::as_str))
            });
        self.url = configured
            .filter(|url| !url.is_empty())
            .map(str::to_owned)
            .or_else(|| env_url.cloned())
            .unwrap_or_else(|| CUT_URL.into())
            .trim_end_matches('/')
            .to_owned();
        let parsed = checked(&self.url, on_this_network(&self.url), "upstream")?;
        let other = name != DEFAULT_ENV;
        self.key = text(map, "key")
            .or_else(|| host.instance_env.get(&name).cloned())
            .or_else(|| {
                (!other)
                    .then(|| host.instance_env.get(DEFAULT_ENV).cloned())
                    .flatten()
            })
            .or_else(|| operator_key(host, &name).cloned())
            .or_else(|| {
                (!other)
                    .then(|| operator_key(host, DEFAULT_ENV).cloned())
                    .flatten()
            })
            .unwrap_or_default();
        self.missing_key = if !other || own {
            "No API key — open Settings → AI → Providers.".into()
        } else {
            format!("no API key — set {name} or add it to the instance config")
        };
        match map.get("catalog").and_then(Value::as_str) {
            Some("ollama") => return Err("Ollama is not supported by this driver yet.".into()),
            None if parsed.port() == Some(11434) => {
                return Err("Ollama is not supported by this driver yet.".into());
            }
            Some("openai" | "lmstudio") | None => {}
            Some(_) => return Err("catalog must be \"openai\", \"lmstudio\" or \"ollama\"".into()),
        }
        let pinned = match map.get("provider") {
            Some(Value::String(pin)) => Some(pin.clone()),
            _ => inherits
                .then(|| host.env.get("OPENAI_COMPAT_PROVIDER").cloned())
                .flatten(),
        };
        self.pin = pinned.filter(|pin| !pin.is_empty());
        let managed = map
            .get("managedModels")
            .and_then(Value::as_array)
            .and_then(|models| models.first())
            .and_then(Value::as_str)
            .map(str::to_owned);
        self.default_model = managed.or_else(|| text(map, "model")).or_else(|| {
            inherits
                .then(|| host.env.get("OPENAI_COMPAT_MODEL").cloned())
                .flatten()
                .filter(|model| !model.is_empty())
        });
        let wait = map
            .get("replyWaitMinutes")
            .map(|value| {
                value
                    .as_u64()
                    .filter(|minutes| (1..=60).contains(minutes))
                    .ok_or("replyWaitMinutes must be a whole number from 1 to 60")
            })
            .transpose()?;
        let idle_ms = host
            .env
            .get("OPENMAUS_OPENAI_COMPAT_IDLE_TIMEOUT_MS")
            .and_then(|raw| raw.trim().parse::<u64>().ok())
            .filter(|ms| (1_000..=2_147_483_647).contains(ms))
            .unwrap_or(180_000);
        self.idle = Duration::from_millis(wait.map_or(idle_ms, |minutes| minutes * 60_000));
        self.local = map.get("local") == Some(&Value::Bool(true)) || on_this_network(&self.url);
        self.retry_scale = Some(retry_scale(host, "FAKE_OPENAI_COMPAT_RETRY_SCALE"));
        self.reasoning = true;
        self.nudge = true;
        Ok(())
    }

    /// The picked thinking level, refused when this driver cannot send it as Node does.
    pub fn check_variant(&self, variant: Option<&str>) -> Result<(), String> {
        if variant.is_some() && self.engine == Engine::OpenAiCompat {
            return Err("A reasoning effort is not supported by this driver yet.".into());
        }
        Ok(())
    }

    /// Models whose tool schemas Node rewrites for Moonshot.
    pub fn refits_schemas(&self, model: &str) -> bool {
        ["moonshot.ai", "moonshot.cn", "kimi.com", "kimi.ai"]
            .iter()
            .any(|domain| host_under(&self.url, domain))
            || (host_under(&self.url, "openrouter.ai")
                && model.to_ascii_lowercase().starts_with("moonshotai/"))
    }

    /// The most tools one request carries; `None` when the provider takes any number.
    pub fn tool_limit(&self) -> Option<usize> {
        let uncounted = ["venice.ai", "minimax.io", "minimaxi.com"]
            .iter()
            .any(|domain| host_under(&self.url, domain));
        (!uncounted).then_some(128)
    }

    pub fn window(&self, model: &str) -> Option<u64> {
        self.windows
            .iter()
            .find(|(id, _)| *id == model)
            .map(|(_, window)| *window)
    }

    /// The engine's own request body, before tools.
    pub fn body(
        &self,
        model: &str,
        messages: &[Value],
        variant: Option<&str>,
        thread: &str,
    ) -> Map<String, Value> {
        let mut body = Map::new();
        body.insert("model".into(), json!(model));
        body.insert("messages".into(), json!(messages));
        body.insert("stream".into(), json!(true));
        match self.engine {
            Engine::MiniMax => {
                body.insert("reasoning_split".into(), json!(true));
                match (model, variant) {
                    ("MiniMax-M4" | "MiniMax-M3.1-Flash", Some(depth))
                        if MINIMAX_DEPTHS.contains(&depth) =>
                    {
                        body.insert("reasoning_effort".into(), json!(depth));
                    }
                    ("MiniMax-M3", Some("off")) => {
                        body.insert("thinking".into(), json!({"type": "disabled"}));
                    }
                    _ => {}
                }
                body.insert("stream_options".into(), json!({"include_usage": true}));
            }
            Engine::OpenAiCompat | Engine::Cerebras | Engine::Meta => {
                body.insert("stream_options".into(), json!({"include_usage": true}));
            }
            _ => {}
        }
        if self.engine != Engine::OpenAiCompat {
            return body;
        }
        let router = host_under(&self.url, "openrouter.ai");
        if let Some(pin) = self.pin.as_ref().filter(|_| router) {
            body.insert(
                "provider".into(),
                json!({"order": [pin], "allow_fallbacks": false}),
            );
        }
        if router && model.to_ascii_lowercase().starts_with("anthropic/") {
            body.insert("cache_control".into(), json!({"type": "ephemeral"}));
            body.insert("session_id".into(), json!(thread));
        }
        if on_this_network(&self.url) && !has_no_chat_template(model) {
            body.insert(
                "chat_template_kwargs".into(),
                json!({"preserve_thinking": true}),
            );
        }
        body
    }

    /// The switch that turns reasoning off where tools need that.
    pub fn reasoning_off(&self, model: &str, body: &mut Map<String, Value>) {
        match self.engine {
            Engine::MiniMax => {
                if model == "MiniMax-M3" {
                    body.insert("thinking".into(), json!({"type": "disabled"}));
                }
            }
            _ => {
                body.insert("reasoning_effort".into(), json!("none"));
            }
        }
    }

    /// A refusal this provider words itself.
    pub fn plain_refusal(&self, status: u16, body: &str) -> Option<&'static str> {
        if self.engine != Engine::ModelGo {
            return None;
        }
        if status == 402 && body.contains("billing_insufficient") {
            Some(
                "Your ModelGo balance has run out, so billing stopped this request. Top up in the ModelGo console, then run it again.",
            )
        } else if status == 403 && body.contains("first_recharge_required") {
            Some(
                "ModelGo's free models need a first top-up on your account. Top up in the ModelGo console, then run it again.",
            )
        } else if status == 400
            && (body.contains("model_protocol_not_offered")
                || body.contains("does not offer this inbound protocol"))
        {
            Some(
                "ModelGo does not offer this model for chat: it makes images, video or speech. Pick a chat model for this bot in the model menu under the message box.",
            )
        } else {
            None
        }
    }
}
