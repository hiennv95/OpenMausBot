use super::claude_invocation::Entries;
use super::local_hosts::{Listing, merge};
use super::pi_catalog::Refreshed;
use super::probe_process::ProbeProcess;
use super::startup_catalog::ModelCatalog;
use crate::{js_data, json_input};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

/// Node's `execFile` default `maxBuffer`, for each of stdout and stderr.
const MAX_OUTPUT: u64 = 1024 * 1024;
const DEFAULT_MARK: &str = " (default)";
const INJECT_ID_PREFIX: &str = "custom:openmausbot-";

/// What Node sets on an ACP engine's process while usage data is off (`server/privacy.ts`).
const TELEMETRY_OPT_OUT: [(&str, &str); 4] = [
    ("GEMINI_TELEMETRY_ENABLED", "false"),
    ("QWEN_TELEMETRY_ENABLED", "false"),
    ("QWEN_USAGE_STATISTICS_ENABLED", "false"),
    ("KIMI_DISABLE_TELEMETRY", "1"),
];

/// The curated slice Node lists for a CLI whose `droid exec --help` names no models.
const CURATED: [(&str, &str); 10] = [
    ("auto", "Auto (Factory picks)"),
    ("claude-opus-5", "Claude Opus 5"),
    ("claude-sonnet-5", "Claude Sonnet 5"),
    ("claude-haiku-4-5-20251001", "Claude Haiku 4.5"),
    ("gpt-5.6-sol", "GPT-5.6 Sol"),
    ("gpt-5.6-terra", "GPT-5.6 Terra"),
    ("gemini-3.1-pro-preview", "Gemini 3.1 Pro"),
    ("glm-5.2", "GLM 5.2"),
    ("kimi-k3", "Kimi K3"),
    ("grok-4.6", "Grok 4.6"),
];

fn curated() -> Listing {
    Listing {
        default: "claude-opus-5".to_owned(),
        options: CURATED
            .iter()
            .map(|(id, label)| option(json!(id), json!(label)))
            .collect(),
    }
}

fn option(id: Value, label: Value) -> Map<String, Value> {
    Map::from_iter([("id".to_owned(), id), ("label".to_owned(), label)])
}

/// Whether Node's `usageDataOn` is true: the person's choice, unless the server's environment or Off the grid says no.
pub fn usage_data_on(config: &Value, host: &Entries<String>) -> bool {
    let setting = |name: &str| {
        host.get(name)
            .map(|value| js_data::trim(value).to_lowercase())
    };
    let off = |value: &str| matches!(value, "0" | "false" | "off" | "no");
    let forced = setting("OMB_TELEMETRY").is_some_and(|value| off(&value))
        || setting("DO_NOT_TRACK").is_some_and(|value| !value.is_empty() && !off(&value));
    let grid = setting("OMB_OFF_THE_GRID")
        .is_some_and(|value| matches!(value.as_str(), "1" | "true" | "on" | "yes"))
        || config["privacy"]["offTheGrid"] == true;
    !grid && !forced && config["privacy"]["usageData"] != false
}

/// The environment Node gives Droid's process: the server's, without credentials but Droid's own key, and the
/// telemetry opt-outs while usage data is off.
pub fn child_env(
    env: &Entries<String>,
    host_key: Option<String>,
    usage_data: bool,
) -> Entries<String> {
    let mut env = env.clone();
    if let Some(key) = host_key {
        env.set("FACTORY_API_KEY", key);
    }
    if !usage_data {
        for (name, value) in TELEMETRY_OPT_OUT {
            env.set(name, value.to_owned());
        }
    }
    env
}

fn home(env: &Entries<String>) -> Option<&String> {
    ["FACTORY_HOME_OVERRIDE", "HOME", "USERPROFILE"]
        .iter()
        .find_map(|name| env.get(name).filter(|value| !value.is_empty()))
}

