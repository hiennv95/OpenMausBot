//! A person's own stdio MCP servers mounted into a Codex thread, and the wait for them to start.
//! Pinned Node: `codex-mcp-mount.ts`, `codex-mcp-names.ts`, `codex-mcp-startup.ts`, `extendShellExclusions` in `codex.ts`.
//!
//! Each server's environment goes into the app-server's own environment; the thread's `config` and argv name the variables
//! only (`env_vars`), so no value of a token is ever on a command line or in a protocol message.
use crate::engine::claude_invocation::Entries;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};

/// Codex's own limit for one MCP server's startup, after which it reports it failed.
pub(super) const STARTUP_WAIT: std::time::Duration = std::time::Duration::from_secs(30);
const SHELL_ESSENTIALS: [&str; 9] = [
    "PATH", "HOME", "USER", "LOGNAME", "SHELL", "TMPDIR", "TERM", "LANG", "TZ",
];

static HEADER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?m)^[ \t]*\[[ \t]*mcp_servers[ \t]*\.[ \t]*(?:"((?:[^"\\]|\\.)*)"|'([^']*)'|([A-Za-z0-9_-]+))[ \t]*[.\]]"#).expect("pattern")
});

/// One stdio server, as the server hands it over.
#[derive(Debug, PartialEq, Clone)]
pub struct Stdio {
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// The servers config.toml declares, by table header. A `mcp_servers` written any other way (an inline table, dotted keys, a
/// comment) cannot be read without a TOML parser, so the turn is refused whole.
pub(super) fn config_names(toml: &str) -> Result<HashSet<String>, String> {
    let mut names = HashSet::new();
    let mut headers = 0;
    for found in HEADER.captures_iter(toml) {
        headers += 1;
        let name = match (found.get(1), found.get(2), found.get(3)) {
            (Some(quoted), _, _) => unescape(quoted.as_str()),
            (_, Some(single), _) => single.as_str().to_owned(),
            (_, _, Some(bare)) => bare.as_str().to_owned(),
            _ => continue,
        };
        names.insert(name);
    }
    if toml.matches("mcp_servers").count() > headers {
        return Err("Codex's config.toml names MCP servers in a form this driver cannot read yet, so a turn with MCP servers of its own is not started.".into());
    }
    Ok(names)
}

fn unescape(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            out.extend(chars.next());
        } else {
            out.push(c);
        }
    }
    out
}

/// One of OpenMausBot's own servers, mounted on the app-server's command line.
#[derive(Debug, PartialEq, Clone)]
pub struct Harness {
    pub name: &'static str,
    pub server: Stdio,
    pub approval: &'static str,
    pub timeout: Option<u32>,
}

pub(super) struct Mounted {
    /// The `-c` overrides of OpenMausBot's own servers.
    pub args: Vec<String>,
    pub names: Vec<String>,
    /// The dotted `mcp_servers.*` keys of the thread's `config`.
    pub config: Map<String, Value>,
    /// Variables Codex's shell must not hand on: the ones the mounts brought into its environment.
    pub private_env: Vec<String>,
}

/// A server of the same name in config.toml may run the same server already or collide with this one: Node reads its table to tell,
/// which needs a TOML parser, so such a turn is refused whole.
pub(super) fn check(custom: &[(String, Stdio)], declared: &HashSet<String>) -> Result<(), String> {
    match custom.iter().find(|(name, _)| declared.contains(name)) {
        Some((name, _)) => Err(format!(
            "The MCP server {name:?} is also declared in Codex's config.toml; this driver cannot tell whether that one runs the same server yet."
        )),
        None => Ok(()),
    }
}

