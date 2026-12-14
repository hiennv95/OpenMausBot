#![cfg(unix)]

#[path = "../src/test_upstream.rs"]
mod test_upstream;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use omb_backend::{
    companion::{
        HostKey, Transport,
        yamux::{Incoming, Mux},
    },
    devices::{DeviceRoute, DeviceStore},
};
use serde::Deserialize;
use std::{
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Hello {
    device: String,
    public_key: String,
    direct: String,
    relay: String,
}

#[test]
fn node_phone_authenticates_with_existing_device_and_multiplexes_http_bytes() {
    let directory = tempfile::tempdir().unwrap();
    let mut phone = Command::new("node")
        .arg(test_upstream::root().join("backend/rust/tests/fixtures/companion-noise.mjs"))
        .env_clear()
        .env("PATH", std::env::var_os("PATH").expect("Node on PATH"))
        .env("HOME", directory.path())
        .env("OMB_COMPANION_DIR", directory.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("run isolated Node phone fixture");
    let mut input = phone.stdin.take().unwrap();
    let mut output = BufReader::new(phone.stdout.take().unwrap());
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    let hello: Hello = serde_json::from_str(&line).unwrap();
    let key = HostKey::load_standalone(directory.path()).unwrap();
    assert_eq!(URL_SAFE_NO_PAD.encode(key.public_key()), hello.public_key);
    let direct = URL_SAFE_NO_PAD.decode(hello.direct).unwrap();
    let relay = URL_SAFE_NO_PAD.decode(hello.relay).unwrap();

    let mut store = DeviceStore::open(directory.path(), 1_750_000_001_000).unwrap();
    assert_eq!(
        key.accept_device(&store, Transport::Relay, &relay)
            .unwrap()
            .device
            .id,
        hello.device
    );
    assert!(store.set_route(&hello.device, DeviceRoute::Local).unwrap());
    assert!(
        key.accept_device(&store, Transport::Relay, &relay)
            .is_none()
    );
    let mut accepted = key
        .accept_device(&store, Transport::Direct, &direct)
        .unwrap();
    assert_eq!(accepted.device.id, hello.device);
    writeln!(input, "{}", URL_SAFE_NO_PAD.encode(accepted.message)).unwrap();

    let mut mux = Mux::default();
    let mut streams = Vec::new();
    for _ in 0..7 {
        line.clear();
        assert!(output.read_line(&mut line).unwrap() > 0);
        let record = URL_SAFE_NO_PAD.decode(line.trim()).unwrap();
        let plaintext = accepted.session.open(&record).unwrap();
        match mux.receive(&plaintext).unwrap() {
            Incoming::Opened(id) => {
                streams.push((id, Vec::new(), false));
                let ack = accepted.session.seal(&mux.accept(id).unwrap()).unwrap();
                writeln!(input, "{}", URL_SAFE_NO_PAD.encode(ack)).unwrap();
            }
            Incoming::Stream {
                id, data, ended, ..
            } => {
                let stream = streams.iter_mut().find(|stream| stream.0 == id).unwrap();
                stream.1.extend_from_slice(data);
                stream.2 |= ended;
            }
            _ => panic!("unexpected frame from phone"),
        }
    }
    assert_eq!(streams.len(), 2);
    assert_eq!(streams[0].1, b"GET /one HTTP/1.1\r\n\r\n");
    assert_eq!(streams[1].1, b"GET /two HTTP/1.1\r\n\r\n");
    let mut frame = Vec::new();
    for (stream, body) in streams.iter().rev().zip(["two", "one"]) {
        assert!(stream.2);
        let response = format!("HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\n{body}");
        assert_eq!(
            mux.write(stream.0, response.as_bytes(), &mut frame),
            response.len()
        );
        let reply = accepted.session.seal(&frame).unwrap();
        writeln!(input, "{}", URL_SAFE_NO_PAD.encode(reply)).unwrap();
        let fin = accepted
            .session
            .seal(&mux.finish(stream.0).unwrap())
            .unwrap();
        writeln!(input, "{}", URL_SAFE_NO_PAD.encode(fin)).unwrap();
    }
    drop(input);
    assert!(phone.wait().unwrap().success());

    assert!(store.revoke(&hello.device).unwrap());
    assert!(
        key.accept_device(&store, Transport::Direct, &direct)
            .is_none()
    );
}

#[test]
fn unreadable_host_identity_does_not_rotate_or_follow_links() {
    use std::{fs, io::ErrorKind, os::unix::fs::symlink};

    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("e2e-key.json");
    let kind = || {
        HostKey::load_standalone(directory.path())
            .err()
            .unwrap()
            .kind()
    };
    assert_eq!(kind(), ErrorKind::NotFound);
    for contents in [
        r#"{"v":1,"privateKey":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}"#.to_owned(),
        serde_json::json!({"v":2,"privateKey":URL_SAFE_NO_PAD.encode([1;32])}).to_string(),
        " ".repeat(4097),
    ] {
        fs::write(&file, &contents).unwrap();
        assert_eq!(kind(), ErrorKind::InvalidData);
        assert_eq!(fs::read_to_string(&file).unwrap(), contents);
    }
    let valid = directory.path().join("other.json");
    fs::write(
        &valid,
        serde_json::json!({"v":1,"privateKey":URL_SAFE_NO_PAD.encode([1;32])}).to_string(),
    )
    .unwrap();
    fs::remove_file(&file).unwrap();
    symlink(valid, &file).unwrap();
    assert!(HostKey::load_standalone(directory.path()).is_err());
}