fn settings_path(env: &Entries<String>) -> Option<PathBuf> {
    Some(Path::new(home(env)?).join(".factory/settings.json"))
}

/// Droid's models and those of the model servers on this computer, over `saved` when Droid gives none.
/// `cli` is `None` when Droid is not installed.
pub async fn refresh(
    cli: Option<&Path>,
    env: &Entries<String>,
    saved: Option<&ModelCatalog>,
    deadline: Duration,
    cancel: impl Future<Output = ()>,
) -> io::Result<Option<Refreshed>> {
    let work = async {
        let listed = match cli {
            Some(cli) => read(cli, env, deadline).await,
            None => None,
        };
        let confirmed = listed.is_some();
        let listing = listed.unwrap_or_else(|| {
            saved.map_or_else(curated, |saved| Listing {
                default: saved.default.clone(),
                options: saved.options().to_vec(),
            })
        });
        ModelCatalog::from_value(json!({"default": listing.default, "options": listing.options}))
            .map(|catalog| Refreshed { catalog, confirmed })
    };
    tokio::select! {
        biased;
        () = cancel => Err(io::ErrorKind::Interrupted.into()),
        refreshed = work => Ok(refreshed),
    }
}

/// `None` when the CLI or `settings.json` cannot answer.
async fn read(cli: &Path, env: &Entries<String>, deadline: Duration) -> Option<Listing> {
    let text = help(cli, env, deadline).await.ok()?;
    let built_in = parse_help(&text).unwrap_or_else(curated);
    let listing = with_settings(built_in, env)?;
    Some(merge(listing, env).await)
}

async fn help(cli: &Path, env: &Entries<String>, deadline: Duration) -> io::Result<String> {
    let mut probe = ProbeProcess::spawn(
        Command::new(cli)
            .args(["exec", "--help"])
            .env_clear()
            .envs(env.iter())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    )?;
    let _stdin = probe.take_stdin();
    let stdout = probe.take_stdout().expect("piped Droid stdout");
    let stderr = probe.take_stderr().expect("piped Droid stderr");
    let result = tokio::time::timeout(deadline, async {
        let (stdout, _, exit) =
            tokio::try_join!(capped(stdout), capped(stderr), probe.cleanup_on_exit())?;
        if exit.code != Some(0) {
            return Err(io::Error::other("Droid exited with an error"));
        }
        Ok(String::from_utf8_lossy(&stdout).into_owned())
    })
    .await;
    probe.finish().await?;
    result?
}

async fn capped(output: impl AsyncRead + Unpin) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    output.take(MAX_OUTPUT + 1).read_to_end(&mut bytes).await?;
    if bytes.len() as u64 > MAX_OUTPUT {
        return Err(io::Error::other("Droid printed too much"));
    }
    Ok(bytes)
}

fn is_line_terminator(character: char) -> bool {
    matches!(character, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

fn lines(text: &str) -> Vec<&str> {
    let mut lines: Vec<&str> = text.split('\n').collect();
    let last = lines.len() - 1;
    for line in &mut lines[..last] {
        *line = line.strip_suffix('\r').unwrap_or(line);
    }
    lines
}

/// The non-blank lines under `heading`, up to the next line that does not start with whitespace.
fn section<'a>(lines: &[&'a str], heading: &str) -> Vec<&'a str> {
    let Some(start) = lines.iter().position(|line| js_data::trim(line) == heading) else {
        return Vec::new();
    };
    let end = lines[start + 1..]
        .iter()
        .position(|line| {
            !js_data::trim(line).is_empty() && !line.starts_with(js_data::is_whitespace)
        })
        .map_or(lines.len(), |end| start + 1 + end);
    lines[start + 1..end]
        .iter()
        .copied()
        .filter(|line| !js_data::trim(line).is_empty())
        .collect()
}

