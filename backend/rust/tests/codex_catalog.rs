#![cfg(unix)]

#[path = "../src/test_upstream.rs"]
mod test_upstream;

use omb_backend::engine::codex_catalog;
use serde_json::Value;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::time::Duration;
use tokio::process::Command;

const ORACLE: &str = r#"
import { readCodexAppServerModelCatalog } from './server/drivers/codex-catalog.ts';
process.stdout.write(JSON.stringify(await readCodexAppServerModelCatalog(process.argv[1], process.env)));
"#;

const SCRIPTED_CLI: &str = r#"#!/usr/bin/env node
import { createInterface } from 'node:readline';
import assert from 'node:assert/strict';
assert.deepEqual(process.argv.slice(2), ['app-server']);
const pages = [
  {
    data: [
      { id: 'blocked', hidden: true, isDefault: true },
      { id: '-malformed', isDefault: true },
      { id: 'test.model', displayName: ' Test Model ', isDefault: true,
        supportedReasoningEfforts: ['high', { effort: 'low' }, null,
          { reasoningEffort: 'xhigh', effort: 'medium' }, 'high', 'unknown', { reasoningEffort: null, effort: 'none' }],
        defaultServiceTier: 'regular',
        serviceTiers: [
          { id: 'regular', name: 'Fast default' }, { id: 'priority', name: ' Fast ' },
          { id: 'priority', name: ' Fast duplicate ' }, { id: 'slow', name: 'Slow' },
          { id: 'ultra', name: 'Ultrafast' }, { id: '-bad', name: 'Fast bad' }
        ] },
      { id: 'test.model+priority', displayName: 'Duplicate tier' }
    ],
    nextCursor: 'second',
  },
  {
    data: [
      { id: 'a/b::model+fast', displayName: ' ', isDefault: true,
        serviceTiers: [{ id: 'ultra', name: 'Fast' }] },
      { id: 'test.model', displayName: 'Duplicate row' },
      { id: 'z', displayName: '雪', supportedReasoningEfforts: [false, 3, {}] },
    ],
    nextCursor: 'second',
  },
];
const send = (message) => process.stdout.write(JSON.stringify(message) + '\n');
let step = 0;
for await (const line of createInterface({ input: process.stdin })) {
  const request = JSON.parse(line);
  switch (step++) {
    case 0:
      assert.equal(request.method, 'initialize');
      assert.deepEqual(request.params, { clientInfo: { name: 'openmausbot', version: '1' } });
      process.stdout.write('banner without JSON\n');
      send({ id: 9000, result: { ignored: true } });
      send({ id: request.id, result: {} });
      break;
    case 1:
      assert.equal(request.method, 'initialized');
      assert.equal(request.id, undefined);
      break;
    case 2:
    case 3: {
      assert.equal(request.method, 'model/list');
      const index = step - 3;
      assert.deepEqual(request.params, { cursor: index ? 'second' : null, limit: 100 });
      send({ method: 'catalog/notification', params: {} });
      process.stdout.write('{"id":' + request.id);
      process.stdout.write(',"result":' + JSON.stringify(pages[index]) + '}\n');
      break;
    }
    default:
      assert.fail('repeated cursor should finish');
  }
}
"#;

fn isolated<'a>(command: &'a mut Command, home: &Path) -> &'a mut Command {
    command
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", home)
        .env("CODEX_HOME", home)
        .env("TMPDIR", home)
}

async fn compare(executable: &Path, home: &Path) -> Value {
    let rust_home = home.join("rust");
    let node_home = home.join("node");
    fs::create_dir(&rust_home).unwrap();
    fs::create_dir(&node_home).unwrap();
    let mut codex = Command::new(executable);
    isolated(&mut codex, &rust_home)
        .arg("app-server")
        .current_dir(&rust_home);
    let actual = codex_catalog::read(&mut codex, Duration::from_secs(8))
        .await
        .unwrap()
        .expect("Rust discovered models");
    let mut node = Command::new("node");
    let output = isolated(&mut node, &node_home)
        .args([
            "--experimental-strip-types",
            "--input-type=module",
            "-e",
            ORACLE,
        ])
        .arg(executable)
        .current_dir(test_upstream::root())
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let expected: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(serde_json::to_value(actual).unwrap(), expected);
    expected
}

