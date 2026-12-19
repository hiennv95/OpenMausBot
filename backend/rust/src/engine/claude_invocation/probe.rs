use super::{CliProbe, CliVersion, Entries};
use crate::engine::probe_process::ProbeProcess;
use std::{io, os::unix::fs::MetadataExt, path::Path, process::Stdio, time::Duration};
use tokio::{io::AsyncReadExt, process::Command};

pub type ExecutableIdentity = (u64, u64, u64, i64, i64, i64, i64);

pub fn executable_identity(path: &Path) -> io::Result<ExecutableIdentity> {
    identity(path)
}

pub(super) fn identity(path: &Path) -> io::Result<ExecutableIdentity> {
    let file = path.metadata()?;
    if !file.is_file() || file.mode() & 0o111 == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid Claude executable",
        ));
    }
    Ok((
        file.dev(),
        file.ino(),
        file.size(),
        file.mtime(),
        file.mtime_nsec(),
        file.ctime(),
        file.ctime_nsec(),
    ))
}

async fn output(path: &Path, flag: &str, env: &Entries<String>) -> io::Result<String> {
    output_of(path, &[flag], env, (1024 * 1024, true)).await
}

async fn output_of(
    path: &Path,
    args: &[&str],
    env: &Entries<String>,
    (max_output, require_success): (u64, bool),
) -> io::Result<String> {
    let mut process = ProbeProcess::spawn(
        Command::new(path)
            .args(args)
            .env_clear()
            .envs(env.iter())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null()),
    )?;
    let mut stdout = process
        .take_stdout()
        .expect("piped Claude probe stdout")
        .take(max_output + 1);
    let result = tokio::time::timeout(Duration::from_secs(8), async {
        let capture = async {
            let mut bytes = Vec::new();
            stdout.read_to_end(&mut bytes).await?;
            if bytes.len() as u64 > max_output {
                return Err(io::Error::other("Claude CLI probe failed"));
            }
            Ok(bytes)
        };
        let (bytes, status) = tokio::try_join!(capture, process.cleanup_on_exit())?;
        if require_success && status.code != Some(0) {
            return Err(io::Error::other("Claude CLI probe failed"));
        }
        String::from_utf8(bytes).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
    })
    .await;
    process.finish().await?;
    result?
}

/// What `claude --version` prints, trimmed, as pinned Node reports it in an engine's snapshot.
pub async fn version_line(path: &Path, env: &Entries<String>) -> io::Result<String> {
    let line = output(path, "--version", env).await?.trim().to_owned();
    if line.is_empty() {
        return Err(io::Error::other("Claude CLI probe failed"));
    }
    Ok(line)
}

/// `claude auth status --json`, read as pinned Node's `claudeAuthStatus` does: only `loggedIn: false` means signed out,
/// and anything unreadable says nothing.
pub async fn auth_status(path: &Path, env: &Entries<String>) -> serde_json::Value {
    use serde_json::{Value, json};
    let Ok(text) = output_of(path, &["auth", "status", "--json"], env, (65_536, false)).await
    else {
        return json!({});
    };
    let Ok(status) = serde_json::from_str::<Value>(&text) else {
        return json!({});
    };
    match status.get("loggedIn") {
        Some(Value::Bool(false)) => return json!({"authenticated": false}),
        Some(Value::Bool(true)) => {}
        _ => return json!({}),
    }
    let bounded = |value: &Value, max: usize| {
        value
            .as_str()
            .filter(|text| {
                !text.trim().is_empty()
                    && text.chars().count() <= max
                    && !text.chars().any(|c| c.is_control() || is_format(c))
            })
            .map(|text| text.trim().to_owned())
    };
    let mut account = serde_json::Map::new();
    if let Some(email) = bounded(&status["email"], 254).filter(|email| plausible_email(email)) {
        account.insert("email".into(), json!(email));
    }
    if let Some(organization) = bounded(&status["orgName"], 160) {
        account.insert("organization".into(), json!(organization));
    }
    if status["authMethod"] == "api_key" {
        account.insert("method".into(), json!("api-key"));
    }
    let mut result = json!({"authenticated": true});
    if !account.is_empty() {
        result["account"] = Value::Object(account);
    }
    result
}

fn is_format(c: char) -> bool {
    matches!(c, '\u{00AD}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}' | '\u{FEFF}')
}

fn plausible_email(email: &str) -> bool {
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !email.chars().any(char::is_whitespace)
        && !domain.contains('@')
        && domain
            .split_once('.')
            .is_some_and(|(host, tld)| !host.is_empty() && !tld.is_empty())
}

pub fn parse_version(version: &str) -> Option<[u32; 3]> {
    static PATTERN: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let parts = PATTERN
        .get_or_init(|| {
            regex::Regex::new(r"([0-9]+)\.([0-9]+)\.([0-9]+)").expect("version pattern")
        })
        .captures(version)?;
    Some([
        parts[1].parse().ok()?,
        parts[2].parse().ok()?,
        parts[3].parse().ok()?,
    ])
}

impl CliProbe {
    /// Reads flags from the selected absolute executable using the caller's sealed environment.
    pub async fn read(path: &Path, env: &Entries<String>) -> io::Result<Self> {
        if !path.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Claude probe requires an absolute executable",
            ));
        }
        let expected = identity(path)?;
        let ensure_current = || {
            if identity(path)? != expected {
                return Err(io::Error::other(
                    "Claude executable changed during discovery",
                ));
            }
            Ok(())
        };
        let version = output(path, "--version", env).await;
        ensure_current()?;
        let Ok(version) = version else {
            return Ok(Self {
                version: CliVersion::Unread,
                help_lists_autocompact: None,
            });
        };
        let help = output(path, "--help", env).await;
        ensure_current()?;
        let version = parse_version(&version).map_or(CliVersion::Unparsed, CliVersion::Known);
        let help_pattern =
            regex::Regex::new(r"(?m)^\s*--autocompact\b").expect("help option pattern");
        Ok(Self {
            version,
            help_lists_autocompact: help.ok().map(|help| help_pattern.is_match(&help)),
        })
    }
}
