#![cfg(unix)]

use omb_backend::engine::engine_status;
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::Value;
use std::{fs, path::Path, process::Command};

#[test]
fn saved_status_matches_the_pinned_reader_on_node_written_and_legacy_files() {
    let root = tempfile::tempdir().unwrap();
    for name in ["historical", "broken", "missing"] {
        fs::create_dir_all(root.path().join(name).join("providers")).unwrap();
    }
    let output = Command::new("node")
        .arg(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../verification/fixtures/engine-status.mjs"),
        )
        .arg(root.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let fixture: Value = serde_json::from_slice(&output.stdout).unwrap();
    for (name, expected) in fixture["expected"].as_object().unwrap() {
        let lease = WorkspaceLease::acquire(&root.path().join(name)).unwrap();
        let data = lease.open_root().unwrap();
        let actual = engine_status::read(&data, |id| {
            let target = fixture["targets"].get(id)?;
            Some((target[0].as_str()?, target[1].as_str()))
        });
        assert_eq!(serde_json::to_value(actual).unwrap(), *expected, "{name}");
    }
    assert_eq!(fixture["expected"]["written"].as_array().unwrap().len(), 2);
    assert_eq!(
        fixture["expected"]["historical"].as_array().unwrap().len(),
        15
    );
}

#[test]
fn saved_status_refuses_linked_provider_paths_and_oversized_files() {
    use std::os::unix::fs::symlink;

    let root = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let lease = WorkspaceLease::acquire(root.path()).unwrap();
    let data = lease.open_root().unwrap();
    let providers = root.path().join("providers");
    let fixture = r#"{"engines":[{"instanceId":"codex","driverKind":"codex","snapshot":{"state":"available"}}]}"#;
    let target = |_: &str| Some(("codex", None));
    let outside = other.path().join("engine-status.json");
    fs::write(&outside, fixture).unwrap();
    symlink(other.path(), &providers).unwrap();
    assert!(engine_status::read(&data, target).is_empty());
    fs::remove_file(&providers).unwrap();
    fs::create_dir(&providers).unwrap();
    let status = providers.join("engine-status.json");
    symlink(&outside, &status).unwrap();
    assert!(engine_status::read(&data, target).is_empty());
    fs::remove_file(&status).unwrap();
    fs::write(&status, fixture).unwrap();
    assert_eq!(engine_status::read(&data, target).len(), 1);
    let mut oversized = fixture.as_bytes().to_vec();
    oversized.resize(4 * 1024 * 1024 + 1, b' ');
    fs::write(&status, oversized).unwrap();
    assert!(engine_status::read(&data, target).is_empty());
}
