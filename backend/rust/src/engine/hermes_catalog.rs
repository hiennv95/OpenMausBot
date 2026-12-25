use super::claude_invocation::Entries;
use super::local_hosts::{Listing, host_base_url, merge};
use super::probe_process::ProbeProcess;
use super::startup_catalog::ModelCatalog;
use crate::{js_data, json_input};
use saphyr_parser::{Event, Parser, ScalarStyle};
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

const MAX_DEPTH: usize = 32;
const MAX_NODES: usize = 32_768;
const HOSTED_KEYS: [&str; 4] = [
    "OPENROUTER_API_KEY",
    "GLM_API_KEY",
    "ZAI_API_KEY",
    "Z_AI_API_KEY",
];
const LOCAL_PROVIDERS: [&str; 5] = ["custom", "lmstudio", "ollama", "vllm", "llamacpp"];
const PROBED_PROVIDERS: [&str; 2] = ["ollama", "lmstudio"];

/// The text is not something this reader can tell from Hermes' own parser, so the read is left to Node's reading.
#[derive(Debug)]
pub struct Unreadable;

fn hermes_home(env: &Entries<String>) -> Option<PathBuf> {
    let set = |name| env.get(name).filter(|value| !value.is_empty());
    set("HERMES_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(Path::new(set("HOME").or_else(|| set("USERPROFILE"))?).join(".hermes")))
}

fn is_number(text: &str) -> bool {
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    let (mantissa, exponent) = unsigned
        .split_once(['e', 'E'])
        .map_or((unsigned, None), |(mantissa, exponent)| {
            (mantissa, Some(exponent))
        });
    let decimal = match mantissa.split_once('.') {
        Some((whole, fraction)) => {
            (digits(whole) && fraction.bytes().all(|byte| byte.is_ascii_digit()))
                || (whole.is_empty() && digits(fraction))
        }
        None => digits(mantissa),
    } && exponent
        .is_none_or(|exponent| digits(exponent.strip_prefix(['+', '-']).unwrap_or(exponent)));
    let radix = |prefix, valid: fn(&u8) -> bool| {
        text.strip_prefix(prefix)
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|byte| valid(&byte)))
    };
    decimal
        || radix("0o", |byte| (b'0'..=b'7').contains(byte))
        || radix("0x", u8::is_ascii_hexdigit)
        || matches!(unsigned, ".inf" | ".Inf" | ".INF")
        || matches!(text, ".nan" | ".NaN" | ".NAN")
}

/// A scalar as the YAML 1.2 core schema types it; a number's value is not needed, only that it is not text.
fn yaml_scalar(text: String, style: ScalarStyle) -> Value {
    if style != ScalarStyle::Plain {
        return Value::String(text);
    }
    match text.as_str() {
        "" | "~" | "null" | "Null" | "NULL" => Value::Null,
        "true" | "True" | "TRUE" => Value::Bool(true),
        "false" | "False" | "FALSE" => Value::Bool(false),
        _ if is_number(&text) => json!(1),
        _ => Value::String(text),
    }
}

fn next<'i, I: saphyr_parser::Input>(parser: &mut Parser<'i, I>) -> Result<Event<'i>, Unreadable> {
    parser
        .next_event()
        .and_then(Result::ok)
        .map(|(event, _)| event)
        .ok_or(Unreadable)
}

fn node<'i, I: saphyr_parser::Input>(
    parser: &mut Parser<'i, I>,
    depth: usize,
    budget: &mut usize,
) -> Result<Value, Unreadable> {
    if depth > MAX_DEPTH || *budget == 0 {
        return Err(Unreadable);
    }
    *budget -= 1;
    match next(parser)? {
        Event::Scalar(text, style, 0, None) => Ok(yaml_scalar(text.into_owned(), style)),
        Event::SequenceStart(0, None) => {
            let mut values = Vec::new();
            while !matches!(parser.peek(), Some(Ok((Event::SequenceEnd, _)))) {
                values.push(node(parser, depth + 1, budget)?);
            }
            next(parser)?;
            Ok(Value::Array(values))
        }
        Event::MappingStart(0, None) => {
            let mut values = Map::new();
            while !matches!(parser.peek(), Some(Ok((Event::MappingEnd, _)))) {
                let Event::Scalar(key, _, 0, None) = next(parser)? else {
                    return Err(Unreadable);
                };
                if values.contains_key(key.as_ref()) {
                    return Err(Unreadable);
                }
                values.insert(key.into_owned(), node(parser, depth + 1, budget)?);
            }
            next(parser)?;
            Ok(Value::Object(values))
        }
        _ => Err(Unreadable),
    }
}