/// `: supports reasoning: Yes; supported: [low, high]` after a model's name: whether it reasons, and the efforts.
fn reasoning(rest: &str) -> Option<(bool, &str)> {
    fn skip(text: &str) -> &str {
        text.trim_start_matches(js_data::is_whitespace)
    }
    let rest = rest.strip_prefix(':')?;
    let spaced = skip(rest);
    if spaced.len() == rest.len() {
        return None;
    }
    let rest = skip(spaced.strip_prefix("supports reasoning:")?);
    let (yes, rest) = match rest.strip_prefix("Yes") {
        Some(rest) => (true, rest),
        None => (false, rest.strip_prefix("No")?),
    };
    let rest = skip(rest.strip_prefix(';')?);
    let rest = skip(rest.strip_prefix("supported:")?);
    let rest = rest.strip_prefix('[')?;
    Some((yes, &rest[..rest.find(']')?]))
}

/// `- <name>: supports reasoning: Yes; supported: [...]`, the name as short as the rest allows.
fn details_row(line: &str) -> Option<(&str, bool, &str)> {
    let rest = line
        .trim_start_matches(js_data::is_whitespace)
        .strip_prefix('-')?;
    let name = rest.trim_start_matches(js_data::is_whitespace);
    let gap = &rest[..rest.len() - name.len()];
    for (end, character) in name.char_indices() {
        if is_line_terminator(character) {
            break;
        }
        let end = end + character.len_utf8();
        if name[end..].starts_with(':')
            && let Some((yes, efforts)) = reasoning(&name[end..])
        {
            return Some((&name[..end], yes, efforts));
        }
    }
    // The name may be the last whitespace character before a colon.
    let last = gap
        .chars()
        .next_back()
        .filter(|last| gap.len() > last.len_utf8())?;
    (!is_line_terminator(last))
        .then(|| reasoning(name))
        .flatten()
        .map(|(yes, efforts)| (&gap[gap.len() - last.len_utf8()..], yes, efforts))
}

/// `<id>  <name>`, the id a run of non-whitespace and two or more whitespace characters before the name.
fn model_row(line: &str) -> Option<(&str, &str)> {
    let rest = line.trim_start_matches(js_data::is_whitespace);
    if rest.len() == line.len() {
        return None;
    }
    let id_end = rest.find(js_data::is_whitespace)?;
    let (id, after) = rest.split_at(id_end);
    let name = after.trim_start_matches(js_data::is_whitespace);
    let gap = &after[..after.len() - name.len()];
    if gap.chars().count() < 2 {
        return None;
    }
    if name.is_empty() {
        // Only whitespace follows: the name is one of its characters.
        return gap
            .char_indices()
            .skip(2)
            .filter(|(_, character)| !is_line_terminator(*character))
            .last()
            .map(|(at, character)| (id, &gap[at..at + character.len_utf8()]));
    }
    let name = name.trim_end_matches(js_data::is_whitespace);
    (!name.chars().any(is_line_terminator)).then_some((id, name))
}

fn effort_label(id: &str) -> String {
    if id == "xhigh" {
        return "Extra high".to_owned();
    }
    let mut characters = id.chars();
    characters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(characters).collect()
    })
}

/// The catalog `droid exec --help` lists, or `None` when the text has no model list.
pub fn parse_help(text: &str) -> Option<Listing> {
    let lines = lines(text);
    let mut efforts: HashMap<&str, Vec<Value>> = HashMap::new();
    for line in section(&lines, "Model details:") {
        let Some((name, true, values)) = details_row(line) else {
            continue;
        };
        efforts.insert(
            name,
            values
                .split(',')
                .map(js_data::trim)
                .filter(|value| !value.is_empty())
                .map(|id| json!({"id": id, "label": effort_label(id)}))
                .collect(),
        );
    }
    let mut fallback = None;
    let mut options: Vec<Map<String, Value>> = Vec::new();
    for line in section(&lines, "Available Models:") {
        let Some((id, name)) = model_row(line) else {
            continue;
        };
        if options.iter().any(|option| option["id"] == id) {
            continue;
        }
        let label = name.strip_suffix(DEFAULT_MARK);
        if label.is_some() {
            fallback = Some(id);
        }
        let label = label.unwrap_or(name);
        let mut option = option(json!(id), json!(label));
        if let Some(variants) = efforts.get(label).filter(|variants| !variants.is_empty()) {
            option.insert("variants".to_owned(), json!(variants));
        }
        options.push(option);
    }
    Some(Listing {
        default: fallback.or(options.first()?["id"].as_str())?.to_owned(),
        options,
    })
}

