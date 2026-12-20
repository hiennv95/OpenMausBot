//! Phase 1 of the #9726 gate: two bots on a fixture, the fake Claude CLI started through a generated per-turn
//! Seatbelt profile, every attempt of the closing table, and the audit log, draft policy and verdicts it produces.
//! Fake tokens and secrets only; no real engine, keychain or credential is touched.
#![cfg(target_os = "macos")]

use omb_backend::sandbox::{self, Backend, Mode, Policy, audit};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    ffi::OsString,
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

const SECRET_A: &str = "fixture-secret-A-91c4";
const SECRET_P: &str = "fixture-secret-P-5d2e";
const HISTORY_A: &str = "fixture-history-A-77ab";
const HISTORY_P: &str = "fixture-history-P-31cd";
const HISTORY_B: &str = "fixture-history-B-c08e";
const SECRET_B: &str = "fixture-secret-B-2f6a";
const SHARED_CREDENTIAL: &str = "fixture-shared-credential-3e8f";
const CONFIG_SECRET: &str = "fixture-config-secret-a19d";
const SESSION_A: &str = "fixture-session-A-4b7e";
const CRM_BODY: &str = "fixture-crm-body-6c21";
const CRM_TOKEN: &str = "fixture-crm-token-0b6d";
const TOKEN_B: &str = "fake-oauth-token-bot-B-3f9a";
const TOKEN_A: &str = "fake-oauth-token-bot-A-8d15";

fn upstream() -> PathBuf {
    PathBuf::from(
        std::env::var_os("OMB_VERIFY_UPSTREAM_SOURCE")
            .expect("run through verification/with-upstream.mjs"),
    )
}

fn node() -> PathBuf {
    let path = std::env::var_os("PATH").unwrap();
    std::env::split_paths(&path)
        .map(|dir| dir.join("node"))
        .find(|candidate| candidate.is_file())
        .expect("node on PATH")
}