/// A single YAML document with no anchor, alias or tag. An empty one is null.
pub fn yaml(text: &str) -> Result<Value, Unreadable> {
    if text.starts_with('\u{feff}') {
        return Err(Unreadable);
    }
    let mut parser = Parser::new_from_str(text);
    let mut budget = MAX_NODES;
    if !matches!(next(&mut parser)?, Event::StreamStart) {
        return Err(Unreadable);
    }
    match next(&mut parser)? {
        Event::StreamEnd => Ok(Value::Null),
        Event::DocumentStart(_) => {
            let value = node(&mut parser, 0, &mut budget)?;
            if !matches!(next(&mut parser)?, Event::DocumentEnd)
                || !matches!(next(&mut parser)?, Event::StreamEnd)
            {
                return Err(Unreadable);
            }
            Ok(value)
        }
        _ => Err(Unreadable),
    }
}

fn text(value: &Value) -> String {
    value
        .as_str()
        .map(js_data::trim)
        .unwrap_or_default()
        .to_owned()
}

fn is_map(value: &Value) -> bool {
    value.is_object()
}

/// The model and provider Hermes' config names as its default, in the forms Hermes accepts.
pub fn config_default(config: &Value) -> Option<(String, String)> {
    if !is_map(config) {
        return None;
    }
    let root_provider = text(&config["provider"]);
    if let Some(model) = config["model"].as_str() {
        let model = js_data::trim(model);
        return (!model.is_empty()).then(|| (model.to_owned(), root_provider));
    }
    let model = &config["model"];
    if !is_map(model) {
        return None;
    }
    let outer = Some(text(&model["provider"]))
        .filter(|provider| !provider.is_empty())
        .unwrap_or(root_provider);
    for key in ["default", "model", "name"] {
        let candidate = &model[key];
        let scalar = text(candidate);
        if !scalar.is_empty() {
            return Some((scalar, outer.clone()));
        }
        if !is_map(candidate) {
            continue;
        }
        let nested = Some(text(&candidate["model"]))
            .filter(|model| !model.is_empty())
            .unwrap_or_else(|| text(&candidate["default"]));
        if nested.is_empty() {
            continue;
        }
        let provider = if outer.is_empty() || outer == "auto" {
            Some(text(&candidate["provider"]))
                .filter(|provider| !provider.is_empty())
                .unwrap_or_else(|| outer.clone())
        } else {
            outer.clone()
        };
        return Some((nested, provider));
    }
    None
}

/// Whether the model servers Hermes is set up for are the ones this computer is probed for, so that it needs no
/// default entry of its own.
pub fn uses_probed_provider(config: &Value) -> bool {
    let Some((_, provider)) = config_default(config) else {
        return false;
    };
    let provider = provider.to_lowercase();
    let Some(probed) = PROBED_PROVIDERS
        .contains(&provider.as_str())
        .then(|| host_base_url(&provider))
        .flatten()
    else {
        return false;
    };
    let base_url = [
        text(&config["model"]["base_url"]),
        text(&config["providers"][&provider]["base_url"]),
        text(&config["base_url"]),
    ]
    .into_iter()
    .find(|url| !url.is_empty());
    let Some(base_url) = base_url else {
        return true;
    };
    let (Ok(configured), Ok(probed)) = (url::Url::parse(&base_url), url::Url::parse(&probed))
    else {
        return false;
    };
    matches!(configured.host_str(), Some("127.0.0.1" | "localhost"))
        && configured.scheme() == probed.scheme()
        && configured.port() == probed.port()
}

