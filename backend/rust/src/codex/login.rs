//! Whether Codex has a login, from the login file's place on disk and Codex's own `account/read`; the file is never opened.
//! Pinned Node: `server/drivers/codex-login.ts`, `codex-identity.ts` (`readCodexAccount`).
use super::home::codex_home;
use crate::engine::claude_invocation::Entries;
use crate::engine::codex_login::{self, Status};
use crate::engine::probe_process::ProbeProcess;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, Command},
};

const RETRY: Duration = Duration::from_secs(10 * 60);
const ACCOUNT_DEADLINE: Duration = Duration::from_secs(3);
const MAX_ANSWER: u64 = 16_384;

/// What Codex said about the login file's account.
#[derive(Clone, PartialEq, Debug)]
enum Account {
    /// Codex could not tell (no answer, an error).
    Unknown,
    /// Codex names none.
    Absent,
    Named,
}

struct Known {
    stamp: String,
    account: Account,
    at: Instant,
    kind: Option<String>,
}

#[derive(Default)]
struct Confirmed {
    without: Option<Option<String>>,
    forgets: u64,
}

#[derive(PartialEq, Debug)]
pub(super) enum Present {
    Missing,
    Present,
}

/// What this driver has learned about the login file of its Codex home, shared by its turns.
#[derive(Default)]
pub(super) struct Logins {
    known: Mutex<HashMap<PathBuf, Known>>,
    asking: tokio::sync::Mutex<()>,
    kicked: Mutex<HashMap<PathBuf, String>>,
    confirmed: Mutex<Confirmed>,
}

/// The login file's stat, never its contents: a sign-in, a sign-out, a switch and a renewal each change it. None when there is no
/// file login (none, or a keyring one).
pub(super) fn stamp(env: &Entries<String>, fallback_home: &Path) -> Option<String> {
    let home = codex_home(env, fallback_home)?;
    let meta = fs::metadata(home.join("auth.json")).ok()?;
    meta.is_file().then(|| {
        format!(
            "{}:{}:{}.{}:{}.{}",
            meta.ino(),
            meta.len(),
            meta.mtime(),
            meta.mtime_nsec(),
            meta.ctime(),
            meta.ctime_nsec()
        )
    })
}

fn login_file(home: &Path) -> PathBuf {
    let file = home.join("auth.json");
    fs::canonicalize(&file).unwrap_or(file)
}

impl Logins {
    fn fresh(&self, file: &Path, stamp: &str) -> Option<Account> {
        let known = self
            .known
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let known = known.get(file)?;
        (known.stamp == stamp && (known.account != Account::Unknown || known.at.elapsed() < RETRY))
            .then(|| known.account.clone())
    }

    /// Codex's account for the file login there now: asked once per change to the file, so a turn on an unchanged login starts no
    /// process. Absent without a file login or with none Codex can name.
    async fn refresh(&self, cli: &str, env: &Entries<String>, fallback_home: &Path) -> Account {
        let (Some(home), Some(stamp)) = (codex_home(env, fallback_home), stamp(env, fallback_home))
        else {
            return Account::Absent;
        };
        let file = login_file(&home);
        if let Some(account) = self.fresh(&file, &stamp) {
            return account;
        }
        let _asking = self.asking.lock().await;
        if let Some(account) = self.fresh(&file, &stamp) {
            return account;
        }
        let (account, kind) = read_account(cli, env, fallback_home).await;
        // Another Codex may have rewritten the file meanwhile: that answer is about a login no longer there.
        if self::stamp(env, fallback_home).as_deref() == Some(&stamp) {
            let mut known = self
                .known
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let kind = if account == Account::Unknown {
                known.get(&file).and_then(|known| known.kind.clone())
            } else {
                kind
            };
            known.insert(
                file,
                Known {
                    stamp,
                    account: account.clone(),
                    at: Instant::now(),
                    kind,
                },
            );
        }
        account
    }

