use super::*;
use serde_json::Value;
use std::sync::LazyLock;

static VECTORS: LazyLock<Value> = LazyLock::new(|| {
    let path = crate::test_upstream::root().join("companion/src/e2e/vectors/v1.json");
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
});
static EPHEMERAL: LazyLock<Vec<u8>> =
    LazyLock::new(|| bytes(&VECTORS["inputs"]["computerEphemeralPrivate"]));

fn bytes(value: &Value) -> Vec<u8> {
    let hex = value.as_str().unwrap();
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

fn host() -> HostKey {
    HostKey::from_private(
        &bytes(&VECTORS["inputs"]["transportPrivate"])
            .try_into()
            .unwrap(),
    )
    .unwrap()
}

fn digest(name: &str) -> [u8; 32] {
    if name == "other" {
        return Sha256::digest(VECTORS["inputs"]["otherDeviceToken"].as_str().unwrap()).into();
    }
    bytes(
        &VECTORS["V1"]["credentials"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == name)
            .unwrap()["credHash"],
    )
    .try_into()
    .unwrap()
}

fn relay() -> Accepted<()> {
    host()
        .accept(
            Transport::Relay,
            &bytes(&VECTORS["V2"]["message1"]),
            std::iter::once(((), digest("device"))),
            |builder| builder.fixed_ephemeral_key_for_testing_only(&EPHEMERAL),
        )
        .unwrap()
}

#[test]
fn pinned_relay_and_direct_handshakes_with_exact_records() {
    let host = host();
    assert_eq!(
        host.public_key(),
        bytes(&VECTORS["V1"]["transportPublic"]).as_slice()
    );
    let mut relay = relay();
    assert_eq!(relay.message, bytes(&VECTORS["V2"]["message2"]));

    let direct = host
        .accept(
            Transport::Direct,
            &bytes(&VECTORS["V3"]["message1"]),
            [("device", digest("device")), ("pairing", digest("pairing"))].into_iter(),
            |builder| builder.fixed_ephemeral_key_for_testing_only(&EPHEMERAL),
        )
        .unwrap();
    assert_eq!(direct.device, "pairing");
    assert_eq!(direct.message, bytes(&VECTORS["V3"]["message2"]));

    for row in VECTORS["V4"]["records"].as_array().unwrap() {
        let plaintext = bytes(&row["frame"]);
        let record = bytes(&row["record"]);
        if row["direction"] == "pc" {
            assert_eq!(relay.session.open(&record), Some(plaintext));
        } else {
            assert_eq!(relay.session.seal(&plaintext), Some(record));
        }
    }
}

#[test]
fn pinned_invalid_client_handshakes_emit_no_response() {
    let host = host();
    for row in VECTORS["V6"]["handshake"].as_array().unwrap() {
        if row["side"] != "computer" {
            continue;
        }
        let transport = if row["transport"] == 1 {
            Transport::Relay
        } else {
            Transport::Direct
        };
        let credentials = row["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|name| ((), digest(name.as_str().unwrap())));
        assert!(
            host.accept(
                transport,
                &bytes(&row["message1"]),
                credentials,
                |builder| builder
            )
            .is_none(),
            "{}",
            row["name"],
        );
    }
}

#[test]
fn a_match_does_not_skip_later_credentials_or_the_candidate_limit() {
    let host = host();
    let message = bytes(&VECTORS["V2"]["message1"]);
    let matching = digest("device");
    let nonmatching = digest("other");
    let credentials = |count| {
        std::iter::once(("device", matching))
            .chain(std::iter::repeat_n(("other", nonmatching), count - 1))
    };
    let mut examined = 0;
    let accepted = host
        .accept(
            Transport::Relay,
            &message,
            credentials(MAX_CANDIDATES).inspect(|_| examined += 1),
            |builder| builder.fixed_ephemeral_key_for_testing_only(&EPHEMERAL),
        )
        .unwrap();
    assert_eq!(examined, MAX_CANDIDATES);
    assert_eq!(accepted.device, "device");
    assert_eq!(accepted.message, bytes(&VECTORS["V2"]["message2"]));
    assert!(
        host.accept(
            Transport::Relay,
            &message,
            credentials(MAX_CANDIDATES + 1),
            |builder| builder.fixed_ephemeral_key_for_testing_only(&EPHEMERAL),
        )
        .is_none()
    );
}

#[test]
fn record_errors_permanently_close_both_directions() {
    let first = bytes(&VECTORS["V4"]["records"][0]["record"]);
    let mut session = relay().session;
    assert!(session.open(&first).is_some());
    assert!(session.open(&first).is_none());
    assert!(session.seal(b"closed").is_none());

    let mut session = relay().session;
    session.0.as_mut().unwrap().set_receiving_nonce(NONCE_LIMIT);
    assert!(session.open(&first).is_none());
    assert!(session.seal(b"closed").is_none());

    let mut session = relay().session;
    assert!(
        session
            .seal(&vec![0; MAX_RECORD_BYTES - TAG_BYTES + 1])
            .is_none()
    );
    assert!(session.open(&first).is_none());
}

#[test]
fn ephemeral_generation_rejects_out_of_range_scalars() {
    struct Fixed(usize);
    impl Random for Fixed {
        fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), Error> {
            dest.fill([0, 255, 1][self.0]);
            self.0 += 1;
            Ok(())
        }
    }
    let mut rng = Fixed(0);
    let host = host();
    let keys = HandshakeKeys::new(&host, *host.public_key()).unwrap();
    let mut key = Resolver(Arc::new(keys))
        .resolve_dh(&DHChoice::P256)
        .unwrap();
    key.generate(&mut rng).unwrap();
    assert_eq!(rng.0, 3);
    assert_eq!(key.privkey(), &[1; 32]);
    assert!(HostKey::from_private(&[0; 32]).is_none());
    assert!(HostKey::from_private(&[255; 32]).is_none());
}

#[test]
fn shared_handshake_keys_are_bound_to_the_first_messages_point() {
    let host = host();
    let remote: [u8; PUBLIC_BYTES] = bytes(&VECTORS["V2"]["message1"])[..PUBLIC_BYTES]
        .try_into()
        .unwrap();
    let keys = Arc::new(HandshakeKeys::new(&host, remote).unwrap());
    let resolver = Resolver(keys.clone());
    let mut static_key = resolver.resolve_dh(&DHChoice::P256).unwrap();
    let mut ephemeral = resolver.resolve_dh(&DHChoice::P256).unwrap();
    let mut out = [0; 32];
    assert!(static_key.dh(&remote, &mut out).is_err());
    static_key.set(keys.static_private.as_ref());
    ephemeral.set(&EPHEMERAL);
    static_key.dh(&remote, &mut out).unwrap();
    assert_eq!(&out[..], keys.static_shared.raw_secret_bytes().as_slice());
    let mut derived = [0; 32];
    ephemeral.dh(&remote, &mut derived).unwrap();
    assert_ne!(out, derived);
    let unknown = host.public_key();
    assert_ne!(&remote, unknown);
    assert!(static_key.dh(unknown, &mut out).is_err());
    assert!(ephemeral.dh(unknown, &mut out).is_err());
    assert_eq!(&out[..], keys.static_shared.raw_secret_bytes().as_slice());
}

#[test]
fn standalone_host_key_file_is_strict() {
    let dir = tempfile::tempdir().unwrap();
    assert!(HostKey::load_standalone(dir.path()).is_err());

    let private = bytes(&VECTORS["inputs"]["transportPrivate"]);
    let encoded = URL_SAFE_NO_PAD.encode(&private);
    assert_eq!(encoded.len(), 43);
    let write = |contents: String| {
        std::fs::write(dir.path().join("e2e-key.json"), contents).unwrap();
    };

    write(format!(r#"{{"v":1,"privateKey":"{encoded}"}}"#));
    let loaded = HostKey::load_standalone(dir.path()).unwrap();
    assert_eq!(loaded.public_key(), host().public_key());

    write(format!(r#"{{"v":2,"privateKey":"{encoded}"}}"#));
    assert!(HostKey::load_standalone(dir.path()).is_err());
    write(r#"{"v":1,"privateKey":"short"}"#.to_owned());
    assert!(HostKey::load_standalone(dir.path()).is_err());
    write("not json".to_owned());
    assert!(HostKey::load_standalone(dir.path()).is_err());
    write("x".repeat(4097));
    assert!(HostKey::load_standalone(dir.path()).is_err());

    std::fs::remove_file(dir.path().join("e2e-key.json")).unwrap();
    std::fs::create_dir(dir.path().join("e2e-key.json")).unwrap();
    assert!(HostKey::load_standalone(dir.path()).is_err());
}

#[test]
fn resolver_only_offers_p256() {
    let host = host();
    let remote = HostKey::from_private(&EPHEMERAL.clone().try_into().unwrap()).unwrap();
    let keys = Arc::new(HandshakeKeys::new(&host, *remote.public_key()).unwrap());
    let resolver = Resolver(keys);
    assert!(resolver.resolve_dh(&DHChoice::P256).is_some());
    assert!(resolver.resolve_rng().is_some());
    assert!(resolver.resolve_hash(&HashChoice::SHA256).is_some());
    assert!(resolver.resolve_cipher(&CipherChoice::AESGCM).is_some());
}

#[test]
fn client_json_matches_utf16_and_canonical_conn_rules() {
    let conn = "AAAAAAAAAAAAAAAAAAAAAA";
    let with_app = |app: &str| format!(r#"{{"v":1.0,"conn":"{conn}","app":{app}}}"#);
    let unicode = format!(r#""{}\ud83d""#, "😀".repeat(19));
    assert_eq!(
        parse_conn(with_app(&unicode).as_bytes()).as_deref(),
        Some(conn)
    );
    let too_long = format!(r#""{}\ud83d""#, "😀".repeat(20));
    assert!(parse_conn(with_app(&too_long).as_bytes()).is_none());
    assert!(parse_conn(with_app("null").as_bytes()).is_none());
    assert!(
        parse_conn(
            with_app(r#""app""#)
                .replace(conn, "AAAAAAAAAAAAAAAAAAAAAB")
                .as_bytes()
        )
        .is_none()
    );
}