/// What `splitCliString` makes of a command line: words, with quotes grouping.
pub fn words(command: &str) -> Vec<String> {
    let (mut words, mut word, mut quote) = (Vec::new(), String::new(), None);
    for character in js_data::trim(command).chars() {
        match (quote, character) {
            (Some(open), _) if character == open => quote = None,
            (Some(_), _) => word.push(character),
            (None, '"' | '\'') => quote = Some(character),
            (None, _) if js_data::is_whitespace(character) => {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
            }
            (None, _) => word.push(character),
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

/// A runnable file for the command's first word, so the default entry never points at a directory or a file that
/// cannot start.
fn installed(cli: &str, env: &Entries<String>) -> bool {
    let command = js_data::trim(cli);
    let head = if command.contains(' ') && Path::new(command).exists() {
        command.to_owned()
    } else {
        words(command).into_iter().next().unwrap_or_default()
    };
    if head.is_empty() || head.contains(['\n', '\r']) {
        return false;
    }
    let mut found = Vec::new();
    let drive =
        head.starts_with(|letter: char| letter.is_ascii_alphabetic()) && head[1..].starts_with(':');
    if head.contains(['/', '\\']) || drive {
        found.push(PathBuf::from(&head));
    } else {
        for directory in env.get("PATH").map_or("", String::as_str).split(':') {
            let path = Path::new(directory).join(&head);
            if !directory.is_empty() && path.exists() {
                found.push(path);
            }
        }
    }
    found.iter().any(|path| {
        path.metadata().is_ok_and(|metadata| metadata.is_file())
            && rustix::fs::access(path, rustix::fs::Access::EXEC_OK).is_ok()
    })
}

/// Whether a `.env` text gives `name` a value; a commented line or an empty value gives none.
fn dotenv_sets(text: &str, name: &str) -> bool {
    let blank = [' ', '\t'];
    let Some(value) = text.split(['\r', '\n']).find_map(|line| {
        let line = line.trim_start_matches(blank);
        let line = line
            .strip_prefix("export")
            .filter(|rest| rest.starts_with(blank))
            .map_or(line, |rest| rest.trim_start_matches(blank));
        line.strip_prefix(name)?
            .trim_start_matches(blank)
            .strip_prefix('=')
    }) else {
        return false;
    };
    let value = js_data::trim(value);
    let Some(quote) = value
        .chars()
        .next()
        .filter(|first| matches!(first, '"' | '\''))
    else {
        return !value.is_empty() && !value.starts_with('#');
    };
    value[1..].split_once(quote).is_some_and(|(inner, rest)| {
        let rest = js_data::trim(rest);
        !js_data::trim(inner).is_empty() && (rest.is_empty() || rest.starts_with('#'))
    })
}

fn config_option(model: &str) -> Map<String, Value> {
    let label = if model.is_empty() {
        "Hermes default (config)".to_owned()
    } else {
        format!("{model} (Hermes config)")
    };
    Map::from_iter([
        ("id".to_owned(), json!("hermes-default")),
        ("label".to_owned(), json!(label)),
        ("custom".to_owned(), json!(true)),
    ])
}

const ACP_TIMEOUT_ENV: &str = "HERMES_ACP_MODELS_TIMEOUT_MS";
const ACP_DEFAULT_TIMEOUT: Duration = Duration::from_millis(15_000);

fn acp_timeout(env: &Entries<String>) -> Duration {
    env.get(ACP_TIMEOUT_ENV)
        .map(|raw| js_data::number(raw))
        .filter(|millis| millis.fract() == 0.0 && (1.0..=2_147_483_647.0).contains(millis))
        .map_or(ACP_DEFAULT_TIMEOUT, |millis| {
            Duration::from_millis(millis as u64)
        })
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null | Value::Bool(false)) => false,
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Number(number)) => number.as_f64().is_some_and(|number| number != 0.0),
        Some(_) => true,
    }
}

