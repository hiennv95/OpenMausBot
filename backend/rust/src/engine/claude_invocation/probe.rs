use super::{CliProbe, CliVersion, Entries};
use crate::engine::probe_process::ProbeProcess;
use std::{io, os::unix::fs::MetadataExt, path::Path, process::Stdio, time::Duration};
use tokio::{io::AsyncReadExt, process::Command};

pub(super) type ExecutableIdentity = (u64, u64, u64, i64, i64, i64, i64);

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
    const MAX_OUTPUT: u64 = 1024 * 1024;
    let mut process = ProbeProcess::spawn(
        Command::new(path)
            .arg(flag)
            .env_clear()
            .envs(env.iter())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null()),
    )?;
    let mut stdout = process
        .take_stdout()
        .expect("piped Claude probe stdout")
        .take(MAX_OUTPUT + 1);
    let result = tokio::time::timeout(Duration::from_secs(8), async {
        let capture = async {
            let mut bytes = Vec::new();
            stdout.read_to_end(&mut bytes).await?;
            if bytes.len() as u64 > MAX_OUTPUT {
                return Err(io::Error::other("Claude CLI probe failed"));
            }
            Ok(bytes)
        };
        let (bytes, status) = tokio::try_join!(capture, process.cleanup_on_exit())?;
        if status.code != Some(0) {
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
        let version_pattern =
            regex::Regex::new(r"([0-9]+)\.([0-9]+)\.([0-9]+)").expect("version pattern");
        let version = version_pattern
            .captures(&version)
            .and_then(|parts| {
                Some([
                    parts[1].parse().ok()?,
                    parts[2].parse().ok()?,
                    parts[3].parse().ok()?,
                ])
            })
            .map_or(CliVersion::Unparsed, CliVersion::Known);
        let help_pattern =
            regex::Regex::new(r"(?m)^\s*--autocompact\b").expect("help option pattern");
        Ok(Self {
            version,
            help_lists_autocompact: help.ok().map(|help| help_pattern.is_match(&help)),
        })
    }
}