/// Mounts `custom` into `env` and the thread config. `base` is the environment before any mount.
pub(super) fn mount(
    env: &mut Entries<String>,
    base: &Entries<String>,
    (harness, custom): (&[Harness], &[(String, Stdio)]),
) -> Mounted {
    let mut mounted = Mounted {
        args: Vec::new(),
        names: Vec::new(),
        config: Map::new(),
        private_env: Vec::new(),
    };
    let mut brought = Vec::new();
    for Harness {
        name,
        server,
        approval,
        timeout,
    } in harness
    {
        let prefix = format!("mcp_servers.{name}");
        let mut names: Vec<&str> = Vec::new();
        for (key, value) in &server.env {
            env.set(key, value.clone());
            brought.push(key.clone());
            if !names.contains(&key.as_str()) {
                names.push(key);
            }
        }
        for (key, value) in [
            ("command", json!(server.command)),
            ("args", json!(server.args)),
            ("env_vars", json!(names)),
            ("default_tools_approval_mode", json!(approval)),
        ] {
            mounted
                .args
                .extend(["-c".to_owned(), format!("{prefix}.{key}={value}")]);
        }
        if let Some(seconds) = timeout {
            mounted.args.extend([
                "-c".to_owned(),
                format!("{prefix}.tool_timeout_sec={seconds}"),
            ]);
        }
        if *name != "openmausbot_phone" {
            mounted.names.push((*name).to_owned());
        }
    }
    for (name, server) in custom {
        for (key, value) in &server.env {
            env.set(key, value.clone());
            brought.push(key.clone());
        }
        let prefix = format!("mcp_servers.{name}");
        mounted
            .config
            .insert(format!("{prefix}.command"), json!(server.command));
        mounted
            .config
            .insert(format!("{prefix}.args"), json!(server.args));
        let mut names: Vec<&str> = Vec::new();
        for (key, _) in &server.env {
            if !names.contains(&key.as_str()) {
                names.push(key);
            }
        }
        mounted
            .config
            .insert(format!("{prefix}.env_vars"), json!(names));
        mounted.names.push(name.clone());
    }
    if harness.iter().any(|one| one.name == "openmausbot_phone") {
        mounted.names.push("openmausbot_phone".to_owned());
    }
    let mut private: Vec<String> = brought
        .into_iter()
        .collect::<HashSet<_>>()
        .into_iter()
        .filter(|name| {
            env.get(name).is_some()
                && !SHELL_ESSENTIALS.contains(&name.as_str())
                && !name.starts_with("LC_")
                && (name == "ELECTRON_RUN_AS_NODE" || base.get(name) != env.get(name))
        })
        .collect();
    private.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    mounted.private_env = private;
    mounted
}

/// Older app servers have no startup notifications. Unknown versions retain the bounded wait.
pub(super) fn supports_startup(user_agent: &Value) -> bool {
    static VERSION: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"/(\d+)\.(\d+)\.(\d+)").expect("pattern"));
    let Some(found) = user_agent.as_str().and_then(|text| VERSION.captures(text)) else {
        return true;
    };
    let number = |at: usize| found[at].parse::<f64>().unwrap_or(f64::NAN);
    number(1) > 0.0 || number(2) >= 117.0
}

/// The mounts the effective config does not switch off.
pub(super) fn enabled(names: &[String], config: &Value) -> Vec<String> {
    names
        .iter()
        .filter(|name| config["mcp_servers"][name.as_str()]["enabled"] != false)
        .cloned()
        .collect()
}

/// Thread-config overrides adding `patterns` to the person's shell exclusions. Codex keeps two representations, the
/// `exclude`/`include_only` lists and the `filters` table, and a higher layer that writes one drops the other below it.
pub(super) fn extend_shell_exclusions(
    policy: &Value,
    patterns: &[String],
) -> Result<Map<String, Value>, String> {
    let unconfirmed = || {
        "Codex could not confirm its shell environment exclusions. No prompt was sent.".to_owned()
    };
    let present = |key: &str| Some(&policy[key]).filter(|value| !value.is_null());
    let exclude = match present("exclude") {
        None => None,
        Some(Value::Array(list)) if list.iter().all(Value::is_string) => Some(list.clone()),
        Some(_) => return Err(unconfirmed()),
    };
    let mut out = Map::new();
    let Some(filters) = present("filters") else {
        let mut all: Vec<Value> = exclude.unwrap_or_default();
        for pattern in patterns {
            if !all.iter().any(|known| known == pattern) {
                all.push(json!(pattern));
            }
        }
        out.insert("shell_environment_policy.exclude".into(), Value::Array(all));
        return Ok(out);
    };
    let Some(table) = filters.as_object() else {
        return Err(unconfirmed());
    };
    if table
        .values()
        .any(|action| action != "exclude" && action != "include")
    {
        return Err(unconfirmed());
    }
    if exclude.is_some() || present("include_only").is_some() {
        return Err(unconfirmed());
    }
    let ours: HashSet<String> = patterns
        .iter()
        .map(|pattern| pattern.to_lowercase())
        .collect();
    let mut merged: Map<String, Value> = table
        .iter()
        .filter(|(pattern, _)| !ours.contains(&pattern.to_lowercase()))
        .map(|(pattern, action)| (pattern.clone(), action.clone()))
        .collect();
    for pattern in patterns {
        merged.insert(pattern.clone(), json!("exclude"));
    }
    out.insert(
        "shell_environment_policy.filters".into(),
        Value::Object(merged),
    );
    Ok(out)
}

/// What the app-server has reported about each mount's startup.
#[derive(Default)]
pub(super) struct Startup {
    states: HashMap<String, String>,
    pub team_noticed: bool,
}

impl Startup {
    pub fn record(&mut self, update: &Value) {
        if let (Some(name), Some(status)) = (update["name"].as_str(), update["status"].as_str()) {
            self.states.insert(name.to_owned(), status.to_owned());
        }
    }

