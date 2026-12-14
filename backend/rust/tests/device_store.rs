#![cfg(unix)]

#[path = "../src/test_upstream.rs"]
mod test_upstream;

use omb_backend::devices::{DeviceRoute, DeviceStore, PairingRegistration};
use serde_json::Value;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};

const NOW: u64 = 1_750_000_001_000;

fn node(directory: &Path, action: &str, input: &[u8]) -> Vec<u8> {
    let mut child = Command::new("node")
        .arg(test_upstream::root().join("backend/rust/tests/fixtures/companion-devices.mjs"))
        .arg(action)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").expect("Node on PATH"))
        .env("HOME", directory)
        .env("OMB_COMPANION_DIR", directory)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("run isolated Node Companion device store");
    child.stdin.take().unwrap().write_all(input).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "Node {action} exited unsuccessfully"
    );
    output.stdout
}

#[test]
fn node_and_rust_share_paired_device_records_across_switchback() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("devices.json");
    let fixture = node(directory.path(), "seed", b"");
    let expected: Value = serde_json::from_slice(&fixture).unwrap();
    let before = fs::read(&path).unwrap();
    let mut store = DeviceStore::open(directory.path(), NOW).unwrap();
    assert_eq!(
        serde_json::to_value(store.list().collect::<Vec<_>>()).unwrap(),
        expected["publicDevices"]
    );
    assert_eq!(fs::read(&path).unwrap(), before);

    let [retained, revoked, legacy] = ["retained", "revoked", "legacy"].map(|name| {
        (
            &expected[name]["id"],
            expected[name]["token"].as_str().unwrap(),
        )
    });
    for (id, token) in [retained, revoked, legacy] {
        assert_eq!(store.authenticate(token).unwrap().id, id.as_str().unwrap());
        assert!(store.authenticate(&format!("{token}x")).is_none());
    }
    let retained_id = retained.0.as_str().unwrap();
    assert!(store.set_route(retained_id, DeviceRoute::Local).unwrap());
    assert!(store.set_cloud_desktop_access(retained_id, false).unwrap());
    assert!(store.mark_encrypted(retained_id, NOW).unwrap());
    assert!(
        store
            .mark_encrypted(legacy.0.as_str().unwrap(), NOW)
            .unwrap()
    );
    assert!(store.revoke(revoked.0.as_str().unwrap()).unwrap());
    assert!(!store.revoke(revoked.0.as_str().unwrap()).unwrap());
    assert!(store.authenticate(revoked.1).is_none());

    let saved = fs::read_to_string(&path).unwrap();
    for (_, token) in [retained, revoked, legacy] {
        assert!(!saved.contains(token));
    }
    assert_eq!(
        fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        directory.path().metadata().unwrap().permissions().mode() & 0o777,
        0o700
    );
    drop(store);
    node(directory.path(), "verify", &fixture);
    let store = DeviceStore::open(directory.path(), NOW).unwrap();
    assert!(store.authenticate(legacy.1).is_none());
    assert!(store.authenticate(retained.1).is_some());
}