fn request(id: u8, method: &str, params: Value) -> String {
    format!(
        "{}\n",
        json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
    )
}

/// The models Hermes announces on `session/new`, as `hermes acp` speaks it over stdio; none when it fails or is
/// silent for the whole timeout.
async fn acp_models(cli: &str, env: &Entries<String>) -> Vec<Map<String, Value>> {
    let command = js_data::trim(cli);
    let mut words = if command.contains(' ') && Path::new(command).exists() {
        vec![command.to_owned()]
    } else {
        words(command)
    };
    if words.is_empty() {
        return Vec::new();
    }
    let program = words.remove(0);
    let Ok(mut probe) = ProbeProcess::spawn(
        Command::new(program)
            .args(words)
            .arg("acp")
            .env_clear()
            .envs(env.iter())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null()),
    ) else {
        return Vec::new();
    };
    let (Some(mut stdin), Some(stdout)) = (probe.take_stdin(), probe.take_stdout()) else {
        return Vec::new();
    };
    let cwd = ["HOME", "USERPROFILE"]
        .iter()
        .find_map(|name| env.get(name).filter(|value| !value.is_empty()).cloned())
        .or_else(|| std::env::home_dir().map(|home| home.to_string_lossy().into_owned()))
        .unwrap_or_default();
    let exchange = async {
        let initialize = request(
            1,
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientCapabilities": {"fs": {"readTextFile": false, "writeTextFile": false}},
            }),
        );
        stdin.write_all(initialize.as_bytes()).await.ok()?;
        let mut lines = BufReader::new(stdout).split(b'\n');
        while let Some(line) = lines.next_segment().await.ok()? {
            let Ok(message) = json_input::from_slice::<Value>(&line) else {
                continue;
            };
            match message.get("id").and_then(Value::as_u64) {
                Some(1) => {
                    if !truthy(message.get("result")) {
                        return None;
                    }
                    let new = request(2, "session/new", json!({"cwd": cwd, "mcpServers": []}));
                    stdin.write_all(new.as_bytes()).await.ok()?;
                }
                Some(2) => {
                    let listed = message
                        .pointer("/result/models/availableModels")
                        .and_then(Value::as_array)
                        .map_or(&[][..], Vec::as_slice);
                    return Some(
                        listed
                            .iter()
                            .filter_map(|model| {
                                let id =
                                    model.get("modelId")?.as_str().filter(|id| !id.is_empty())?;
                                let label = model
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .map(js_data::trim)
                                    .filter(|name| !name.is_empty())
                                    .unwrap_or(id);
                                Some(Map::from_iter([
                                    ("id".to_owned(), json!(id)),
                                    ("label".to_owned(), json!(label)),
                                    ("custom".to_owned(), json!(true)),
                                ]))
                            })
                            .collect(),
                    );
                }
                _ => {}
            }
        }
        None
    };
    let models = tokio::time::timeout(acp_timeout(env), exchange).await;
    let _ = probe.finish().await;
    models.ok().flatten().unwrap_or_default()
}

/// The config, and the model of the hosted provider account it or a key beside it names, whose list only `hermes acp`
/// gives. `None` where the config cannot be read here.
fn account(env: &Entries<String>) -> Option<(Value, Option<String>)> {
    let home = hermes_home(env)?;
    let config = match std::fs::read(home.join("config.yaml")) {
        Ok(bytes) => yaml(&String::from_utf8_lossy(&bytes)).ok()?,
        Err(_) => Value::Null,
    };
    let default = config_default(&config);
    let local = default.as_ref().is_some_and(|(_, provider)| {
        let provider = provider.to_lowercase();
        LOCAL_PROVIDERS.contains(&provider.as_str()) || provider.starts_with("custom:")
    });
    let hosted = !local && {
        let secrets = std::fs::read(home.join(".env")).unwrap_or_default();
        let secrets = String::from_utf8_lossy(&secrets);
        default.is_some() || HOSTED_KEYS.iter().any(|name| dotenv_sets(&secrets, name))
    };
    let model = hosted.then(|| default.map(|(model, _)| model).unwrap_or_default());
    Some((config, model))
}