    /// The stored ChatGPT login as a key-rejection mark: its stamp, which a new sign-in changes. A login Codex last named as an API
    /// key is not one, nor a file it names no account for; one never asked about counts as ChatGPT. A file that changed since Codex
    /// last answered is asked about in the background, once, for the next call.
    pub fn mark(
        self: &Arc<Self>,
        cli: &str,
        env: &Entries<String>,
        fallback_home: &Path,
    ) -> Option<String> {
        let home = codex_home(env, fallback_home)?;
        let stamp = stamp(env, fallback_home)?;
        let file = login_file(&home);
        let (current, absent, kind) = {
            let known = self
                .known
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match known.get(&file) {
                Some(known) => (
                    known.stamp == stamp,
                    known.stamp == stamp && known.account == Account::Absent,
                    known.kind.clone(),
                ),
                None => (false, false, None),
            }
        };
        let first = !current
            && self
                .kicked
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(file, stamp.clone())
                .as_deref()
                != Some(&stamp);
        if first {
            let (me, cli, env, home) = (
                self.clone(),
                cli.to_owned(),
                env.clone(),
                fallback_home.to_owned(),
            );
            tokio::spawn(async move {
                me.refresh(&cli, &env, &home).await;
            });
        }
        (!absent && kind.as_deref().is_none_or(|kind| kind == "chatgpt")).then_some(stamp)
    }

    async fn held(&self, cli: &str, env: &Entries<String>, fallback_home: &Path) -> bool {
        stamp(env, fallback_home).is_some()
            && self.refresh(cli, env, fallback_home).await == Account::Named
    }

    /// Without a login Codex still runs a turn and fails only after a minute of reconnects. Only Codex's own "not logged in" counts,
    /// and a login it reads from elsewhere is remembered so later turns skip the check, until `forget` is called because a turn
    /// found that login gone.
    pub async fn check(&self, cli: &str, env: &Entries<String>, fallback_home: &Path) -> Present {
        let current = stamp(env, fallback_home);
        let forgets_before = self.confirmed().forgets;
        if self.held(cli, env, fallback_home).await
            || self.confirmed().without.as_ref() == Some(&current)
        {
            return Present::Present;
        }
        let status = login_status(cli, env).await;
        if status == Status::SignedIn {
            let mut confirmed = self.confirmed();
            if confirmed.forgets == forgets_before {
                confirmed.without = Some(current.clone());
            }
        }
        // Another Codex may be rewriting auth.json: a file that changed since is not a missing login.
        if status == Status::SignedOut
            && stamp(env, fallback_home) == current
            && !self.held(cli, env, fallback_home).await
        {
            Present::Missing
        } else {
            Present::Present
        }
    }

    pub fn forget(&self) {
        let mut confirmed = self.confirmed();
        confirmed.forgets += 1;
        confirmed.without = None;
    }

