#![cfg(unix)]

#[path = "../src/test_upstream.rs"]
mod test_upstream;

use omb_backend::engine::codex_login::{self, KeptLogin, Status};
use serde_json::Value;
use std::fs;
use std::future::pending;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::process::Command;

const ORACLE: &str = r#"
import { keptCodexLogin, readCodexLogin } from './server/drivers/codex-login.ts';
const [program, ...cases] = process.argv.slice(1);
const read = (name) => readCodexLogin(program, { ...process.env, ...(name ? { FIXTURE_CASE: name } : {}) });
const observations = await Promise.all(cases.map(read));
const keep = keptCodexLogin();
process.stdout.write(JSON.stringify({ observations, held: observations.map(keep) }));
"#;

const SCRIPT: &str = r#"#!/usr/bin/env node
const assert = require('node:assert/strict');
assert.deepEqual(process.argv.slice(2), ['login', 'status']);
assert.equal(process.env.HOME, process.env.CODEX_HOME);
const cases = {
  chatgpt: ['Logged in using ChatGPT\n', '', 0],
  killed: ['', '', 0, 'SIGKILL'],
  signedout: ['', 'Not logged in\n', 1],
  unreadable: ['', 'Error checking login status: fixture\n', 1],
  legacyKey: ['Logged in using an API key - fixture\n', '', 0],
  modernKey: ['', 'warning\nAPI KEY CONFIGURED - fixture\n', 0],
  cr: ['warning\rLogged In using ChatGPT', '', 0],
  unicodeLine: ['warning\u2028Logged in using ChatGPT', '', 0],
  wordBoundary: ['logged inside\nAPI key configured_value', '', 0],
  embedded: ['prefix: Logged in using ChatGPT\n', '', 0],
  misleadingFailure: ['Logged in using ChatGPT\n', '', 2],
  misleadingSuccess: ['Not logged in\n', '', 0],
  crashed: ['', 'unknown', 0, 'SIGTERM'],
  hang: ['', '', 0],
  flood: ['Logged in using ChatGPT\n' + 'z'.repeat(1024 * 1024), '', 0],
};
const [out, err, status, signal] = cases[process.env.FIXTURE_CASE];
process.exitCode = status;
process.stdout.write(out);
process.stderr.write(err, () => {
  if (signal) process.kill(process.pid, signal);
});
if (process.env.FIXTURE_CASE === 'hang') setInterval(() => {}, 1000);
"#;

fn command(program: impl AsRef<Path>, home: &Path) -> Command {
    let mut command = Command::new(program.as_ref());
    command
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", home)
        .env("CODEX_HOME", home)
        .env("TMPDIR", home)
        .current_dir(home);
    command
}

fn fixture(home: &Path) -> PathBuf {
    let program = home.join("codex-login.cjs");
    fs::write(&program, SCRIPT).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
    program
}

async fn compare(program: &Path, cases: &[&str], home: &Path) -> Value {
    let rust_home = home.join("rust");
    let node_home = home.join("node");
    fs::create_dir(&rust_home).unwrap();
    fs::create_dir(&node_home).unwrap();
    let mut oracle = command("node", &node_home);
    oracle
        .current_dir(test_upstream::root())
        .args(["--input-type=module", "-e", ORACLE])
        .arg(program)
        .args(cases);
    let oracle = oracle.output();
    let actual = async {
        let mut observations = Vec::new();
        let mut held = Vec::new();
        let mut keep = KeptLogin::default();
        for name in cases {
            let mut probe = command(program, &rust_home);
            if !name.is_empty() {
                probe.env("FIXTURE_CASE", name);
            }
            let observation = codex_login::read(&mut probe, Duration::from_secs(8), pending())
                .await
                .unwrap();
            held.push(keep.observe(observation));
            observations.push(observation);
        }
        serde_json::json!({ "observations": observations, "held": held })
    };
    let (reference, actual) = tokio::join!(oracle, actual);
    let reference = reference.unwrap();
    assert!(
        reference.status.success(),
        "{}",
        String::from_utf8_lossy(&reference.stderr)
    );
    let expected: Value = serde_json::from_slice(&reference.stdout).unwrap();
    assert_eq!(actual, expected);
    actual
}

#[tokio::test]
async fn login_results_and_held_sign_in_match_the_pinned_reader() {
    let home = tempfile::tempdir().unwrap();
    let program = fixture(home.path());
    let cases = [
        "chatgpt",
        "killed",
        "signedout",
        "unreadable",
        "legacyKey",
        "modernKey",
        "flood",
        "cr",
        "unicodeLine",
        "wordBoundary",
        "embedded",
        "misleadingFailure",
        "misleadingSuccess",
        "crashed",
    ];
    let result = compare(&program, &cases, home.path()).await;
    assert_eq!(result["observations"].as_array().unwrap().len(), 14);
    assert_eq!(result["held"][1], true);
    assert_eq!(result["held"][2], false);
    assert_eq!(result["held"][5], true);
    assert_eq!(result["held"][6], false);
}

#[tokio::test]
async fn deadline_and_cancellation_remain_inconclusive() {
    let home = tempfile::tempdir().unwrap();
    let program = fixture(home.path());
    let hanging = || {
        let mut command = command(&program, home.path());
        command.env("FIXTURE_CASE", "hang");
        command
    };
    let timed = codex_login::read(&mut hanging(), Duration::from_millis(100), pending())
        .await
        .unwrap();
    assert!(timed.busy);
    assert_eq!(timed.status, Status::Unknown);
    let cancelled = codex_login::read(
        &mut hanging(),
        Duration::from_secs(8),
        tokio::time::sleep(Duration::from_millis(100)),
    )
    .await
    .unwrap_err();
    assert_eq!(cancelled.kind(), ErrorKind::Interrupted);
}

#[tokio::test]
#[ignore = "requires an installed Codex CLI and a network-denied test environment"]
async fn installed_codex_login_matches_pinned_node_in_isolated_homes() {
    assert_eq!(
        std::net::TcpStream::connect(("127.0.0.1", 9))
            .unwrap_err()
            .kind(),
        ErrorKind::PermissionDenied
    );
    let home = tempfile::tempdir().unwrap();
    let program = std::env::var_os("OMB_TEST_CODEX_CLI").expect("path to the installed Codex CLI");
    let result = compare(Path::new(&program), &[""], home.path()).await;
    assert_eq!(
        result,
        serde_json::json!({ "observations": [{ "status": "signed-out", "apiKey": false }], "held": [false] })
    );
    eprintln!("Pinned Node and Rust report signed-out for the installed Codex in fresh homes");
}