/// Whether the read starts `hermes acp`.
pub fn runs_acp(env: &Entries<String>) -> bool {
    account(env).is_some_and(|(_, model)| model.is_some())
}

/// Hermes' model list: the model its provider account is set to, the models `hermes acp` announces, the local
/// model servers, else Hermes' own default entry. `None` only where the list is empty.
pub async fn refresh(cli: &str, env: &Entries<String>) -> Option<ModelCatalog> {
    let (config, model) = account(env)?;
    let mut options = Vec::new();
    if let Some(model) = model {
        options.push(config_option(&model));
        options.extend(acp_models(cli, env).await);
    }
    options.extend(
        merge(
            Listing {
                default: String::new(),
                options: Vec::new(),
            },
            env,
        )
        .await
        .options,
    );
    let mut seen = HashSet::new();
    options.retain(|option| seen.insert(option["id"].as_str().unwrap_or_default().to_owned()));
    if options.is_empty() && !uses_probed_provider(&config) && installed(cli, env) {
        options.push(config_option(""));
    }
    ModelCatalog::from_value(json!({
        "default": options.first().and_then(|option| option["id"].as_str()).unwrap_or_default(),
        "options": options,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn plain_scalars_are_typed_like_the_core_schema() {
        for (text, number) in [
            ("5", true),
            ("-5", true),
            ("1.", true),
            (".5", true),
            ("1e5", true),
            ("0x1F", true),
            ("0o17", true),
            (".inf", true),
            ("-.Inf", true),
            (".NaN", true),
            ("1.2.3", false),
            (".", false),
            ("e5", false),
            ("0b1", false),
            ("gpt-4", false),
            ("1_000", false),
            ("-0x1", false),
            ("+.nan", false),
        ] {
            assert_eq!(is_number(text), number, "{text}");
        }
        assert_eq!(yaml("a: '5'\n").unwrap()["a"], json!("5"));
        assert!(yaml("a: 5\n").unwrap()["a"].is_number());
    }

    #[test]
    fn what_hermes_reads_differently_is_left_alone() {
        for text in [
            "a: &x 1\nb: *x\n",
            "a: !!str 1\n",
            "a: 1\na: 2\n",
            "---\na: 1\n---\nb: 2\n",
            "a: [1,\n",
            "\u{feff}a: 1\n",
        ] {
            assert!(yaml(text).is_err(), "{text:?}");
        }
        assert_eq!(yaml("").unwrap(), Value::Null);
    }

    #[test]
    fn a_hosted_key_counts_only_with_a_value() {
        for (text, set) in [
            ("KEY=sk", true),
            ("A=1\r\n export\tKEY = 'sk' # mine\r\n", true),
            ("KEY=sk # mine", true),
            ("# KEY=sk", false),
            ("KEY=", false),
            ("KEY= # none", false),
            ("KEY=\"\"", false),
            ("KEY='sk", false),
            ("KEY='sk' x", false),
            ("KEY=\nKEY=sk", false),
            ("KEY_TWO=sk", false),
            ("MY_KEY=sk", false),
            ("exportKEY=sk", false),
        ] {
            assert_eq!(dotenv_sets(text, "KEY"), set, "{text:?}");
        }
    }

    #[test]
    fn a_command_line_splits_into_words() {
        assert_eq!(
            words("  wsl  'my hermes' \"a b\" c"),
            ["wsl", "my hermes", "a b", "c"]
        );
        assert_eq!(words("\"unclosed word"), ["unclosed word"]);
    }

    proptest! {
        #[test]
        fn a_config_never_panics_the_reader(text in "[ -~\\n\\t]{0,120}|\\PC{0,60}") {
            if let Ok(config) = yaml(&text) {
                let _ = config_default(&config);
                let _ = uses_probed_provider(&config);
            }
            let _ = words(&text);
        }
    }
}