#[tokio::test]
async fn pages_tiers_effort_and_default_match_pinned_node() {
    let fixture = tempfile::tempdir().unwrap();
    let program = fixture.path().join("codex-catalog-fixture");
    let source = fixture.path().join("source");
    fs::write(&source, SCRIPTED_CLI).unwrap();
    // Linux refuses to run a file while a process another test forked still holds it open for writing.
    let installed = Command::new("/usr/bin/install")
        .args(["-m", "700"])
        .args([&source, &program])
        .status()
        .await
        .unwrap();
    assert!(installed.success());
    let catalog = compare(&program, fixture.path()).await;
    assert_eq!(catalog["options"].as_array().unwrap().len(), 5);
    assert_eq!(catalog["default"], "a/b::model+fast");
}

#[tokio::test]
async fn exhausted_read_and_output_budgets_stop_the_probe() {
    let mut silent = Command::new("/bin/sleep");
    silent.arg("10");
    let failed = codex_catalog::read(&mut silent, Duration::from_millis(50))
        .await
        .unwrap_err();
    assert_eq!(failed.kind(), ErrorKind::TimedOut);

    let mut excessive_output = Command::new("/bin/sh");
    excessive_output.args(["-c", "exec /bin/dd if=/dev/zero bs=1048576 count=5"]);
    let failed = codex_catalog::read(&mut excessive_output, Duration::from_secs(5))
        .await
        .unwrap_err();
    assert_eq!(failed.kind(), ErrorKind::FileTooLarge);
}

#[tokio::test]
async fn cancelling_model_discovery_stops_the_child_and_its_process_group() {
    let fixture = tempfile::tempdir().unwrap();
    let pids_file = fixture.path().join("pids");
    let mut command = Command::new("/bin/sh");
    command
        .args([
            "-c",
            r#"/bin/sleep 30 & printf '%s %s\n' "$$" "$!" > "$PIDS"; wait"#,
        ])
        .env("PIDS", &pids_file);
    let lookup =
        tokio::spawn(
            async move { codex_catalog::read(&mut command, Duration::from_secs(20)).await },
        );
    let pids = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(line) = fs::read_to_string(&pids_file)
                && line.ends_with('\n')
            {
                break line
                    .split_whitespace()
                    .map(str::to_owned)
                    .collect::<Vec<_>>();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(pids.len(), 2);
    lookup.abort();
    assert!(lookup.await.unwrap_err().is_cancelled());

    for pid in pids {
        let stopped = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let status = Command::new("ps")
                    .args(["-o", "stat=", "-p", &pid])
                    .output()
                    .await
                    .unwrap();
                if !status.status.success()
                    || String::from_utf8_lossy(&status.stdout)
                        .trim_start()
                        .starts_with('Z')
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        if stopped.is_err() {
            let id = rustix::process::Pid::from_raw(pid.parse().unwrap()).unwrap();
            let _ = rustix::process::kill_process(id, rustix::process::Signal::KILL);
            panic!("probe process {pid} is still running");
        }
    }
}

#[tokio::test]
#[ignore = "requires an installed Codex CLI and a network-denied test environment"]
async fn installed_codex_matches_the_pinned_model_discovery() {
    assert_eq!(
        std::net::TcpStream::connect(("127.0.0.1", 9))
            .unwrap_err()
            .kind(),
        ErrorKind::PermissionDenied
    );
    let fixture = tempfile::tempdir().unwrap();
    let executable =
        std::env::var_os("OMB_TEST_CODEX_CLI").expect("path to the installed Codex CLI");
    let catalog = compare(Path::new(&executable), fixture.path()).await;
    eprintln!(
        "default {} and {} models",
        catalog["default"],
        catalog["options"].as_array().unwrap().len()
    );
}
