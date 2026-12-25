//! The startup read of Hermes' models runs `hermes acp` in the background: the port is announced meanwhile, a Hermes
//! that never answers is ended with everything it started, and so is one still running when the server stops.
#![cfg(unix)]

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const HERMES: &str = r#"#!/bin/sh
[ "$1" = acp ] || { echo 1.0.0; exit 0; }
env > "$HOME/hermes.env"
echo $$ > "$HOME/hermes.pid"
sleep 600 &
echo $! > "$HOME/hermes-child.pid"
cat > /dev/null
"#;

/// A made-up key in the shape the desktop app hands over.
const SIGN_IN_KEY: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    _directory: tempfile::TempDir,
}

fn fixture() -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("data");
    let home = directory.path().join("home");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(home.join(".hermes")).unwrap();
    let upstream = std::env::var_os("OMB_VERIFY_UPSTREAM_SOURCE")
        .expect("run Cargo tests through node verification/with-upstream.mjs");
    let seeded = Command::new("node")
        .arg(Path::new(&upstream).join("backend/rust/tests/fixtures/task-rollback.mjs"))
        .arg(&root)
        .args(["seed-http", "11111111-1111-4111-8111-111111111111"])
        .env_clear()
        .env("HOME", &root)
        .env("OMB_DATA_DIR", &root)
        .env("OMB_THREAD_ROWS", "off")
        .env("PATH", std::env::var_os("PATH").unwrap())
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(seeded.success());
    fs::write(
        root.join("environment-id"),
        "22222222-2222-4222-8222-222222222222",
    )
    .unwrap();
    let cli = home.join("hermes");
    fs::write(&cli, HERMES).unwrap();
    fs::set_permissions(&cli, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    fs::write(
        home.join(".hermes/config.yaml"),
        "model:\n  default: gpt-fixture\n  provider: openrouter\n",
    )
    .unwrap();
    fs::write(
        root.join("config.json"),
        format!(
            r#"{{"instances":{{"hermes":{{"driver":"hermesAgent","config":{{"cli":"{}"}}}}}}}}"#,
            cli.display()
        ),
    )
    .unwrap();
    Fixture {
        root,
        home,
        _directory: directory,
    }
}

fn start(fixture: &Fixture, timeout_ms: &str) -> (Child, Instant) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_omb-backend"))
        .env_clear()
        .env("HOME", &fixture.home)
        .env("PATH", "/usr/bin:/bin")
        .env("OMB_DESKTOP_PARENT", "1")
        .env("OMB_DATA_DIR", &fixture.root)
        .env("HERMES_ACP_MODELS_TIMEOUT_MS", timeout_ms)
        .env("OMB_MCP_SIGN_IN_KEY", SIGN_IN_KEY)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let began = Instant::now();
    let token = "o".repeat(43);
    writeln!(
        child.stdin.take().unwrap(),
        r#"{{"type":"openmausbot:desktop-mutation-token","token":"{token}"}}"#
    )
    .unwrap();
    let (announced, line) = std::sync::mpsc::channel();
    let output = child.stdout.take().unwrap();
    std::thread::spawn(move || {
        let mut line = String::new();
        BufReader::new(output).read_line(&mut line).unwrap();
        let _ = announced.send(line);
    });
    let Ok(line) = line.recv_timeout(Duration::from_secs(10)) else {
        let _ = child.kill();
        panic!("the port was not announced within 10 s");
    };
    assert!(
        line.starts_with("openmausbot server on http://127.0.0.1:"),
        "{line}"
    );
    (child, began)
}

fn wait_for(what: &str, limit: Duration, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + limit;
    while !done() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn pid(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|text| text.trim().to_owned())
}

fn alive(pid: &str) -> bool {
    Command::new("kill")
        .args(["-0", pid])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
}

#[test]
fn a_hermes_that_never_answers_is_ended_with_its_children_after_the_timeout() {
    let fixture = fixture();
    let (mut server, began) = start(&fixture, "2000");
    let hermes = fixture.home.join("hermes.pid");
    let child = fixture.home.join("hermes-child.pid");
    wait_for("Hermes to be asked", Duration::from_secs(10), || {
        pid(&child).is_some()
    });
    let (hermes, child) = (pid(&hermes).unwrap(), pid(&child).unwrap());
    assert!(
        began.elapsed() < Duration::from_millis(2000) || alive(&hermes),
        "the port was announced while Hermes was still being read"
    );
    wait_for("Hermes to be ended", Duration::from_secs(10), || {
        !alive(&hermes) && !alive(&child)
    });
    wait_for("the saved list", Duration::from_secs(10), || {
        fixture
            .root
            .join("providers/engine-models/hermes.json")
            .exists()
    });
    let saved: serde_json::Value = serde_json::from_slice(
        &fs::read(fixture.root.join("providers/engine-models/hermes.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(saved["default"], "hermes-default");
    assert_eq!(saved["options"][0]["label"], "gpt-fixture (Hermes config)");
    let _ = server.kill();
    let _ = server.wait();
}

#[test]
fn stopping_the_server_during_the_read_ends_hermes_and_its_children() {
    let fixture = fixture();
    let (mut server, _) = start(&fixture, "600000");
    let hermes = fixture.home.join("hermes.pid");
    let child = fixture.home.join("hermes-child.pid");
    wait_for("Hermes to be asked", Duration::from_secs(10), || {
        pid(&child).is_some()
    });
    let (hermes, child) = (pid(&hermes).unwrap(), pid(&child).unwrap());
    assert!(alive(&hermes) && alive(&child));
    Command::new("kill")
        .args(["-TERM", &server.id().to_string()])
        .status()
        .unwrap();
    let stopped = Instant::now();
    wait_for("the server to exit", Duration::from_secs(10), || {
        server.try_wait().unwrap().is_some()
    });
    wait_for("Hermes to be ended", Duration::from_secs(5), || {
        !alive(&hermes) && !alive(&child)
    });
    assert!(stopped.elapsed() < Duration::from_secs(10));
}

#[test]
fn an_engine_process_never_sees_the_sign_in_key() {
    let fixture = fixture();
    let (mut server, _) = start(&fixture, "600000");
    let child = fixture.home.join("hermes-child.pid");
    wait_for("Hermes to be asked", Duration::from_secs(10), || {
        pid(&child).is_some()
    });
    let seen = fs::read_to_string(fixture.home.join("hermes.env")).unwrap();
    assert!(seen.contains("HOME="), "Hermes wrote no environment");
    assert!(!seen.contains("OMB_MCP_SIGN_IN_KEY") && !seen.contains(SIGN_IN_KEY));
    Command::new("kill")
        .args(["-TERM", &server.id().to_string()])
        .status()
        .unwrap();
    wait_for("the server to exit", Duration::from_secs(10), || {
        server.try_wait().unwrap().is_some()
    });
}
