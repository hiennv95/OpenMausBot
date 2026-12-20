//! Per-turn sandbox policy and its macOS Seatbelt backend. Phase 1 of the #9726 gate: it runs on a fixture, behind
//! `OMB_SANDBOX`, which is off by default.

use std::{
    ffi::OsString,
    fs, io,
    os::{
        fd::{FromRawFd, IntoRawFd, OwnedFd},
        unix::{fs::OpenOptionsExt, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::Command,
};

pub mod audit;

pub const SWITCH: &str = "OMB_SANDBOX";
const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";
/// The descriptor number the engine finds its token on; pinned Node's `claude.ts` lists the variable.
pub const TOKEN_FD: i32 = 9;
pub const TOKEN_FD_ENV: &str = "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR";
const ENV_NAMES: [&str; 6] = ["PATH", "LANG", "LC_ALL", "TZ", "TERM", "NO_COLOR"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Off,
    /// Nothing is denied; every file, network and process access is reported to the system log.
    Audit,
    Enforce,
}

impl Mode {
    pub fn parse(value: Option<&str>) -> io::Result<Self> {
        match value.map(str::trim) {
            None | Some("" | "off") => Ok(Self::Off),
            Some("audit") => Ok(Self::Audit),
            Some("enforce") => Ok(Self::Enforce),
            Some(other) => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{SWITCH} must be off, audit or enforce, not {other:?}"),
            )),
        }
    }

    pub fn from_env() -> io::Result<Self> {
        Self::parse(std::env::var(SWITCH).ok().as_deref())
    }
}

/// What one bot's turn may reach. Paths must already be real paths: Seatbelt matches the resolved path.
#[derive(Clone, Debug, Default)]
pub struct Policy {
    pub rw: Vec<PathBuf>,
    pub ro: Vec<PathBuf>,
    pub deny: Vec<PathBuf>,
    pub loopback_ports: Vec<u16>,
    /// A file inside a denied root that the self-test must fail to read.
    pub canary: PathBuf,
}

/// The profile text and the `-D` parameters that carry every path, so a path can never rewrite the policy.
pub fn profile(policy: &Policy, mode: Mode) -> (String, Vec<(String, PathBuf)>) {
    let mut text = String::from("(version 1)\n(allow default)\n");
    let mut params = Vec::new();
    let param = |prefix: &str, path: &Path, params: &mut Vec<(String, PathBuf)>| {
        let name = format!("{prefix}{}", params.len());
        params.push((name.clone(), path.to_owned()));
        format!("(subpath (param \"{name}\"))")
    };
    match mode {
        Mode::Off => {}
        Mode::Audit => {
            for operation in [
                "file-read*",
                "file-write*",
                "network*",
                "mach-lookup",
                "process-exec*",
            ] {
                text.push_str(&format!("(allow {operation} (with report))\n"));
            }
        }
        Mode::Enforce => {
            for path in &policy.deny {
                let rule = param("D", path, &mut params);
                text.push_str(&format!("(deny file-read-data file-write* {rule})\n"));
            }
            for path in &policy.ro {
                let rule = param("R", path, &mut params);
                text.push_str(&format!("(allow file-read-data {rule})\n"));
            }
            for path in &policy.rw {
                let rule = param("W", path, &mut params);
                text.push_str(&format!("(allow file-read-data file-write* {rule})\n"));
            }
            text.push_str("(deny network*)\n");
            for port in &policy.loopback_ports {
                text.push_str(&format!(
                    "(allow network-outbound (remote ip \"localhost:{port}\"))\n"
                ));
            }
        }
    }
    (text, params)
}

/// The command that starts the engine inside the sandbox.
pub struct Plan {
    pub program: PathBuf,
    pub args: Vec<OsString>,
}

pub struct Backend {
    exec: PathBuf,
}

impl Backend {
    pub fn system() -> Self {
        Self::at(SANDBOX_EXEC)
    }

    pub fn at(exec: impl Into<PathBuf>) -> Self {
        Self { exec: exec.into() }
    }

