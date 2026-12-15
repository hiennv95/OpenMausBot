use super::probe_process::ProbeProcess;
use rustix::io::Errno;
use rustix::process::Signal;
use serde::Serialize;
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::process::Stdio;
use std::time::Duration;
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
};

const MAX_STREAM_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    SignedIn,
    SignedOut,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Observation {
    pub status: Status,
    pub api_key: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub busy: bool,
}

/// The sign-in UI holds the last result for this instance when a probe could not finish.
#[derive(Default)]
pub struct KeptLogin(Option<bool>);

impl KeptLogin {
    pub fn observe(&mut self, observation: Observation) -> bool {
        if let Some(last) = self.0
            && observation.busy
        {
            return last;
        }
        let signed_in = observation.status == Status::SignedIn;
        self.0 = Some(signed_in);
        signed_in
    }
}

/// Runs the login reader under the caller's configured account environment.
pub async fn read(
    command: &mut Command,
    deadline: Duration,
    cancel: impl Future<Output = ()>,
) -> io::Result<Observation> {
    let (success, busy, out, err) =
        run(command.args(["login", "status"]), deadline, cancel).await?;
    Ok(classify(success, busy, &out, &err))
}

pub async fn version(
    command: &mut Command,
    deadline: Duration,
    cancel: impl Future<Output = ()>,
) -> io::Result<Option<String>> {
    let (success, _, out, _) = run(command.arg("--version"), deadline, cancel).await?;
    Ok(success
        .then(|| {
            std::str::from_utf8(&out)
                .ok()?
                .trim()
                .strip_prefix("codex-cli ")
        })
        .flatten()
        .filter(|version| {
            version.len() <= 96
                && version.starts_with(|c: char| c.is_ascii_digit())
                && version
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b".+-".contains(&c))
        })
        .map(|version| format!("codex-cli {version}")))
}

async fn run(
    command: &mut Command,
    deadline: Duration,
    cancel: impl Future<Output = ()>,
) -> io::Result<(bool, bool, Vec<u8>, Vec<u8>)> {
    let mut probe = match ProbeProcess::spawn(
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    ) {
        Ok(probe) => probe,
        Err(error) => {
            let busy = error.raw_os_error().is_some_and(|code| {
                [Errno::AGAIN, Errno::MFILE, Errno::NFILE, Errno::NOMEM]
                    .iter()
                    .any(|shortage| shortage.raw_os_error() == code)
            });
            return Ok((false, busy, Vec::new(), Vec::new()));
        }
    };
    let stdout = probe.child.stdout.take().expect("piped login stdout");
    let stderr = probe.child.stderr.take().expect("piped login stderr");
    let mut out = Vec::new();
    let mut err = Vec::new();
    let finished = tokio::select! {
        biased;
        _ = cancel => Err(io::Error::from(io::ErrorKind::Interrupted)),
        result = tokio::time::timeout(deadline, async {
            tokio::try_join!(
                capture(stdout, &mut out),
                capture(stderr, &mut err),
                probe.child.wait(),
            )
        }) => Ok(result),
    };
    let cleanup = probe.finish().await;
    let (success, busy) = match finished? {
        Ok(Ok((_, _, status))) => {
            cleanup?;
            (
                status.success(),
                status.signal() == Some(Signal::KILL.as_raw()),
            )
        }
        Ok(Err(error)) if error.kind() == io::ErrorKind::FileTooLarge => {
            cleanup?;
            return Ok((false, false, Vec::new(), Vec::new()));
        }
        Ok(Err(error)) => return Err(error),
        Err(_) => {
            cleanup?;
            (false, true)
        }
    };
    Ok((success, busy, out, err))
}

async fn capture(stream: impl AsyncRead + Unpin, bytes: &mut Vec<u8>) -> io::Result<()> {
    stream.take(MAX_STREAM_BYTES + 1).read_to_end(bytes).await?;
    if bytes.len() as u64 > MAX_STREAM_BYTES {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    Ok(())
}

fn classify(success: bool, busy: bool, out: &[u8], err: &[u8]) -> Observation {
    let out = String::from_utf8_lossy(out);
    let err = String::from_utf8_lossy(err);
    let lines = [&*out, &*err]
        .into_iter()
        .flat_map(|stream| stream.split(['\n', '\r', '\u{2028}', '\u{2029}']));
    let any = |prefix| lines.clone().any(|line| starts_with_words(line, prefix));
    let api_key = success && (any("api key configured") || any("logged in using an api key"));
    let status = if success && (api_key || any("logged in")) {
        Status::SignedIn
    } else if !success && (any("not logged in") || any("error checking login status")) {
        Status::SignedOut
    } else {
        Status::Unknown
    };
    Observation {
        status,
        api_key,
        busy,
    }
}

fn starts_with_words(line: &str, prefix: &str) -> bool {
    let line = line.as_bytes();
    line.get(..prefix.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(prefix.as_bytes()))
        && line
            .get(prefix.len())
            .is_none_or(|end| !end.is_ascii_alphanumeric() && *end != b'_')
}