#[test]
fn failed_writes_preserve_the_current_fleet_and_retry_the_encryption_ratchet() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("devices.json");
    let backup = directory.path().join("saved-fixture");
    let fixture = node(directory.path(), "seed", b"");
    let expected: Value = serde_json::from_slice(&fixture).unwrap();
    let id = expected["legacy"]["id"].as_str().unwrap();
    let token = expected["legacy"]["token"].as_str().unwrap();

    let mut store = DeviceStore::open(directory.path(), NOW).unwrap();
    assert!(matches!(
        DeviceStore::open(directory.path(), NOW),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock
    ));
    fs::rename(&path, &backup).unwrap();
    fs::create_dir(&path).unwrap();

    assert!(store.revoke(id).is_err());
    assert!(store.set_route(id, DeviceRoute::Local).is_err());
    assert!(store.set_browser_control_access(id, true).is_err());
    let device = store.authenticate(token).unwrap();
    assert!(device.routes == DeviceRoute::Any);
    assert!(!device.browser_control_access);
    assert!(store.mark_encrypted(id, NOW).is_err());
    assert_eq!(
        store.authenticate(token).unwrap().e2e_at.as_ref().unwrap(),
        &NOW.into()
    );
    assert!(store.mark_encrypted(id, NOW + 1).is_err());

    fs::remove_dir(&path).unwrap();
    fs::rename(&backup, &path).unwrap();
    assert!(store.mark_encrypted(id, NOW + 2).unwrap());
    drop(store);
    let mut store = DeviceStore::open(directory.path(), NOW).unwrap();
    assert_eq!(
        store.authenticate(token).unwrap().e2e_at.as_ref().unwrap(),
        &NOW.into()
    );
    assert!(store.revoke(id).unwrap());
    assert!(store.authenticate(token).is_none());
}

#[test]
fn device_trust_matches_every_reachable_ratchet_transition() {
    use std::collections::{HashSet, VecDeque};

    #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
    enum Trust {
        Legacy,
        Encrypted,
        Revoked,
    }
    #[derive(Clone, Copy, Debug)]
    enum Action {
        Encrypt { writable: bool },
        Revoke { writable: bool },
        Restart,
    }
    #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
    struct State {
        disk: Trust,
        live: Trust,
    }
    use Action::*;
    use Trust::*;
    const ACTIONS: [Action; 5] = [
        Encrypt { writable: true },
        Encrypt { writable: false },
        Revoke { writable: true },
        Revoke { writable: false },
        Restart,
    ];
    let step = |mut state: State, action| {
        let result = match action {
            Restart => {
                state.live = state.disk;
                Ok(true)
            }
            _ if state.live == Revoked => Ok(false),
            Encrypt { writable } => {
                state.live = Encrypted;
                if writable || state.disk == Encrypted {
                    state.disk = Encrypted;
                    Ok(true)
                } else {
                    Err(())
                }
            }
            Revoke { writable: true } => {
                state = State {
                    disk: Revoked,
                    live: Revoked,
                };
                Ok(true)
            }
            Revoke { writable: false } => Err(()),
        };
        (state, result)
    };
    let initial = State {
        disk: Legacy,
        live: Legacy,
    };
    let mut states = HashSet::from([initial]);
    let mut pending = VecDeque::from([(initial, Vec::new())]);
    while let Some((state, prefix)) = pending.pop_front() {
        for action in ACTIONS {
            let (next, _) = step(state, action);
            let trace: Vec<_> = prefix.iter().copied().chain([action]).collect();
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("devices.json");
            let saved = directory.path().join("saved-devices");
            let mut store = DeviceStore::open(directory.path(), NOW).unwrap();
            let credential = store.open_pairing(NOW).unwrap().token().to_owned();
            let paired = store
                .redeem_pairing(&credential, "Phone", None, None, NOW)
                .unwrap();
            let id = &paired.receipt.device.id;
            let token = paired.receipt.token();
            let mut expected = initial;
            for event in &trace {
                let fail = matches!(
                    event,
                    Encrypt { writable: false } | Revoke { writable: false }
                );
                if fail {
                    fs::rename(&path, &saved).unwrap();
                    fs::create_dir(&path).unwrap();
                }
                let result = match event {
                    Encrypt { .. } => store.mark_encrypted(id, NOW + 1).map_err(|_| ()),
                    Revoke { .. } => store.revoke(id).map_err(|_| ()),
                    Restart => {
                        drop(store);
                        store = DeviceStore::open(directory.path(), NOW + 2).unwrap();
                        Ok(true)
                    }
                };
                if fail {
                    fs::remove_dir(&path).unwrap();
                    fs::rename(&saved, &path).unwrap();
                }
                let (after, outcome) = step(expected, *event);
                assert_eq!(result, outcome, "{trace:?}");
                let live = store.authenticate(token).map_or(Revoked, |device| {
                    if device.e2e_at.is_some() {
                        Encrypted
                    } else {
                        Legacy
                    }
                });
                let disk: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                let disk = disk["devices"]
                    .as_array()
                    .unwrap()
                    .first()
                    .map_or(Revoked, |device| {
                        if device["e2eAt"].is_number() {
                            Encrypted
                        } else {
                            Legacy
                        }
                    });
                assert_eq!(State { disk, live }, after, "{trace:?}");
                expected = after;
            }
            if states.insert(next) {
                pending.push_back((next, trace));
            }
        }
    }
    assert_eq!(states.len(), 4);
}

