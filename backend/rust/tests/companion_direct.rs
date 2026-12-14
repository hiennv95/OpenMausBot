#![cfg(all(unix, feature = "companion-direct"))]

#[path = "../src/test_upstream.rs"]
mod test_upstream;

use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    process::Command,
};

fn node(directory: &Path) -> Command {
    let mut node = Command::new("node");
    node.arg(test_upstream::root().join("backend/rust/tests/fixtures/companion-direct.mjs"))
        .env_clear()
        .env("PATH", std::env::var_os("PATH").expect("Node on PATH"))
        .env("HOME", directory)
        .env("OMB_COMPANION_DIR", directory)
        .kill_on_drop(true);
    node
}

#[cfg(not(feature = "contract-fixture"))]
async fn listening(origin: &mut tokio::process::Child) -> std::net::SocketAddr {
    let mut stdout = BufReader::new(origin.stdout.take().unwrap()).lines();
    let ready = tokio::time::timeout(Duration::from_secs(5), stdout.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    ready
        .strip_prefix("openmausbot server on http://")
        .unwrap()
        .parse()
        .unwrap()
}

async fn refuses_unsafe_upgrades(address: std::net::SocketAddr) {
    let upgrade = "Connection: close, Upgrade\r\nUpgrade: websocket\r\n";
    let version = "Sec-WebSocket-Version: 13\r\n";
    let key = "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n";
    let protocol = "Sec-WebSocket-Protocol: omb-e2e.v1\r\n";
    for (headers, status) in [
        (
            format!("{upgrade}{version}{key}{protocol}Origin: https://example.invalid\r\n"),
            403,
        ),
        (
            "Origin: https://example.invalid\r\nConnection: close\r\n".into(),
            403,
        ),
        (
            format!("{upgrade}{version}{key}Sec-WebSocket-Protocol: other\r\n"),
            400,
        ),
        (
            format!("{upgrade}{version}Sec-WebSocket-Key: malformed\r\n{protocol}"),
            400,
        ),
        (
            format!("{upgrade}{key}{protocol}Sec-WebSocket-Version: 12\r\n"),
            426,
        ),
    ] {
        let mut stream = TcpStream::connect(address).await.unwrap();
        let request = format!("GET /v1/e2e HTTP/1.1\r\nHost: {address}\r\n{headers}\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = String::new();
        BufReader::new(stream)
            .read_line(&mut response)
            .await
            .unwrap();
        assert!(
            response.starts_with(&format!("HTTP/1.1 {status} ")),
            "{response}"
        );
    }
}

#[cfg(not(feature = "contract-fixture"))]
#[tokio::test]
async fn default_binary_admits_only_paired_phones_and_owner_pairing() {
    let directory = tempfile::tempdir().unwrap();
    let seed = node(directory.path()).arg("seed").output().await.unwrap();
    assert!(seed.status.success());
    let root = directory.path();
    std::fs::write(
        root.join("environment-id"),
        "00000000-0000-4000-8000-000000000001",
    )
    .unwrap();
    let owner = "o".repeat(43);
    let mut origin = Command::new(env!("CARGO_BIN_EXE_omb-backend"))
        .env_clear()
        .env("HOME", root)
        .env("OMB_DESKTOP_PARENT", "1")
        .env("OMB_DATA_DIR", root)
        .env("OMB_COMPANION_DIR", root)
        .env("OMB_CONTRACT_COMPANION_DIR", root.join("ignored"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let bootstrap =
        format!("{{\"type\":\"openmausbot:desktop-mutation-token\",\"token\":\"{owner}\"}}\n");
    origin
        .stdin
        .take()
        .unwrap()
        .write_all(bootstrap.as_bytes())
        .await
        .unwrap();
    let address = listening(&mut origin).await;
    assert!(address.ip().is_loopback());
    refuses_unsafe_upgrades(address).await;

    let pairing = |path: &'static str, owner: Option<String>| async move {
        let mut stream = TcpStream::connect(address).await.unwrap();
        let header = owner.map_or(String::new(), |token| {
            format!("x-openmausbot-desktop-owner: {token}\r\n")
        });
        let request = format!(
            "POST {path} HTTP/1.1\r\nHost: {address}\r\n{header}Content-Length: 0\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut status = String::new();
        BufReader::new(stream).read_line(&mut status).await.unwrap();
        status
    };
    assert!(
        pairing("/api/companion/pairing", None)
            .await
            .starts_with("HTTP/1.1 403 ")
    );
    assert!(
        pairing("/api/companion/pairing", Some("x".repeat(43)))
            .await
            .starts_with("HTTP/1.1 403 ")
    );
    assert!(
        pairing("/__contract/companion/pairing", Some(owner.clone()))
            .await
            .starts_with("HTTP/1.1 404 ")
    );
    assert!(
        pairing("/api/companion/pairing", Some(owner))
            .await
            .starts_with("HTTP/1.1 201 ")
    );

    let mut phone = node(directory.path())
        .arg(format!("ws://{address}/v1/e2e"))
        .arg("without-workspace")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    phone
        .stdin
        .take()
        .unwrap()
        .write_all(&seed.stdout)
        .await
        .unwrap();
    let exit = tokio::time::timeout(Duration::from_secs(8), phone.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(exit.success());
    assert!(!root.join("ignored").exists());

    let pid = origin.id().unwrap().to_string();
    let killed = Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .await
        .unwrap();
    assert!(killed.success());
    let status = tokio::time::timeout(Duration::from_secs(10), origin.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(status.success());
    assert!(TcpStream::connect(address).await.is_err());
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("devices.json")).unwrap()).unwrap();
    assert!(saved["devices"][0]["e2eAt"].is_number());
}

#[cfg(feature = "contract-fixture")]
#[tokio::test]
async fn paired_phone_reads_the_protected_rust_origin_over_the_websocket() {
    let directory = tempfile::tempdir().unwrap();
    let seed = node(directory.path()).arg("seed").output().await.unwrap();
    assert!(seed.status.success());
    let root = directory.path();
    std::fs::write(
        root.join("environment-id"),
        "00000000-0000-4000-8000-000000000001",
    )
    .unwrap();
    let snapshot_path = root.join("snapshot.json");
    let snapshot = serde_json::json!({
        "bots": [{ "id": "bot1", "title": "Local fixture", "resumeCursors": {"native": "held"} }],
        "botQueuedMessages": {"bot1": [{"private":true}]}
    });
    std::fs::write(
        &snapshot_path,
        serde_json::json!({"epoch":"direct","snapshot":snapshot}).to_string(),
    )
    .unwrap();
    let mut origin = Command::new(env!("CARGO_BIN_EXE_omb-backend"))
        .env_clear()
        .env("HOME", root)
        .env("OMB_PORT", "0")
        .env("OMB_DESKTOP_PARENT", "1")
        .env("OMB_DATA_DIR", root)
        .env("OMB_CONTRACT_SNAPSHOT", &snapshot_path)
        .env("OMB_CONTRACT_COMPANION_DIR", root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(origin.stdout.take().unwrap()).lines();
    let ready = tokio::time::timeout(Duration::from_secs(5), stdout.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let address: std::net::SocketAddr = ready
        .strip_prefix("openmausbot server on http://")
        .unwrap()
        .parse()
        .unwrap();
    assert!(address.ip().is_loopback());
    let change = serde_json::json!({
        "snapshot": snapshot,
        "bot": {"id":"bot1","title":"Edited","resumeCursors":{"private":"held"},"sshAlias":"held"}
    });
    origin
        .stdin
        .as_mut()
        .unwrap()
        .write_all(format!("{change}\n").as_bytes())
        .await
        .unwrap();
    let ack = tokio::time::timeout(Duration::from_secs(5), stdout.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(ack, "fixture sequence 1");

    refuses_unsafe_upgrades(address).await;
    let mut phone = node(directory.path())
        .arg(format!("ws://{address}/v1/e2e"))
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    phone
        .stdin
        .take()
        .unwrap()
        .write_all(&seed.stdout)
        .await
        .unwrap();
    let exit = tokio::time::timeout(Duration::from_secs(8), phone.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(exit.success());
    origin.kill().await.unwrap();
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(directory.path().join("devices.json")).unwrap())
            .unwrap();
    assert!(saved["devices"][0]["e2eAt"].is_number());
}
