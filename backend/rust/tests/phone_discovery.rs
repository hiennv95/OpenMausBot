#[path = "../src/test_upstream.rs"]
mod test_upstream;

use omb_backend::harness_mcp::{StdioServer, serve};
use serde_json::{Value, json};
use std::{collections::BTreeMap, os::unix::fs::PermissionsExt, process::Command};

#[test]
fn phone_discovery_matches_node_with_only_fixture_adb() {
    let fixture = tempfile::tempdir().unwrap();
    let adb = fixture.path().join("adb");
    let listing = "List of devices attached\nusb1 device product:pixel model:Pixel_9 usb:1-1\nusb2 unauthorized product:Galaxy_S\nemulator-5554 device model:Emulator\n192.0.2.1:5555 device model:Network\nadb-paired._adb-tls-connect._tcp. device model:Paired_Phone\n";
    std::fs::write(
        &adb,
        format!(
            "#!/bin/sh\n[ \"$*\" = 'devices -l' ] || exit 31\ncat <<'DEVICES'\n{listing}DEVICES\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&adb, std::fs::Permissions::from_mode(0o700)).unwrap();
    for selected in ["", "adb-paired._adb-tls-connect._tcp."] {
        let env = BTreeMap::from([
            ("OMB_ADB_PATH", adb.to_str().unwrap()),
            ("PH_ANDROID_SERIAL", selected),
            ("PATH", "/usr/bin:/bin"),
            ("HOME", fixture.path().to_str().unwrap()),
        ]);
        let script = format!(
            "const {{callPhoneTool}} = await import({}); console.log(JSON.stringify(await callPhoneTool('status', {{}}, async()=>({{ok:true}}))));",
            serde_json::to_string(&test_upstream::root().join("server/drivers/phone-proxy.ts"))
                .unwrap()
        );
        let node = Command::new(std::env::var("OMB_TEST_NODE").unwrap_or("node".into()))
            .args([
                "--experimental-strip-types",
                "--input-type=module",
                "--eval",
                &script,
            ])
            .env_clear()
            .envs(&env)
            .output()
            .unwrap();
        assert!(
            node.status.success(),
            "{}",
            String::from_utf8_lossy(&node.stderr)
        );
        let expected: Value = serde_json::from_slice(&node.stdout).unwrap();
        let mut output = Vec::new();
        serve(StdioServer::Phone, &|key| env.get(key).map(|value| (*value).into()),
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"status\"}}\n".as_slice(), &mut output).unwrap();
        let response: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(response["result"], expected);
        let payload: Value =
            serde_json::from_str(expected["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(payload["available"], true);
        assert_eq!(
            payload["devices"].as_array().unwrap().len(),
            if selected.is_empty() { 2 } else { 3 }
        );
        assert_eq!(payload["devices"][0]["model"], "Pixel 9");
        assert_eq!(payload["devices"][1]["state"], "unauthorized");
    }
}

#[tokio::test]
async fn phone_claim_is_exclusive_and_releases_on_turn_end() {
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use omb_backend::harness_mcp::{Harness, Kind, router};
    use std::sync::Arc;
    use tower::ServiceExt;
    let harness = Arc::new(Harness::new(|_| true));
    let generation_a = harness.capabilities.begin_turn("thread-a");
    let generation_b = harness.capabilities.begin_turn("thread-b");
    let a = harness
        .capabilities
        .mint("a", "thread-a", &generation_a, Kind::Phone)
        .unwrap();
    let b = harness
        .capabilities
        .mint("b", "thread-b", &generation_b, Kind::Phone)
        .unwrap();
    let wrong = harness
        .capabilities
        .mint("a", "thread-a", &generation_a, Kind::Data)
        .unwrap();
    let app = router(harness.clone());
    let script = format!(
        r#"
      const {{createPhoneGate}} = await import({gate});
      const {{TurnResources}} = await import({resources});
      const resources = new TurnResources();
      const gate = createPhoneGate({{enabled:()=>false,hold:{{}},resources,claim:(owner,key)=>resources.claim(key,owner)}});
      const responses=[];
      for (const threadId of ['thread-a','thread-a','thread-b']) {{
        await gate.internal({{method:'POST',path:'/api/internal/phone/claim',turn:{{threadId,generation:'g'}},requireActive:()=>{{}},json:(_res,status,body)=>responses.push([status,body])}});
      }}
      resources.release({{threadId:'thread-a',generation:'g'}});
      await gate.internal({{method:'POST',path:'/api/internal/phone/claim',turn:{{threadId:'thread-b',generation:'g'}},requireActive:()=>{{}},json:(_res,status,body)=>responses.push([status,body])}});
      console.log(JSON.stringify(responses));
    "#,
        gate = serde_json::to_string(&test_upstream::root().join("server/routes/phone-gate.ts"))
            .unwrap(),
        resources =
            serde_json::to_string(&test_upstream::root().join("server/turn-resources.ts")).unwrap()
    );
    let oracle = Command::new(std::env::var("OMB_TEST_NODE").unwrap_or("node".into()))
        .args([
            "--experimental-strip-types",
            "--input-type=module",
            "--eval",
            &script,
        ])
        .output()
        .unwrap();
    assert!(
        oracle.status.success(),
        "{}",
        String::from_utf8_lossy(&oracle.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&oracle.stdout).unwrap(),
        json!([[200,{"claimed":true}],[200,{"claimed":true}],[409,{"error":"another thread is using the phone"}],[200,{"claimed":true}]])
    );
    for (token, status, body) in [
        (&a, 200, json!({"claimed":true})),
        (&a, 200, json!({"claimed":true})),
        (
            &b,
            409,
            json!({"error":"another thread is using the phone"}),
        ),
        (
            &wrong,
            403,
            json!({"error":"this internal capability cannot access that service"}),
        ),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::post("/api/internal/phone/claim")
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), status);
        assert_eq!(
            serde_json::from_slice::<Value>(&to_bytes(response.into_body(), 4096).await.unwrap())
                .unwrap(),
            body
        );
    }
    harness.capabilities.end_turn("thread-a", &generation_a);
    for (token, status) in [(&a, 401), (&b, 200)] {
        let response = app
            .clone()
            .oneshot(
                Request::post("/api/internal/phone/claim")
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), status);
    }
}

#[tokio::test]
async fn authenticated_phone_status_never_runs_adb_after_revocation() {
    use omb_backend::harness_mcp::{Harness, Kind, router};
    use std::sync::Arc;
    let fixture = tempfile::tempdir().unwrap();
    let adb = fixture.path().join("adb");
    let calls = fixture.path().join("calls");
    std::fs::write(
        &adb,
        format!(
            "#!/bin/sh\necho called >> '{}'\necho 'List of devices attached'\n",
            calls.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&adb, std::fs::Permissions::from_mode(0o700)).unwrap();
    let harness = Arc::new(Harness::new(|_| true));
    let generation = harness.capabilities.begin_turn("thread");
    let token = harness
        .capabilities
        .mint("bot", "thread", &generation, Kind::Phone)
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(axum::serve(listener, router(harness.clone())).into_future());
    for active in [true, false] {
        if !active {
            harness.capabilities.end_turn("thread", &generation);
        }
        let env = BTreeMap::from([
            ("OMB_ADB_PATH".to_owned(), adb.to_str().unwrap().to_owned()),
            ("OMB_HARNESS_URL".into(), url.clone()),
            ("OMB_PHONE_TOKEN".into(), token.clone()),
        ]);
        let response = tokio::task::spawn_blocking(move || {
            let mut output=Vec::new();
            serve(StdioServer::Phone,&|key| env.get(key).cloned(),b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"status\"}}\n".as_slice(),&mut output).unwrap();
            serde_json::from_slice::<Value>(&output).unwrap()
        }).await.unwrap();
        if active {
            assert_eq!(
                response["result"],
                json!({"content":[{"type":"text","text":"{\n  \"available\": true,\n  \"devices\": []\n}"}]})
            );
        } else {
            assert_eq!(
                response["result"],
                json!({"content":[{"type":"text","text":"This turn no longer has phone access. Start a new turn to use the phone."}],"isError":true})
            );
        }
        assert_eq!(std::fs::read_to_string(&calls).unwrap(), "called\n");
    }
    server.abort();
}

#[test]
fn phone_status_errors_match_node_with_only_fixture_adb() {
    for (case, script) in [
        (
            "stderr",
            "#!/bin/sh\nprintf '  fixture adb refused  \\n' >&2\nexit 23\n",
        ),
        ("empty-stderr", "#!/bin/sh\nexit 23\n"),
        (
            "missing-interpreter",
            "#!/omb-fixture-no-such-interpreter\n",
        ),
        ("timeout", "#!/bin/sh\nexec /bin/sleep 30\n"),
    ] {
        let fixture = tempfile::tempdir().unwrap();
        let adb = fixture.path().join("adb");
        std::fs::write(&adb, script).unwrap();
        std::fs::set_permissions(&adb, std::fs::Permissions::from_mode(0o700)).unwrap();
        let env = BTreeMap::from([
            ("OMB_ADB_PATH", adb.to_str().unwrap()),
            ("HOME", fixture.path().to_str().unwrap()),
            ("PATH", "/usr/bin:/bin"),
        ]);
        let oracle = format!(
            "const {{callPhoneTool,createPhoneClaim}}=await import({});console.log(JSON.stringify(await callPhoneTool('status',{{}},createPhoneClaim())));",
            serde_json::to_string(&test_upstream::root().join("server/drivers/phone-proxy.ts"))
                .unwrap()
        );
        let node = Command::new(std::env::var("OMB_TEST_NODE").unwrap_or("node".into()))
            .args([
                "--experimental-strip-types",
                "--input-type=module",
                "--eval",
                &oracle,
            ])
            .env_clear()
            .envs(&env)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut output = Vec::new();
        serve(
            StdioServer::Phone,
            &|key| env.get(key).map(|value| (*value).into()),
            b"{\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"status\"}}\n".as_slice(),
            &mut output,
        )
        .unwrap();
        let node = node.wait_with_output().unwrap();
        assert!(
            node.status.success(),
            "{case}: {}",
            String::from_utf8_lossy(&node.stderr)
        );
        let expected: Value = serde_json::from_slice(&node.stdout).unwrap();
        let response: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(expected["isError"], true, "{case}");
        assert_eq!(response["result"], expected, "{case}");
    }
}

#[test]
fn phone_standalone_claim_with_only_one_setting_matches_node() {
    let fixture = tempfile::tempdir().unwrap();
    let adb = fixture.path().join("adb");
    std::fs::write(&adb, "#!/bin/sh\nprintf 'List of devices attached\\n'\n").unwrap();
    std::fs::set_permissions(&adb, std::fs::Permissions::from_mode(0o700)).unwrap();
    for setting in ["OMB_HARNESS_URL", "OMB_PHONE_TOKEN"] {
        let env = BTreeMap::from([
            ("OMB_ADB_PATH", adb.to_str().unwrap()),
            ("HOME", fixture.path().to_str().unwrap()),
            ("PATH", "/usr/bin:/bin"),
            (
                setting,
                if setting == "OMB_HARNESS_URL" {
                    "http://127.0.0.1:9"
                } else {
                    "fixture-unused-token"
                },
            ),
        ]);
        let oracle = format!(
            "const {{callPhoneTool,createPhoneClaim}}=await import({});console.log(JSON.stringify(await callPhoneTool('status',{{}},createPhoneClaim())));",
            serde_json::to_string(&test_upstream::root().join("server/drivers/phone-proxy.ts"))
                .unwrap()
        );
        let node = Command::new(std::env::var("OMB_TEST_NODE").unwrap_or("node".into()))
            .args([
                "--experimental-strip-types",
                "--input-type=module",
                "--eval",
                &oracle,
            ])
            .env_clear()
            .envs(&env)
            .output()
            .unwrap();
        assert!(
            node.status.success(),
            "{setting}: {}",
            String::from_utf8_lossy(&node.stderr)
        );
        let expected: Value = serde_json::from_slice(&node.stdout).unwrap();
        let mut output = Vec::new();
        serve(
            StdioServer::Phone,
            &|key| env.get(key).map(|value| (*value).into()),
            b"{\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"status\"}}\n".as_slice(),
            &mut output,
        )
        .unwrap();
        let response: Value = serde_json::from_slice(&output).unwrap();
        assert!(expected.get("isError").is_none(), "{setting}");
        assert_eq!(response["result"], expected, "{setting}");
    }
}