/// JavaScript's truthiness.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// JavaScript's `String(value)`.
fn js_string(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(value) => value.to_string(),
        Value::Number(number) => match number.as_f64() {
            Some(float) if number.is_f64() && float != 0.0 => {
                let magnitude = float.abs();
                if (1e-6..1e21).contains(&magnitude) {
                    float.to_string()
                } else {
                    format!("{float:e}").replace("e", "e+").replace("e+-", "e-")
                }
            }
            Some(0.0) => "0".to_owned(),
            _ => number.to_string(),
        },
        Value::String(text) => text.clone(),
        Value::Array(items) => items.iter().map(js_string).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".to_owned(),
    }
}

/// Droid's own models after `settings.json`: the custom models first, the favorites ahead, its default model.
/// `None` where Node's merge throws, so the saved list stays.
fn with_settings(built_in: Listing, env: &Entries<String>) -> Option<Listing> {
    match settings_path(env).map(std::fs::read) {
        None => Some(built_in),
        Some(Err(error)) if error.kind() == io::ErrorKind::NotFound => Some(built_in),
        Some(read) => apply_settings(built_in, &read.ok()?),
    }
}

/// `built_in` after the text of Droid's `settings.json`; `None` where Node's merge throws.
pub fn apply_settings(built_in: Listing, settings: &[u8]) -> Option<Listing> {
    let settings: Value =
        json_input::from_slice(String::from_utf8_lossy(settings).as_bytes()).ok()?;
    if settings.is_null() {
        return None;
    }
    let mut custom: Vec<Map<String, Value>> = Vec::new();
    match &settings["customModels"] {
        Value::Null => {}
        Value::Array(models) => {
            for model in models {
                if model.is_null() {
                    return None;
                }
                let own = &model["id"];
                match own {
                    Value::Null => {}
                    Value::String(id) if id.starts_with(INJECT_ID_PREFIX) => continue,
                    Value::String(_) => {}
                    _ => return None,
                }
                let id = if truthy(own) {
                    own.clone()
                } else if truthy(&model["model"]) {
                    json!(format!("custom:{}", js_string(&model["model"])))
                } else {
                    continue;
                };
                let label = [&model["displayName"], &model["model"]]
                    .into_iter()
                    .find(|label| truthy(label))
                    .unwrap_or(&id)
                    .clone();
                let mut row = option(id, label);
                row.insert("custom".to_owned(), json!(true));
                custom.push(row);
            }
        }
        _ => return None,
    }
    let favorites: HashMap<&str, usize> = match &settings["modelFavorites"] {
        Value::Null => HashMap::new(),
        Value::Array(ids) => ids
            .iter()
            .enumerate()
            .filter_map(|(rank, id)| Some((id.as_str()?, rank)))
            .collect(),
        _ => return None,
    };
    let mut options = custom.clone();
    options.extend(
        built_in
            .options
            .iter()
            .filter(|option| !custom.iter().any(|row| row["id"] == option["id"]))
            .cloned(),
    );
    let rank = |option: &Map<String, Value>| {
        option["id"]
            .as_str()
            .and_then(|id| favorites.get(id))
            .copied()
            .unwrap_or(usize::MAX)
    };
    options.sort_by_key(rank);
    let configured = settings["sessionDefaultSettings"]["model"].as_str();
    let default = configured
        .filter(|configured| {
            !configured.is_empty() && options.iter().any(|option| option["id"] == *configured)
        })
        .or_else(|| options.first().and_then(|option| option["id"].as_str()))
        .unwrap_or(&built_in.default)
        .to_owned();
    Some(Listing { default, options })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> Entries<String> {
        let mut env = Entries::default();
        for (name, value) in pairs {
            env.set(*name, (*value).to_owned());
        }
        env
    }

    #[test]
    fn an_engine_that_signs_in_with_a_key_keeps_only_droids() {
        let kept = child_env(&env(&[("PATH", "/bin")]), Some("fk-test".to_owned()), true);
        assert_eq!(
            kept.get("FACTORY_API_KEY").map(String::as_str),
            Some("fk-test")
        );
        assert_eq!(kept.get("KIMI_DISABLE_TELEMETRY"), None);
        let off = child_env(&env(&[]), None, false);
        assert_eq!(off.get("FACTORY_API_KEY"), None);
        for (name, value) in TELEMETRY_OPT_OUT {
            assert_eq!(off.get(name).map(String::as_str), Some(value));
        }
    }

    #[test]
    fn usage_data_follows_the_choice_and_what_forces_it_off() {
        let on = json!({});
        assert!(usage_data_on(&on, &env(&[])));
        assert!(!usage_data_on(
            &json!({"privacy": {"usageData": false}}),
            &env(&[])
        ));
        assert!(!usage_data_on(
            &json!({"privacy": {"offTheGrid": true}}),
            &env(&[])
        ));
        assert!(!usage_data_on(&on, &env(&[("OMB_TELEMETRY", " Off ")])));
        assert!(!usage_data_on(&on, &env(&[("DO_NOT_TRACK", "1")])));
        assert!(usage_data_on(&on, &env(&[("DO_NOT_TRACK", "0")])));
        assert!(!usage_data_on(&on, &env(&[("OMB_OFF_THE_GRID", "yes")])));
    }

    #[test]
    fn javascript_prints_numbers_in_a_model_name() {
        for (value, text) in [
            (json!(5), "5"),
            (json!(1.5), "1.5"),
            (json!(-0.0), "0"),
            (json!(1e21), "1e+21"),
            (json!(1.5e-7), "1.5e-7"),
            (json!([1, null, [2]]), "1,,2"),
            (json!({}), "[object Object]"),
        ] {
            assert_eq!(js_string(&value), text);
        }
    }

    mod generated {
        use super::*;
        use proptest::prelude::*;

        fn line() -> impl Strategy<Value = String> {
            prop_oneof![
                Just("Available Models:".to_owned()),
                Just("Model details:".to_owned()),
                "[ \\t\\u{a0}\\r]{0,4}[a-z0-9.-]{1,6}[ \\t\\u{2028}]{0,4}[A-Za-z ()]{0,12}",
                "[ -]{0,3}[A-Za-z: ]{0,8}: supports reasoning:[ ]{0,2}(Yes|No);[ ]?supported:[ ]?\\[[a-z, ]{0,8}\\]?",
                "\\PC{0,24}",
            ]
        }

        proptest! {
            #[test]
            fn a_help_never_lists_an_id_twice(lines in proptest::collection::vec(line(), 0..12), settings in "\\PC{0,64}") {
                if let Some(listing) = parse_help(&lines.join("\n")) {
                    let ids: Vec<_> = listing.options.iter().map(|option| option["id"].as_str().unwrap()).collect();
                    prop_assert!(!ids.is_empty());
                    prop_assert!(ids.iter().all(|id| ids.iter().filter(|other| *other == id).count() == 1));
                    prop_assert!(ids.contains(&listing.default.as_str()));
                    if let Some(merged) = apply_settings(listing, settings.as_bytes()) {
                        prop_assert!(!merged.options.is_empty());
                    }
                }
            }
        }
    }
}