#[test]
fn corrupt_and_oversized_device_stores_are_refused_and_left_intact() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("devices.json");
    for contents in [
        b"null".to_vec(),
        b"{ not json".to_vec(),
        b"{\"devices\":{}}".to_vec(),
        vec![b'x'; 130 * 1024],
    ] {
        fs::write(&path, &contents).unwrap();
        assert!(DeviceStore::open(directory.path(), NOW).is_err());
        assert_eq!(fs::read(&path).unwrap(), contents);
    }
}

#[test]
fn a_node_label_at_the_utf16_limit_keeps_the_device_and_label() {
    let directory = tempfile::tempdir().unwrap();
    let fixture = node(directory.path(), "seed-unicode", b"");
    let expected: Value = serde_json::from_slice(&fixture).unwrap();
    let id = expected["id"].as_str().unwrap();
    let token = expected["token"].as_str().unwrap();
    let mut store = DeviceStore::open(directory.path(), NOW).unwrap();
    assert_eq!(store.authenticate(token).unwrap().id, id);
    assert!(store.set_browser_control_access(id, true).unwrap());
    drop(store);
    node(directory.path(), "verify-unicode", &fixture);
}

#[test]
fn pairing_windows_and_retry_transitions_match_node() {
    use serde_json::json;

    let baseline = tempfile::tempdir().unwrap();
    #[derive(serde::Deserialize)]
    struct Reference {
        events: Value,
        name: Box<serde_json::value::RawValue>,
    }
    let reference: Reference =
        serde_json::from_slice(&node(baseline.path(), "pairing-transitions", b"")).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let mut store = DeviceStore::open(directory.path(), NOW).unwrap();
    let mut events = Vec::new();
    let request = Some("retry-request-0001");
    let wrong = |store: &mut DeviceStore, now| match store.redeem_pairing(
        "not-a-credential",
        "Wrong",
        None,
        None,
        now,
    ) {
        Err(error) => json!(error.code()),
        Ok(_) => panic!("incorrect credential redeemed pairing"),
    };

    let original = store.open_pairing(NOW).unwrap();
    let original_token = original.token().to_owned();
    let expiry = original.expires_at;
    events.push(wrong(&mut store, NOW));
    let renewed_token = store.renew_pairing(NOW).unwrap().token().to_owned();
    let label = format!("{}😀", "a".repeat(59));
    let paired = store
        .redeem_pairing(&original_token, &label, request, None, NOW)
        .unwrap();
    let replay = store
        .redeem_pairing(&original_token, "Ignored", request, None, NOW)
        .unwrap();
    events.push(json!(paired.receipt.token() == replay.receipt.token()));
    for (token, time) in [(&renewed_token, NOW), (&original_token, expiry)] {
        let Err(error) = store.redeem_pairing(token, "Ignored", request, None, time) else {
            panic!("burned or expired credential redeemed pairing");
        };
        events.push(json!(error.code()));
    }
    let previous = store.open_pairing(expiry).unwrap().token().to_owned();
    events.push(wrong(&mut store, expiry));
    let newest = store.renew_pairing(expiry).unwrap().token().to_owned();
    events.push(json!(store.close_pairing(Some(&previous), expiry)));
    events.push(json!(store.close_pairing(Some(&previous), expiry)));
    events.push(json!(store.pairing(expiry).unwrap().token() == newest));
    events.extend((0..6).map(|_| wrong(&mut store, expiry)));
    store.open_pairing(expiry).unwrap();
    events.push(wrong(&mut store, expiry));
    store.renew_pairing(expiry).unwrap();
    events.extend((0..5).map(|_| wrong(&mut store, expiry)));
    for _ in 1..20 {
        let token = store.open_pairing(expiry).unwrap().token().to_owned();
        store
            .redeem_pairing(&token, "Phone", None, None, expiry)
            .unwrap();
    }
    let at_capacity = store.open_pairing(expiry).unwrap().token().to_owned();
    let Err(error) = store.redeem_pairing(&at_capacity, "Another", None, None, expiry) else {
        panic!("pairing grew a full fleet");
    };
    events.push(json!(error.code()));
    events.push(wrong(&mut store, expiry));
    let replacement = store.redeem_pairing(
        &at_capacity,
        "Replacement",
        None,
        Some(paired.receipt.token()),
        expiry,
    );
    events.push(json!(replacement.is_ok()));
    events.push(json!(store.list().count()));
    assert_eq!(json!(events), reference.events);
    let device = serde_json::to_string(&paired.receipt.device).unwrap();
    assert!(device.contains(reference.name.get()));
    assert!(store.authenticate(paired.receipt.token()).is_none());
}

