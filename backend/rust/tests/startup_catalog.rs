#![cfg(unix)]

#[path = "../src/test_upstream.rs"]
mod test_upstream;

use omb_backend::engine::startup_catalog::{
    CacheEntry, ModelCatalog, read, write, write_official_codex,
};
use serde_json::{Value, json};
use std::fs;
use std::io::{ErrorKind, Write};
use std::os::unix::fs::symlink;
use std::process::{Command, Stdio};

#[test]
fn cancelled_official_publication_unlinks_stage_and_preserves_previous_catalog() {
    let temp = tempfile::tempdir().unwrap();
    let root = fs::File::open(temp.path()).unwrap();
    let dir = temp.path().join("providers/codex-official");
    let cache = dir.join("models.json");
    let catalog = ModelCatalog::from_value(json!({
        "default": "test", "options": [{"id": "test", "label": "Test"}]
    }))
    .unwrap();
    assert!(write_official_codex(&root, &catalog, 1.0, "old", || true).unwrap());
    let old = fs::read(&cache).unwrap();
    let published = write_official_codex(&root, &catalog, 2.0, "new", || {
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        assert_eq!(fs::read(&cache).unwrap(), old);
        false
    })
    .unwrap();
    assert!(!published);
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    assert_eq!(fs::read(&cache).unwrap(), old);
}

const ORACLE: &str = r#"
import { writeFileSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { buildStamp } from './server/environment.ts';
import {
  openStartupModelCatalog, readStartupModelCacheEntry,
  unconfirmedModelCatalog, writeStartupModelCache,
} from './server/startup-model-catalog.ts';

const { count, cases } = JSON.parse(readFileSync(0, 'utf8'));
const workspace = process.env.OMB_DATA_DIR;
const build = buildStamp();
const raw = Array.from({length: count}, (_, i) => readStartupModelCacheEntry('raw-' + i));
const rust = raw.map((_, i) => readStartupModelCacheEntry('rust-' + i));
const invalidJson = readStartupModelCacheEntry('invalid');
const catalog = raw[0].catalog;
writeStartupModelCache('confirmed', catalog, { observedAt: 1735689600123 });
unconfirmedModelCatalog(catalog);
writeStartupModelCache('unconfirmed', catalog, { observedAt: 1735689600123 });

writeFileSync(join(workspace, 'bots.json'), '[{}]');
const decisions = [];
for (const [i, { now, checkedAt, sameBuild, mtime, reopened }] of cases.entries()) {
  const instanceId = 'fresh-' + i;
  writeFileSync(join(workspace, 'providers', 'engine-models', instanceId + '.json'),
    JSON.stringify({ ...catalog, build: sameBuild ? build : 'older-build', checkedAt }));
  const entry = readStartupModelCacheEntry(instanceId);
  let refreshes = 0;
  const open = (refresh) => openStartupModelCatalog({
    instanceId, use: () => {}, current: () => catalog, refresh,
    modelConfigMtimeMs: () => mtime ?? undefined, now, small: false,
  });
  if (reopened) {
    const first = open(async () => { throw new Error('do not change fixture'); });
    await (first.pending ?? first);
  }
  const decision = open(async () => { refreshes++; });
  await (decision.pending ?? decision);
  decisions.push({ entry, fresh: refreshes === 0 });
}
process.stdout.write(JSON.stringify({ raw, rust, invalidJson, build, decisions }));
"#;

#[test]
fn cache_switchback_and_freshness_match_pinned_node() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("providers/engine-models");
    fs::create_dir_all(&dir).unwrap();
    let raw = [
        json!({
            "default": "m", "checkedAt": 99.5, "build": "release",
            "options": [
                {"id": "m", "label": "Model 🐭", "provider": "vendor", "contextWindow": 3000,
                 "custom": true, "loaded": true, "orgBlocked": true, "needsCliUpdate": "1.2",
                 "effortLevels": ["none", "low", "bogus", "medium", "high", "xhigh", "max", "ultra", "low", 4],
                 "variants": [null, {"id":"v", "label":"Variant", "color":"red"}, {"id":"broken"}],
                 "unknown": "discard"},
                {"id": "", "label": "", "contextWindow": -3.5, "custom": false, "loaded": "true",
                 "orgBlocked": 1, "provider": null, "needsCliUpdate": true,
                 "effortLevels": ["bogus"], "variants": [false]}
            ]
        }),
        json!({"default": "", "options":[{"id":"m", "label":"M"}], "checkedAt":"100", "build":42}),
        json!({"default": "m", "options":[{"id":"m", "label":"M", "variants":{}, "effortLevels":"low"}]}),
        json!({"default": "m", "options":[]}),
        json!({"default": 42, "options":[{"id":"m", "label":"M"}]}),
        json!({"default": "m", "options":[{"id":"m","label":"M"},{"id":"x","label":false}]}),
        json!({"default": "m", "options":[{"label":"M"}]}),
        json!(["m", {"id":"m","label":"M"}]),
        json!(null),
    ];
    for (index, value) in raw.iter().enumerate() {
        fs::write(dir.join(format!("raw-{index}.json")), value.to_string()).unwrap();
        if let Some(entry) = read(temp.path(), &format!("raw-{index}")).unwrap() {
            write(
                temp.path(),
                &format!("rust-{index}"),
                &entry.catalog,
                99.5,
                "switchback",
                index == 0,
            )
            .unwrap();
        }
    }
    fs::write(dir.join("invalid.json"), b"{x").unwrap();

    const NOW: f64 = 1_735_689_600_123.0;
    const FRESH_MS: f64 = 21_600_000.0;
    let cases: Vec<Value> = [
        (Some(NOW), true, None, false),
        (Some(NOW + 1.0), true, None, false),
        (Some(NOW - FRESH_MS + 1.0), true, None, false),
        (Some(NOW - FRESH_MS), true, None, false),
        (Some(NOW - 1.0), true, Some(NOW - 1.0), false),
        (Some(NOW - 1.0), true, Some(NOW), false),
        (Some(NOW - 1.0), false, None, false),
        (Some(NOW - 1.0), true, None, true),
        (Some(0.0), true, None, false),
        (None, true, None, false),
    ]
    .into_iter()
    .map(|(checked_at, same_build, mtime, reopened)| {
        json!({"now": NOW, "checkedAt": checked_at, "sameBuild": same_build,
               "mtime": mtime, "reopened": reopened})
    })
    .collect();

    let mut oracle = Command::new("node")
        .args([
            "--experimental-strip-types",
            "--input-type=module",
            "-e",
            ORACLE,
        ])
        .current_dir(test_upstream::root())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", temp.path())
        .env("OMB_DATA_DIR", temp.path())
        .env("OMB_DISABLE_MODEL_MANIFEST_FETCH", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    oracle
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(&json!({"count":raw.len(), "cases":cases})).unwrap())
        .unwrap();
    let output = oracle.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let expected: Value = serde_json::from_slice(&output.stdout).unwrap();
    let build = expected["build"].as_str().unwrap();

    for index in 0..raw.len() {
        let entry = read(temp.path(), &format!("raw-{index}")).unwrap();
        let before = &expected["raw"][index];
        let after = &expected["rust"][index];
        let Some(entry) = entry else {
            assert!(before.is_null() && after.is_null(), "invalid case {index}");
            continue;
        };
        let catalog = serde_json::to_value(&entry.catalog).unwrap();
        assert_eq!(catalog, before["catalog"], "raw case {index}");
        assert_eq!(entry.checked_at, before["checkedAt"].as_f64());
        assert_eq!(entry.build.as_deref(), before["build"].as_str());
        assert_eq!(catalog, after["catalog"], "switchback case {index}");
        assert_eq!(
            after["checkedAt"].as_f64().unwrap(),
            if index == 0 { 99.5 } else { 0.0 }
        );
        assert_eq!(after["build"], "switchback");
    }
    assert!(expected["invalidJson"].is_null());
    assert_eq!(read(temp.path(), "invalid").unwrap(), None);
    for (id, checked_at) in [("confirmed", NOW), ("unconfirmed", 0.0)] {
        let entry = read(temp.path(), id).unwrap().unwrap();
        assert_eq!(entry.checked_at, Some(checked_at));
        assert_eq!(entry.build.as_deref(), Some(build));
        assert_eq!(
            serde_json::to_value(&entry.catalog).unwrap(),
            expected["raw"][0]["catalog"]
        );
    }
    for (index, case) in cases.iter().enumerate() {
        let oracle = &expected["decisions"][index];
        let mut entry = oracle["entry"]["catalog"].clone();
        entry["checkedAt"] = oracle["entry"]["checkedAt"].clone();
        entry["build"] = oracle["entry"]["build"].clone();
        let entry = CacheEntry::from_value(entry).unwrap();
        assert_eq!(
            entry.fresh(
                NOW,
                build,
                case["reopened"].as_bool().unwrap(),
                case["mtime"].as_f64()
            ),
            oracle["fresh"].as_bool().unwrap(),
            "freshness case {index} {case}"
        );
    }
}