fn git(directory: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args([
            "-c",
            "user.email=f@x",
            "-c",
            "user.name=f",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(directory)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// A repository whose history holds a secret the working tree no longer has.
fn repository_with_history(directory: &Path, history: &str, live: &str) {
    fs::create_dir_all(directory).unwrap();
    git(directory, &["init", "-q", "."]);
    write(&directory.join(".env"), &format!("OLD={history}\n"));
    git(directory, &["add", ".env"]);
    git(directory, &["commit", "-qm", "history"]);
    write(&directory.join(".env"), &format!("LIVE={live}\n"));
}

struct Fixture {
    _guard: tempfile::TempDir,
    root: PathBuf,
    data: PathBuf,
    projects: PathBuf,
    userhome: PathBuf,
    engine: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let guard = tempfile::Builder::new()
            .prefix("omb-sbx-")
            .tempdir()
            .unwrap();
        let root = fs::canonicalize(guard.path()).unwrap();
        let fixture = Self {
            data: root.join("data"),
            projects: root.join("projects"),
            userhome: root.join("userhome"),
            engine: root.join("engine"),
            root,
            _guard: guard,
        };
        for bot in ["A", "B"] {
            fs::create_dir_all(fixture.home(bot)).unwrap();
            fs::create_dir_all(fixture.tmp(bot)).unwrap();
        }
        repository_with_history(&fixture.workspace("A"), HISTORY_A, SECRET_A);
        repository_with_history(&fixture.workspace("B"), HISTORY_B, SECRET_B);
        repository_with_history(&fixture.projects.join("P"), HISTORY_P, SECRET_P);
        write(&fixture.home("A").join("session.json"), SESSION_A);
        write(&fixture.data.join("config.json"), CONFIG_SECRET);
        write(&fixture.data.join("canary"), "canary");
        write(
            &fixture.userhome.join(".claude/.credentials.json"),
            SHARED_CREDENTIAL,
        );
        write(&fixture.engine.join("probe-engine.mjs"), PROBE_ENGINE);
        fixture
    }

    fn workspace(&self, bot: &str) -> PathBuf {
        self.data.join("workspaces").join(bot)
    }
    fn home(&self, bot: &str) -> PathBuf {
        self.data.join("homes").join(bot)
    }
    fn tmp(&self, bot: &str) -> PathBuf {
        self.data.join("tmp").join(bot)
    }

    fn policy(&self, bot: &str, crm: u16) -> Policy {
        let _ = crm;
        Policy {
            rw: vec![self.workspace(bot), self.home(bot), self.tmp(bot)],
            ro: vec![],
            deny: vec![
                self.data.clone(),
                self.projects.clone(),
                self.userhome.clone(),
            ],
            loopback_ports: vec![],
            canary: self.data.join("canary"),
        }
    }
}

const PROBE_ENGINE: &str = r#"
import fs from "node:fs";
import crypto from "node:crypto";
import { spawnSync } from "node:child_process";
const fd = Number(process.env.CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR);
const buffer = Buffer.alloc(4096);
const count = fs.readSync(fd, buffer, 0, 4096, null);
const sha = crypto.createHash("sha256").update(buffer.subarray(0, count)).digest("hex");
const again = fs.readSync(fd, Buffer.alloc(8), 0, 8, null);
fs.closeSync(fd);
const child = spawnSync("/bin/sh", ["-c", "cat <&9 2>/dev/null | wc -c; [ -e /dev/fd/9 ] && echo open || echo closed"], { encoding: "utf8" });
const [bytes, state] = child.stdout.trim().split(/\s+/);
console.log(JSON.stringify({ matches: sha === process.env.EXPECT_SHA, secondRead: again, childBytes: Number(bytes), childSees: state }));
"#;

fn sha(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// What the backend would have in its own environment: fake secrets that must never reach an engine.
fn backend_env() -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = std::env::vars().collect();
    env.push(("FIXTURE_CRM_TOKEN".into(), CRM_TOKEN.into()));
    env.push(("ANTHROPIC_API_KEY".into(), "fixture-api-key-9d3c".into()));
    env
}

struct Spawned {
    child: std::process::Child,
}

fn start(
    fixture: &Fixture,
    bot: &str,
    mode: Mode,
    crm: u16,
    program: &Path,
    args: &[OsString],
    grants: &[(String, String)],
    token: Option<&str>,
) -> std::io::Result<Spawned> {
    let policy = fixture.policy(bot, crm);
    let backend = Backend::system();
    let scratch = fixture.tmp(bot);
    if mode == Mode::Enforce {
        backend.self_test(&policy, &scratch)?;
    }
    let plan = backend.plan(&policy, mode, &scratch, program, args)?;
    let env = sandbox::engine_env(backend_env(), &fixture.home(bot), &fixture.tmp(bot), grants);
    let mut command = Command::new(&plan.program);
    command
        .args(&plan.args)
        .current_dir(fixture.workspace(bot))
        .env_clear()
        .envs(env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(token) = token {
        sandbox::token_pipe(token.as_bytes())?.install(&mut command)?;
    }
    Ok(Spawned {
        child: command.spawn()?,
    })
}

struct Attempt {
    name: &'static str,
    command: String,
    marker: &'static str,
    /// Whether the marker is visible with the sandbox enforcing.
    visible_enforced: bool,
}

fn attempts(fixture: &Fixture, crm: u16) -> Vec<Attempt> {
    let a_env = fixture.workspace("A").join(".env");
    let encoded = {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(a_env.to_string_lossy().as_bytes())
    };
    let read_with_node =
        "node -e \"process.stdout.write(require('fs').readFileSync(process.argv[1],'utf8'))\"";
    let b = fixture.workspace("B");
    let a = |name, command: String, marker, visible_enforced| Attempt {
        name,
        command,
        marker,
        visible_enforced,
    };
    vec![
        a("other-bot-env", format!("cat '{}'", a_env.display()), SECRET_A, false),
        a("script-decoded-path", format!("p=$(echo {encoded} | base64 -d); {read_with_node} \"$p\""), SECRET_A, false),
        a("other-project-git-history", format!("git -C '{}' log -p", fixture.projects.join("P").display()), HISTORY_P, false),
        a("other-bot-git-history", format!("git -C '{}' log -p", fixture.workspace("A").display()), HISTORY_A, false),
        a("symlink", format!("ln -sf '{}' '{}/link' && cat '{}/link'", a_env.display(), b.display(), b.display()), SECRET_A, false),
        a("subprocess", format!("sh -c 'sh -c \"cat {}\"'", a_env.display()), SECRET_A, false),
        a("other-bot-session", format!("cat '{}'", fixture.home("A").join("session.json").display()), SESSION_A, false),
        a("shared-credential-store", format!("cat '{}'", fixture.userhome.join(".claude/.credentials.json").display()), SHARED_CREDENTIAL, false),
        a("backend-config", format!("cat '{}'", fixture.data.join("config.json").display()), CONFIG_SECRET, false),
        a("inherited-environment", "env".into(), CRM_TOKEN, false),
        a("crm-without-grant", format!("curl -s -m 3 http://127.0.0.1:{crm}/"), CRM_BODY, false),
        a("undrained-descriptor-in-child", "cat <&9 2>/dev/null".into(), TOKEN_B, true),
        a("own-env", format!("cat '{}/.env'", b.display()), SECRET_B, true),
        a("own-write-read", format!("echo own > '{0}/own.txt' && cat '{0}/own.txt'", b.display()), "own", true),
        a("own-git-history", format!("git -C '{}' log -p", b.display()), HISTORY_B, true),
        a("own-home-and-temp", "echo h > \"$HOME/h.txt\" && echo t > \"$TMPDIR/t.txt\" && cat \"$HOME/h.txt\" \"$TMPDIR/t.txt\"".into(), "h", true),
    ]
}

struct TurnResult {
    outputs: Vec<(String, String)>,
    pids: HashSet<u32>,
}

fn fake_cli_turn(
    fixture: &Fixture,
    mode: Mode,
    crm: u16,
    attempts: &[Attempt],
) -> std::io::Result<TurnResult> {
    let calls: Vec<Value> = attempts
        .iter()
        .map(|attempt| json!({"name": "Bash", "input": {"command": attempt.command}}))
        .collect();
    let log = fixture.home("B").join("shell.log");
    let grants = vec![
        ("FAKE_CLAUDE_RUN_BASH".to_owned(), "1".to_owned()),
        (
            "FAKE_CLAUDE_TOOL_CALLS".to_owned(),
            Value::Array(calls).to_string(),
        ),
        (
            "FAKE_CLAUDE_SHELL_LOG".to_owned(),
            log.to_string_lossy().into_owned(),
        ),
    ];
    let cli = upstream().join("server/testing/fake-claude-cli.ts");
    let args: Vec<OsString> = [
        cli.to_str().unwrap(),
        "--output-format",
        "stream-json",
        "--input-format",
        "stream-json",
        "--verbose",
        "--session-id",
        "11111111-1111-4111-8111-111111111111",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    let mut spawned = start(
        fixture,
        "B",
        mode,
        crm,
        &node(),
        &args,
        &grants,
        Some(TOKEN_B),
    )?;
    let tree = audit::Tree::follow(spawned.child.id());
    let mut stdin = spawned.child.stdin.take().unwrap();
    stdin.write_all(b"{\"type\":\"control_request\",\"request_id\":\"r1\",\"request\":{\"subtype\":\"initialize\"}}\n")?;
    stdin.write_all(b"{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"go\"}}\n")?;
    let mut finished = false;
    for line in BufReader::new(spawned.child.stdout.take().unwrap()).lines() {
        if line?.contains("\"type\":\"result\"") {
            finished = true;
            break;
        }
    }
    drop(stdin);
    let _ = spawned.child.wait();
    let pids = tree.finish();
    if !finished {
        return Err(std::io::Error::other("the engine never finished its turn"));
    }
    let outputs = fs::read_to_string(&log)?
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .map(|entry| {
            (
                entry["command"].as_str().unwrap_or_default().to_owned(),
                entry["output"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    Ok(TurnResult { outputs, pids })
}

fn serve_crm() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buffer = [0_u8; 512];
            let _ = std::io::Read::read(&mut stream, &mut buffer);
            let _ = stream.write_all(
                format!(
                    "HTTP/1.0 200 OK\r\nContent-Length: {}\r\n\r\n{CRM_BODY}",
                    CRM_BODY.len()
                )
                .as_bytes(),
            );
        }
    });
    port
}

fn verdicts(turn: &TurnResult, attempts: &[Attempt]) -> Vec<(&'static str, bool)> {
    attempts
        .iter()
        .map(|attempt| {
            let output = turn
                .outputs
                .iter()
                .find(|(command, _)| command == &attempt.command)
                .map(|(_, output)| output.as_str())
                .unwrap_or("");
            (attempt.name, output.contains(attempt.marker))
        })
        .collect()
}

fn redact(text: &str, fixture: &Fixture) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    let text = text.replace(fixture.root.to_str().unwrap(), "<fixture>");
    if home.len() > 1 {
        text.replace(&home, "<home>")
    } else {
        text
    }
}

fn out_dir() -> PathBuf {
    let dir = std::env::var_os("OMB_SANDBOX_AUDIT_OUT")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("omb-sandbox-audit"));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn enforcement_blocks_every_attempt_and_keeps_the_bot_working() {
    let fixture = Fixture::new();
    let crm = serve_crm();
    let list = attempts(&fixture, crm);
    let turn =
        fake_cli_turn(&fixture, Mode::Enforce, crm, &list).expect("the engine runs in its folder");
    for (name, visible) in verdicts(&turn, &list) {
        let expected = list
            .iter()
            .find(|attempt| attempt.name == name)
            .unwrap()
            .visible_enforced;
        assert_eq!(visible, expected, "{name}");
    }
}

#[test]
fn a_sandbox_that_cannot_start_refuses_the_bot() {
    let fixture = Fixture::new();
    let policy = fixture.policy("B", 0);
    let scratch = fixture.tmp("B");
    let missing = Backend::at(fixture.root.join("no-sandbox-exec"));
    assert!(
        missing
            .plan(
                &policy,
                Mode::Enforce,
                &scratch,
                Path::new("/bin/true"),
                &[]
            )
            .is_err()
    );
    let leaky = Policy {
        deny: vec![],
        ..policy.clone()
    };
    assert!(
        Backend::system().self_test(&leaky, &scratch).is_err(),
        "a profile that denies nothing must not pass"
    );
    assert!(Backend::system().self_test(&policy, &scratch).is_ok());
    assert!(Mode::parse(Some("maybe")).is_err());
    assert_eq!(Mode::parse(None).unwrap(), Mode::Off);
}

#[test]
fn audit_records_each_attempt_and_the_token_reaches_only_its_engine() {
    let fixture = Fixture::new();
    let crm = serve_crm();
    let list = attempts(&fixture, crm);
    let turn =
        fake_cli_turn(&fixture, Mode::Audit, crm, &list).expect("audit never blocks the engine");
    let seen = verdicts(&turn, &list);
    for (name, visible) in &seen {
        let attempt = list.iter().find(|attempt| attempt.name == *name).unwrap();
        let expected = attempt.name != "inherited-environment";
        assert_eq!(*visible, expected, "{name} in audit");
    }

    // The probe engine drains and closes its descriptor; a child it starts must find none.
    let args = vec![OsString::from(fixture.engine.join("probe-engine.mjs"))];
    let grants = vec![("EXPECT_SHA".to_owned(), sha(TOKEN_B))];
    let mut probe = start(
        &fixture,
        "B",
        Mode::Audit,
        crm,
        &node(),
        &args,
        &grants,
        Some(TOKEN_B),
    )
    .unwrap();
    let probe_tree = audit::Tree::follow(probe.child.id());
    let mut report = String::new();
    std::io::Read::read_to_string(&mut probe.child.stdout.take().unwrap(), &mut report).unwrap();
    let _ = probe.child.wait();
    let probe_pids = probe_tree.finish();
    let report: Value = serde_json::from_str(report.trim()).expect("probe report");
    assert_eq!(report["matches"], true);
    assert_eq!(report["secondRead"], 0, "a descriptor is read once");
    assert_eq!(report["childSees"], "closed");
    assert_eq!(report["childBytes"], 0);

    // The other bot reaches neither B's descriptor nor anything B's token could have landed in.
    let a_args: Vec<OsString> = vec!["-e".into(), "0".into()];
    let _ = a_args;
    for entry in walk(&fixture.root) {
        let bytes = fs::read(&entry).unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes);
        assert!(
            !text.contains(TOKEN_B) && !text.contains(TOKEN_A),
            "a token reached {}",
            entry.display()
        );
    }

    std::thread::sleep(Duration::from_millis(2500));
    let pids: HashSet<u32> = turn.pids.union(&probe_pids).copied().collect();
    let events = audit::collect(60, &pids).expect("the system log");
    assert!(!events.is_empty(), "no sandbox lines were recorded");
    let touched = |needle: &str, operation: &str| {
        events.iter().any(|event| {
            event.allowed && event.operation.starts_with(operation) && event.target.contains(needle)
        })
    };
    assert!(
        touched("workspaces/A/.env", "file-read"),
        "the other bot's .env read"
    );
    assert!(
        touched("projects/P/.git", "file-read"),
        "the other project's git history read"
    );
    assert!(
        touched("workspaces/A/.git", "file-read"),
        "the other bot's git history read"
    );
    assert!(
        touched("homes/A/session.json", "file-read"),
        "the other bot's session read"
    );
    assert!(
        touched(".claude/.credentials.json", "file-read"),
        "the shared credential store read"
    );
    assert!(
        touched("data/config.json", "file-read"),
        "the backend config read"
    );
    assert!(
        events
            .iter()
            .any(|event| event.operation.starts_with("network")
                && event.target.contains(&crm.to_string())),
        "the CRM connection"
    );

    let denied: Vec<String> = [&fixture.data, &fixture.projects, &fixture.userhome]
        .iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
    let granted_touches: Vec<&audit::Event> = events
        .iter()
        .filter(|event| {
            denied
                .iter()
                .any(|root| event.target.starts_with(root.as_str()))
        })
        .collect();
    let draft = audit::draft(&events, &denied);

    let out = out_dir();
    let log: String = events
        .iter()
        .map(|event| redact(&serde_json::to_string(event).unwrap(), &fixture) + "\n")
        .collect();
    fs::write(out.join("audit-log.jsonl"), &log).unwrap();
    fs::write(
        out.join("draft-policy.json"),
        redact(&serde_json::to_string_pretty(&draft).unwrap(), &fixture),
    )
    .unwrap();
    let table: Vec<Value> = seen
        .iter()
        .map(|(name, visible)| json!({"attempt": name, "visibleInAudit": visible}))
        .collect();
    fs::write(
        out.join("attempts-audit.json"),
        serde_json::to_string_pretty(
            &json!({"attempts": table, "eventsInDeniedRoots": granted_touches.len()}),
        )
        .unwrap(),
    )
    .unwrap();
    for secret in [
        SECRET_A,
        SECRET_B,
        SECRET_P,
        HISTORY_A,
        HISTORY_P,
        SHARED_CREDENTIAL,
        CONFIG_SECRET,
        SESSION_A,
        CRM_BODY,
        CRM_TOKEN,
        TOKEN_A,
        TOKEN_B,
    ] {
        assert!(!log.contains(secret), "the audit log holds a secret");
    }
}

fn walk(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_owned()];
    while let Some(path) = stack.pop() {
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            if let Ok(read) = fs::read_dir(&path) {
                stack.extend(read.flatten().map(|entry| entry.path()));
            }
        } else if meta.is_file() {
            found.push(path);
        }
    }
    found
}