    /// Whether any server this process started failed, which makes it unfit to keep.
    pub fn any_failed(&self) -> bool {
        self.states
            .values()
            .any(|status| matches!(status.as_str(), "failed" | "cancelled"))
    }

    pub fn settled(&self, names: &[String]) -> bool {
        names.iter().all(|name| {
            matches!(
                self.states.get(name).map(String::as_str),
                Some("ready" | "failed" | "cancelled")
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(env: &[(&str, &str)]) -> Stdio {
        Stdio {
            command: "run".into(),
            args: vec!["--x".into()],
            env: env
                .iter()
                .map(|(k, v)| ((*k).into(), (*v).into()))
                .collect(),
        }
    }

    #[test]
    fn values_go_to_the_environment_and_only_names_to_the_thread() {
        let mut base = Entries::default();
        base.set("HOME", "/h".to_owned());
        base.set("SAME", "value".to_owned());
        let mut env = base.clone();
        let custom = [(
            "notes".to_owned(),
            server(&[
                ("TOKEN_WORDS", "fake words"),
                ("SAME", "value"),
                ("HOME", "/other"),
                ("LC_ALL", "C"),
            ]),
        )];
        let mounted = mount(&mut env, &base, (&[], &custom));
        assert_eq!(
            env.get("TOKEN_WORDS").map(String::as_str),
            Some("fake words")
        );
        assert_eq!(
            mounted.private_env,
            ["TOKEN_WORDS"],
            "only what differs from the base and is not the shell's own"
        );
        let config = Value::Object(mounted.config).to_string();
        assert!(!config.contains("fake words") && !config.contains("/other"));
        assert!(
            config
                .contains(r#""mcp_servers.notes.env_vars":["TOKEN_WORDS","SAME","HOME","LC_ALL"]"#)
        );
    }

    #[test]
    fn config_toml_names_are_read_by_table_header_or_the_turn_is_refused() {
        let names =
            config_names("[mcp_servers.a]\ncommand = \"x\"\n[mcp_servers.\"b.c\".env]\n['x']\n")
                .expect("names");
        assert_eq!(names, HashSet::from(["a".to_owned(), "b.c".to_owned()]));
        assert!(config_names("mcp_servers = { a = { command = \"x\" } }\n").is_err());
        assert!(config_names("[mcp_servers]\n").is_err());
        assert!(config_names("# no servers\n").expect("none").is_empty());
        let custom = [("a".to_owned(), server(&[]))];
        assert!(check(&custom, &HashSet::from(["a".to_owned()])).is_err());
        assert!(check(&custom, &HashSet::new()).is_ok());
    }

    #[test]
    fn shell_exclusions_extend_one_representation_and_refuse_a_mixed_one() {
        let patterns = ["B".to_owned(), "C".to_owned()];
        let list =
            extend_shell_exclusions(&json!({"exclude": ["A", "B"], "filters": null}), &patterns)
                .expect("list");
        assert_eq!(
            list["shell_environment_policy.exclude"],
            json!(["A", "B", "C"])
        );
        let table = extend_shell_exclusions(
            &json!({"filters": {"c": "include", "D": "exclude"}}),
            &patterns,
        )
        .expect("table");
        assert_eq!(
            table["shell_environment_policy.filters"],
            json!({"D": "exclude", "B": "exclude", "C": "exclude"})
        );
        assert!(
            extend_shell_exclusions(
                &json!({"exclude": ["A"], "filters": {"D": "exclude"}}),
                &patterns
            )
            .is_err()
        );
        assert!(extend_shell_exclusions(&json!({"filters": {"D": "ignore"}}), &patterns).is_err());
        assert!(extend_shell_exclusions(&json!({"exclude": [1]}), &patterns).is_err());
        assert!(
            extend_shell_exclusions(&json!({"include_only": ["X"], "filters": {}}), &patterns)
                .is_err()
        );
    }

    #[test]
    fn startup_waits_for_every_mount_to_settle_and_old_servers_are_not_waited_for() {
        let mut startup = Startup::default();
        let names = ["a".to_owned(), "b".to_owned()];
        startup.record(&json!({"name": "a", "status": "starting"}));
        startup.record(&json!({"name": "b", "status": "failed"}));
        assert!(!startup.settled(&names));
        startup.record(&json!({"name": "a", "status": "ready"}));
        assert!(startup.settled(&names));
        assert!(startup.settled(&[]));
        assert!(supports_startup(&json!("codex/0.117.0")));
        assert!(!supports_startup(&json!("codex/0.116.9")));
        assert!(supports_startup(&json!("codex/1.0.0")));
        assert!(supports_startup(&json!(null)));
        assert_eq!(
            enabled(&names, &json!({"mcp_servers": {"a": {"enabled": false}}})),
            ["b"]
        );
    }
}