    /// Writes the profile (0600) in `scratch` and returns the wrapped command. Any failure refuses the bot: there is
    /// no unsandboxed path.
    pub fn plan(
        &self,
        policy: &Policy,
        mode: Mode,
        scratch: &Path,
        program: &Path,
        args: &[OsString],
    ) -> io::Result<Plan> {
        if mode == Mode::Off {
            return Err(io::Error::other("a sandbox plan needs audit or enforce"));
        }
        if !cfg!(target_os = "macos") || !self.exec.is_file() {
            return Err(io::Error::other(
                "the sandbox backend is not available; the bot does not run",
            ));
        }
        let (text, params) = profile(policy, mode);
        let file = scratch.join("profile.sb");
        {
            use std::io::Write;
            let mut out = fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&file)?;
            out.write_all(text.as_bytes())?;
        }
        let mut wrapped: Vec<OsString> = vec!["-f".into(), file.into_os_string()];
        for (name, path) in params {
            let mut pair = OsString::from(format!("{name}="));
            pair.push(path);
            wrapped.push("-D".into());
            wrapped.push(pair);
        }
        wrapped.push(program.into());
        wrapped.extend(args.iter().cloned());
        Ok(Plan {
            program: self.exec.clone(),
            args: wrapped,
        })
    }

    /// Proves, before any engine starts, that the profile really denies a read and still lets the bot use its own
    /// folder.
    pub fn self_test(&self, policy: &Policy, scratch: &Path) -> io::Result<()> {
        let own = policy
            .rw
            .first()
            .ok_or_else(|| io::Error::other("a policy needs a folder the bot may use"))?;
        let denied = self.succeeds(
            policy,
            scratch,
            "cat \"$1\" >/dev/null 2>&1",
            &policy.canary,
        )?;
        let allowed = self.succeeds(policy, scratch, "ls \"$1\" >/dev/null 2>&1", own)?;
        if denied || !allowed {
            return Err(io::Error::other(
                "the sandbox self-test failed; the bot does not run",
            ));
        }
        Ok(())
    }

    fn succeeds(
        &self,
        policy: &Policy,
        scratch: &Path,
        script: &str,
        path: &Path,
    ) -> io::Result<bool> {
        let plan = self.plan(
            policy,
            Mode::Enforce,
            scratch,
            Path::new("/bin/sh"),
            &["-c".into(), script.into(), "sh".into(), path.into()],
        )?;
        Ok(Command::new(&plan.program)
            .args(&plan.args)
            .status()?
            .success())
    }
}

/// The environment an engine gets: an allow-list, never the backend's own environment.
pub fn engine_env(
    parent: impl IntoIterator<Item = (String, String)>,
    home: &Path,
    tmp: &Path,
    grants: &[(String, String)],
) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = parent
        .into_iter()
        .filter(|(name, _)| ENV_NAMES.contains(&name.as_str()))
        .collect();
    env.push(("HOME".into(), home.to_string_lossy().into_owned()));
    env.push(("TMPDIR".into(), tmp.to_string_lossy().into_owned()));
    env.extend(grants.iter().cloned());
    env
}

/// A token waiting in a pipe whose write end is already closed: the engine reads it once.
pub struct TokenPipe(std::io::PipeReader);

pub fn token_pipe(token: &[u8]) -> io::Result<TokenPipe> {
    use std::io::Write;
    let (reader, mut writer) = std::io::pipe()?;
    writer.write_all(token)?;
    Ok(TokenPipe(reader))
}

impl TokenPipe {
    /// Puts the read end on [`TOKEN_FD`] in the child and names it in the environment. Every other descriptor of the
    /// parent is close-on-exec.
    pub fn install(&self, command: &mut Command) -> io::Result<()> {
        let source = self.0.try_clone()?;
        command.env(TOKEN_FD_ENV, TOKEN_FD.to_string());
        // SAFETY: between fork and exec the closure only duplicates a descriptor, which is async-signal-safe.
        unsafe {
            command.pre_exec(move || {
                // The target number is taken over and released below without being closed.
                let mut target = OwnedFd::from_raw_fd(TOKEN_FD);
                let result = rustix::io::dup2(&source, &mut target);
                let _ = target.into_raw_fd();
                result.map_err(io::Error::from)
            });
        }
        Ok(())
    }
}

/// A switch that is on but has no policy source to build a profile from refuses the bot.
pub fn refuse_while_unwired() -> io::Result<()> {
    match Mode::from_env()? {
        Mode::Off => Ok(()),
        _ => Err(io::Error::other(format!(
            "{SWITCH} is set but turn policies are not wired into the engine spawn yet; the bot does not run"
        ))),
    }
}