#[test]
fn pairing_replacement_is_atomic_and_node_can_reopen_the_receipt() {
    use serde_json::json;

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("devices.json");
    let backup = directory.path().join("saved-fixture");
    let fixture = node(directory.path(), "seed", b"");
    let expected: Value = serde_json::from_slice(&fixture).unwrap();
    let previous = expected["retained"]["token"].as_str().unwrap();
    let previous_id = expected["retained"]["id"].as_str().unwrap();
    let request = Some("retry-request-0001");
    let mut store = DeviceStore::open(directory.path(), NOW).unwrap();
    assert!(store.set_route(previous_id, DeviceRoute::Local).unwrap());
    let window = store.open_pairing(NOW).unwrap().token().to_owned();

    fs::rename(&path, &backup).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(matches!(
        store.redeem_pairing(&window, "Replacement", request, Some(previous), NOW),
        Err(omb_backend::devices::PairingError::Failed(_))
    ));
    assert!(store.authenticate(previous).unwrap().browser_control_access);
    fs::remove_dir(&path).unwrap();
    fs::rename(&backup, &path).unwrap();
    assert!(matches!(
        store.redeem_pairing(&window, "Replacement", request, Some(previous), NOW),
        Err(omb_backend::devices::PairingError::NotOpen)
    ));

    let code = store.open_pairing(NOW).unwrap().code().to_owned();
    let label = format!("{}😀", "a".repeat(59));
    let paired = store
        .redeem_pairing(&code, &label, request, Some(previous), NOW)
        .unwrap();
    let replay = store
        .redeem_pairing(&code, "Ignored", request, None, NOW)
        .unwrap();
    assert!(matches!(
        paired.registration,
        PairingRegistration::Created { replaced_device: Some(id) } if id == previous_id
    ));
    assert!(matches!(replay.registration, PairingRegistration::Replay));
    assert_eq!(replay.receipt.token(), paired.receipt.token());
    assert!(store.authenticate(previous).is_none());
    assert_eq!(store.list().count(), 3);
    let stored = fs::read_to_string(path).unwrap();
    assert!(!stored.contains(paired.receipt.token()));
    drop(store);

    let input = json!({
        "retired": previous,
        "receipt": { "device": { "id": paired.receipt.device.id }, "token": paired.receipt.token() }
    });
    node(
        directory.path(),
        "verify-rust-pairing",
        &serde_json::to_vec(&input).unwrap(),
    );
}