    fn confirmed(&self) -> std::sync::MutexGuard<'_, Confirmed> {
        self.confirmed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

async fn login_status(cli: &str, env: &Entries<String>) -> Status {
    let mut command = Command::new(cli);
    command.env_clear().envs(env.iter());
    codex_login::read(&mut command, Duration::from_secs(8), std::future::pending())
        .await
        .map_or(Status::Unknown, |observation| observation.status)
}

/// `account/read` through an `app-server` started for it and stopped before this answers (codex-cli 0.174.0). Its stderr is
/// dropped, never kept or logged.
async fn read_account(
    cli: &str,
    env: &Entries<String>,
    fallback_home: &Path,
) -> (Account, Option<String>) {
    let unknown = (Account::Unknown, None);
    let cwd = env
        .get("HOME")
        .filter(|home| !home.is_empty())
        .or_else(|| env.get("USERPROFILE").filter(|home| !home.is_empty()))
        .map_or_else(|| fallback_home.to_owned(), PathBuf::from);
    if !cwd.is_absolute() || codex_home(env, fallback_home).is_none() {
        return unknown;
    }
    let mut command = Command::new(cli);
    command
        .arg("app-server")
        .env_clear()
        .envs(env.iter())
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let Ok(mut probe) = ProbeProcess::spawn(&mut command) else {
        return unknown;
    };
    let mut input = probe.take_stdin().expect("piped stdin");
    let output = probe.take_stdout().expect("piped stdout");
    let mut output = BufReader::new(output.take(MAX_ANSWER));
    let answer = tokio::time::timeout(ACCOUNT_DEADLINE, ask(&mut input, &mut output)).await;
    let stopped = probe.finish().await.is_ok();
    drop(input);
    match answer {
        Ok(Ok(Some(result))) if stopped => named(&result),
        _ => unknown,
    }
}

fn named(result: &Value) -> (Account, Option<String>) {
    match &result["account"] {
        Value::Null if result.get("account").is_some() => (Account::Absent, None),
        account => match account["type"].as_str() {
            Some(kind) => (Account::Named, Some(kind.to_owned())),
            None => (Account::Unknown, None),
        },
    }
}

async fn ask(
    input: &mut ChildStdin,
    output: &mut BufReader<tokio::io::Take<tokio::process::ChildStdout>>,
) -> io::Result<Option<Value>> {
    send(input, json!({"id": 1, "method": "initialize", "params": {"clientInfo": {"name": "openmausbot", "version": "1"}}})).await?;
    if reply(output, 1)
        .await?
        .is_none_or(|answer| answer["result"].is_null() || !answer["error"].is_null())
    {
        return Ok(None);
    }
    send(input, json!({"method": "initialized", "params": {}})).await?;
    send(
        input,
        json!({"id": 2, "method": "account/read", "params": {"refreshToken": false}}),
    )
    .await?;
    Ok(reply(output, 2)
        .await?
        .filter(|answer| answer["error"].is_null())
        .map(|answer| answer["result"].clone()))
}

async fn send(input: &mut ChildStdin, message: Value) -> io::Result<()> {
    let mut line = serde_json::to_vec(&message)?;
    line.push(b'\n');
    input.write_all(&line).await
}

async fn reply(
    output: &mut BufReader<tokio::io::Take<tokio::process::ChildStdout>>,
    id: u64,
) -> io::Result<Option<Value>> {
    let mut line = Vec::new();
    loop {
        line.clear();
        if output.read_until(b'\n', &mut line).await? == 0 || line.last() != Some(&b'\n') {
            return Ok(None);
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let Ok(message) = serde_json::from_slice::<Value>(&line) else {
            return Ok(None);
        };
        if message["id"].as_u64() == Some(id) {
            return Ok(Some(message));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rewritten_login_file_changes_its_stamp_and_is_never_opened() {
        let root = tempfile::tempdir().expect("dir");
        let mut env = Entries::default();
        env.set("CODEX_HOME", root.path().to_string_lossy().into_owned());
        let at = || stamp(&env, root.path());
        assert_eq!(at(), None);
        let file = root.path().join("auth.json");
        fs::write(&file, "fake words").expect("write");
        let first = at().expect("a stamp");
        fs::write(&file, "other fake words").expect("rewrite");
        assert_ne!(at(), Some(first.clone()));
        fs::remove_file(&file).expect("remove");
        fs::create_dir(&file).expect("a folder");
        assert_eq!(at(), None, "a folder is no login");
        fs::remove_dir(&file).expect("remove");
        std::os::unix::fs::symlink(root.path().join("nowhere"), &file).expect("link");
        assert_eq!(at(), None, "a dangling link is no login");
    }

    #[test]
    fn what_codex_says_about_the_account_is_read_as_it_is() {
        assert_eq!(named(&json!({"account": null})), (Account::Absent, None));
        assert_eq!(named(&json!({})), (Account::Unknown, None));
        assert_eq!(named(&json!(null)), (Account::Unknown, None));
        assert_eq!(
            named(&json!({"account": {"type": "apiKey"}})),
            (Account::Named, Some("apiKey".into()))
        );
        assert_eq!(
            named(&json!({"account": {"email": "x"}})),
            (Account::Unknown, None)
        );
    }
}