#[test]
fn unsafe_paths_and_failed_replacement_preserve_other_data() {
    let temp = tempfile::tempdir().unwrap();
    let external = tempfile::tempdir().unwrap();
    let cache =
        CacheEntry::from_value(json!({"default":"m", "options":[{"id":"m","label":"M"}]})).unwrap();
    let data = temp.path();
    let store = |id| write(data, id, &cache.catalog, 10.0, "build", true);
    let sentinel = external.path().join("untouched.json");
    fs::write(&sentinel, "keep").unwrap();

    assert_eq!(read(data, "missing").unwrap(), None);
    assert_eq!(
        store("../untouched").unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    symlink(external.path(), data.join("providers")).unwrap();
    assert!(read(data, "untouched").is_err());
    assert!(store("untouched").is_err());
    assert_eq!(fs::read_dir(external.path()).unwrap().count(), 1);
    fs::remove_file(data.join("providers")).unwrap();

    store("safe").unwrap();
    let dir = data.join("providers/engine-models");
    symlink(&sentinel, dir.join("untouched.json")).unwrap();
    assert!(read(data, "untouched").is_err());
    store("untouched").unwrap();
    assert_eq!(fs::read_to_string(&sentinel).unwrap(), "keep");
    assert_eq!(
        read(data, "untouched").unwrap().unwrap().catalog,
        cache.catalog
    );

    fs::File::create(dir.join("oversized.json"))
        .unwrap()
        .set_len(4 * 1024 * 1024 + 1)
        .unwrap();
    assert_eq!(
        read(data, "oversized").unwrap_err().kind(),
        ErrorKind::FileTooLarge
    );
    fs::create_dir(dir.join("occupied.json")).unwrap();
    fs::write(dir.join("occupied.json/sentinel"), "keep").unwrap();
    assert!(store("occupied").is_err());
    assert_eq!(
        fs::read_to_string(dir.join("occupied.json/sentinel")).unwrap(),
        "keep"
    );
    assert!(fs::read_dir(dir).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".tmp")
    }));
}
