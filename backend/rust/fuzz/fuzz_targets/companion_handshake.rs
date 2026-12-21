#![no_main]

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use libfuzzer_sys::fuzz_target;
use omb_backend::companion::{HostKey, Transport};
use omb_backend::devices::DeviceStore;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::sync::LazyLock;

const PROTOCOL: &str = "Noise_NKpsk0_P256_AESGCM_SHA256";
const RELAY_PROLOGUE: &[u8] = b"omb-e2e/1\x00\x01";

struct Host {
    _directory: tempfile::TempDir,
    store: DeviceStore,
    key: HostKey,
    psk: [u8; 32],
}

static HOST: LazyLock<Host> = LazyLock::new(|| {
    let directory = tempfile::tempdir().unwrap();
    let digest: [u8; 32] = Sha256::digest(b"fuzz-device-token").into();
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    std::fs::write(
        directory.path().join("devices.json"),
        serde_json::json!({"devices": [{"id": "phone", "tokenHash": hex}]}).to_string(),
    )
    .unwrap();
    let store = DeviceStore::open(directory.path(), 1_750_000_000_000).unwrap();
    let key = HostKey::from_private(&[7; 32]).unwrap();
    let key_id = Sha256::digest(key.public_key());
    let mut mac = Hmac::<Sha256>::new_from_slice(&digest).unwrap();
    mac.update(b"omb-e2e psk v1");
    mac.update(&key_id[..16]);
    let psk = mac.finalize().into_bytes().into();
    Host {
        _directory: directory,
        store,
        key,
        psk,
    }
});

/// A hello that the pinned contract accepts, judged only where serde_json can read it.
fn valid_hello(payload: &[u8]) -> Option<bool> {
    let Value::Object(fields) = serde_json::from_slice::<Value>(payload).ok()? else {
        return Some(false);
    };
    let version = fields.get("v").and_then(Value::as_f64) == Some(1.0);
    let conn = fields
        .get("conn")
        .and_then(Value::as_str)
        .and_then(|conn| URL_SAFE_NO_PAD.decode(conn).ok())
        .is_some_and(|bytes| bytes.len() == 16);
    let app = match fields.get("app") {
        None => true,
        Some(Value::String(app)) => app.encode_utf16().count() <= 40,
        Some(_) => false,
    };
    Some(version && conn && app)
}

fuzz_target!(|data: &[u8]| {
    let host = &*HOST;
    let Some((&mode, rest)) = data.split_first() else {
        return;
    };
    if mode & 1 == 0 {
        for transport in [Transport::Relay, Transport::Direct] {
            assert!(
                host.key
                    .accept_device(&host.store, transport, rest)
                    .is_none()
            );
        }
        return;
    }

    let payload = rest;
    let mut initiator = snow::Builder::new(PROTOCOL.parse().unwrap())
        .remote_public_key(host.key.public_key())
        .unwrap()
        .prologue(RELAY_PROLOGUE)
        .unwrap()
        .psk(0, &host.psk)
        .unwrap()
        .fixed_ephemeral_key_for_testing_only(&[9; 32])
        .build_initiator()
        .unwrap();
    let mut message = vec![0; 65 + payload.len() + 16];
    let Ok(written) = initiator.write_message(payload, &mut message) else {
        return;
    };
    message.truncate(written);

    let accepted = host
        .key
        .accept_device(&host.store, Transport::Relay, &message);
    if payload.len() <= 512
        && let Some(valid) = valid_hello(payload)
    {
        assert_eq!(
            accepted.is_some(),
            valid,
            "hello {:?}",
            String::from_utf8_lossy(payload)
        );
    }
    let Some(mut accepted) = accepted else {
        return;
    };
    assert_eq!(accepted.device.id, "phone");
    let mut reply = vec![0; accepted.message.len()];
    let read = initiator
        .read_message(&accepted.message, &mut reply)
        .expect("the reply completes the handshake");
    let reply: Value = serde_json::from_slice(&reply[..read]).unwrap();
    let conn = reply["conn"].as_str().unwrap();
    assert_eq!(reply["v"], 1);
    assert_eq!(URL_SAFE_NO_PAD.decode(conn).unwrap().len(), 16);
    if let Ok(Value::Object(hello)) = serde_json::from_slice::<Value>(payload) {
        assert_eq!(hello["conn"], conn);
    }

    let mut phone = initiator.into_transport_mode().unwrap();
    let mut record = vec![0; payload.len() + 16];
    let sealed = phone.write_message(payload, &mut record).unwrap();
    assert_eq!(
        accepted.session.open(&record[..sealed]).as_deref(),
        Some(payload)
    );
    let echo = accepted.session.seal(payload).unwrap();
    let mut opened = vec![0; echo.len()];
    let opened_len = phone.read_message(&echo, &mut opened).unwrap();
    assert_eq!(&opened[..opened_len], payload);
});
