use super::*;
use axum::body::to_bytes;
use axum::http::Request;
use tower::ServiceExt;

const OWNER: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const RUN: &str = "turnAAAA1";
const OTHER: &str = "turnBBBB2";

fn request(method: &str, path: &str, credential: Option<&str>) -> Request<Body> {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, "127.0.0.1");
    match credential {
        Some(token) => request.header(header::AUTHORIZATION, format!("Bearer {token}")),
        None => request.header("x-openmausbot-desktop-owner", OWNER),
    }
    .body(Body::empty())
    .unwrap()
}

async fn bytes(response: Response) -> (StatusCode, HeaderMap, Vec<u8>) {
    let status = response.status();
    let headers = response.headers().clone();
    let body = to_bytes(response.into_body(), 64 << 20).await.unwrap();
    (status, headers, body.to_vec())
}

async fn said(response: Response) -> (StatusCode, Value) {
    let (status, _, body) = bytes(response).await;
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

struct Fixture {
    directory: tempfile::TempDir,
    app: Router,
    member: String,
    _sessions: Arc<crate::standalone_sessions::StandaloneAuth>,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let dir = directory.path();
        std::fs::write(
            dir.join("bots.json"),
            json!([
                { "id": "open", "threadId": "t1", "tasks": [{ "threadId": "t2" }] },
                { "id": "secret", "threadId": "s1", "tasks": [], "visibility": "admins" }
            ])
            .to_string(),
        )
        .unwrap();
        let desktop = Arc::new(Desktop::for_fixture_test([b'a'; 43]));
        let (authority, member, _) =
            crate::standalone_sessions::StandaloneAuth::read_test_session(desktop.clone(), dir);
        desktop.bind_sessions(&authority).unwrap();
        let lease = Arc::new(Mutex::new(WorkspaceLease::acquire(dir).unwrap()));
        Self {
            app: router(desktop, lease),
            directory,
            member,
            _sessions: authority,
        }
    }

    fn turn(&self, thread: &str, run: &str) -> std::path::PathBuf {
        let path = self.directory.path().join(ROOT).join(thread).join(run);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn steps(&self, thread: &str, run: &str, lines: &[String]) {
        std::fs::write(self.turn(thread, run).join(STEPS_FILE), lines.join("\n")).unwrap();
    }

    async fn get(&self, path: &str, credential: Option<&str>) -> Response {
        self.app
            .clone()
            .oneshot(request("GET", path, credential))
            .await
            .unwrap()
    }
}

fn step(number: u64, run: &str, image: Option<&str>) -> String {
    json!({ "v": 1, "step": number, "at": number, "threadId": "t1", "generation": run, "image": image, "action": "click" })
        .to_string()
}

#[test]
fn names_match_pinned_node_patterns() {
    assert!(generation("abcdEFGH"));
    assert!(generation(&"a-".repeat(32)));
    assert!(!generation(&"a".repeat(65)));
    assert!(!generation("abcdEFG"));
    assert!(!generation("abcd_EFGH"));
    assert!(!generation("../../../x"));
    assert!(image_name("step-000001.jpg"));
    assert!(image_name("step-000000000001.jpg"));
    assert!(!image_name("step-0000000000001.jpg"));
    assert!(!image_name("step-00001.jpg"));
    assert!(!image_name("step-000001.jpeg"));
    assert!(!image_name("step-00000a.jpg"));
    assert!(!image_name("../step-000001.jpg"));
    assert!(word("t_1-a", 128) && !word("t.1", 128) && !word("", 128));
    assert!(!word(&"a".repeat(129), 128));
    assert_eq!(count(None, 1, 500), Ok(None));
    assert_eq!(count(Some("500"), 1, 500), Ok(Some(500)));
    for bad in ["0", "501", "", "-1", "1.5", " 1", "1e2", "0000000000001"] {
        assert_eq!(count(Some(bad), 1, 500), Err(()), "{bad}");
    }
    assert_eq!(count(Some("000000000000"), 0, u64::MAX), Ok(Some(0)));
    assert!(matches!(
        target("/api/threads/t1/evidence"),
        Some(Target::List("t1"))
    ));
    assert!(matches!(
        target("/api/threads/t1/evidence.tar"),
        Some(Target::Tar("t1"))
    ));
    assert!(matches!(
        target("/api/threads/t1/evidence/turnAAAA1/step-000001.jpg"),
        Some(Target::Image("t1", "turnAAAA1", "step-000001.jpg"))
    ));
    assert!(target("/api/threads/t.1/evidence").is_none());
    assert!(target("/api/threads/t1/evidence/turn/step-000001.jpg").is_none());
    assert!(target("/api/threads/t1/evidence/turnAAAA1/step-1.jpg").is_none());
}

#[test]
fn a_tar_header_is_posix_ustar_with_a_valid_checksum() {
    let block = tar_header("turnAAAA1/step-000001.jpg", 1234, 1_700_000_000).unwrap();
    assert_eq!(&block[..25], b"turnAAAA1/step-000001.jpg");
    assert_eq!(&block[100..108], b"0000600\0");
    assert_eq!(&block[124..136], b"00000002322\0");
    assert_eq!(&block[257..265], b"ustar\x0000");
    assert_eq!(block[156], b'0');
    let mut copy = block;
    copy[148..156].fill(b' ');
    let sum: u32 = copy.iter().map(|byte| u32::from(*byte)).sum();
    assert_eq!(&block[148..156], format!("{sum:06o}\0 ").as_bytes());
    assert!(tar_header(&"a".repeat(101), 1, 0).is_err());
}

#[tokio::test]
async fn steps_are_listed_in_order_with_their_screenshots_as_pinned_node_lists_them() {
    let fixture = Fixture::new();
    fixture.steps(
        "t1",
        RUN,
        &[
            step(5, RUN, Some("step-000005.jpg")),
            step(2, RUN, Some("step-000002.jpg")),
            step(9, OTHER, None),
            "not json".into(),
            "[1]".into(),
            json!({ "step": "3", "generation": RUN }).to_string(),
            String::new(),
            step(3, RUN, Some("../../bots.json")),
        ],
    );
    fixture.steps("t1", OTHER, &[step(4, OTHER, None)]);
    std::fs::write(fixture.turn("t1", RUN).join("step-000002.jpg"), b"jpeg-2").unwrap();
    let (status, body) = said(fixture.get("/api/threads/t1/evidence", None).await).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["threadId"], "t1");
    assert_eq!(body["nextAfter"], Value::Null);
    let steps = body["steps"].as_array().unwrap();
    let numbers: Vec<_> = steps.iter().map(|step| step["step"].clone()).collect();
    assert_eq!(numbers, vec![json!(2), json!(3), json!(4), json!(5)]);
    assert_eq!(
        steps[0]["imageUrl"],
        format!("/api/threads/t1/evidence/{RUN}/step-000002.jpg")
    );
    assert!(steps[0].get("imageGone").is_none());
    assert_eq!(steps[1]["imageUrl"], Value::Null);
    assert!(steps[1].get("imageGone").is_none());
    assert_eq!(steps[2]["imageUrl"], Value::Null);
    assert_eq!(steps[3]["imageUrl"], Value::Null);
    assert_eq!(steps[3]["imageGone"], "evicted");
    let keys: Vec<_> = steps[0].as_object().unwrap().keys().cloned().collect();
    assert_eq!(
        keys,
        [
            "v",
            "step",
            "at",
            "threadId",
            "generation",
            "image",
            "action",
            "imageUrl"
        ]
    );

    let (_, body) = said(
        fixture
            .get("/api/threads/t1/evidence?after=2&limit=2", None)
            .await,
    )
    .await;
    let numbers: Vec<_> = body["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|step| step["step"].clone())
        .collect();
    assert_eq!(
        (numbers, body["nextAfter"].clone()),
        (vec![json!(3), json!(4)], json!(4))
    );
    let (_, body) = said(
        fixture
            .get(
                &format!("/api/threads/t1/evidence?generation={OTHER}"),
                None,
            )
            .await,
    )
    .await;
    assert_eq!(body["steps"].as_array().unwrap().len(), 1);
    for query in [
        "generation=short",
        "generation=",
        "after=-1",
        "limit=0",
        "limit=501",
        "after=x",
    ] {
        let (status, body) = said(
            fixture
                .get(&format!("/api/threads/t1/evidence?{query}"), None)
                .await,
        )
        .await;
        assert_eq!(
            (status, body),
            (StatusCode::BAD_REQUEST, json!({ "error": QUERY_ERROR })),
            "{query}"
        );
    }
    let (status, body) = said(fixture.get("/api/threads/t2/evidence", None).await).await;
    assert_eq!(
        (status, body),
        (
            StatusCode::OK,
            json!({ "threadId": "t2", "steps": [], "nextAfter": null })
        )
    );
}

#[tokio::test]
async fn links_in_the_store_are_never_followed() {
    let fixture = Fixture::new();
    let outside = fixture.directory.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("step-000001.jpg"), b"secret").unwrap();
    std::fs::write(
        outside.join(STEPS_FILE),
        step(1, RUN, Some("step-000001.jpg")),
    )
    .unwrap();
    let turn = fixture.turn("t1", RUN);
    std::os::unix::fs::symlink(
        outside.join("step-000001.jpg"),
        turn.join("step-000001.jpg"),
    )
    .unwrap();
    std::os::unix::fs::symlink(outside.join(STEPS_FILE), turn.join(STEPS_FILE)).unwrap();
    std::os::unix::fs::symlink(
        &outside,
        fixture.directory.path().join(ROOT).join("t1").join(OTHER),
    )
    .unwrap();
    std::os::unix::fs::symlink(&turn, fixture.directory.path().join(ROOT).join("t2")).unwrap();
    let (_, body) = said(fixture.get("/api/threads/t1/evidence", None).await).await;
    assert_eq!(body["steps"], json!([]));
    let (_, body) = said(fixture.get("/api/threads/t2/evidence", None).await).await;
    assert_eq!(body["steps"], json!([]));
    for path in [
        format!("/api/threads/t1/evidence/{RUN}/step-000001.jpg"),
        format!("/api/threads/t1/evidence/{OTHER}/step-000001.jpg"),
        format!("/api/threads/t2/evidence/{RUN}/step-000001.jpg"),
    ] {
        let (status, body) = said(fixture.get(&path, None).await).await;
        assert_eq!(
            (status, body),
            (
                StatusCode::NOT_FOUND,
                json!({ "error": "no such screenshot" })
            ),
            "{path}"
        );
    }
}

#[tokio::test]
async fn a_screenshot_is_served_as_a_private_jpeg() {
    let fixture = Fixture::new();
    let image = vec![7u8; 200_000];
    std::fs::write(fixture.turn("t1", RUN).join("step-000001.jpg"), &image).unwrap();
    let (status, headers, body) = bytes(
        fixture
            .get(
                &format!("/api/threads/t1/evidence/{RUN}/step-000001.jpg"),
                None,
            )
            .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "image/jpeg");
    assert_eq!(headers[header::CACHE_CONTROL], "private, no-store");
    assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert_eq!(body, image);
    let (status, body) = said(
        fixture
            .get(
                &format!("/api/threads/t1/evidence/{RUN}/step-000002.jpg"),
                None,
            )
            .await,
    )
    .await;
    assert_eq!(
        (status, body),
        (
            StatusCode::NOT_FOUND,
            json!({ "error": "no such screenshot" })
        )
    );
    std::fs::create_dir_all(fixture.turn("gone", RUN)).unwrap();
    std::fs::write(fixture.turn("gone", RUN).join("step-000001.jpg"), b"x").unwrap();
    let (status, body) = said(
        fixture
            .get(
                &format!("/api/threads/gone/evidence/{RUN}/step-000001.jpg"),
                None,
            )
            .await,
    )
    .await;
    assert_eq!(
        (status, body),
        (
            StatusCode::NOT_FOUND,
            json!({ "error": "no such screenshot" })
        )
    );
}

#[tokio::test]
async fn a_conversation_no_bot_holds_or_a_member_cannot_read_is_not_found() {
    let fixture = Fixture::new();
    fixture.steps("s1", RUN, &[step(1, RUN, Some("step-000001.jpg"))]);
    std::fs::write(fixture.turn("s1", RUN).join("step-000001.jpg"), b"secret").unwrap();
    let member = Some(fixture.member.as_str());
    let missing = json!({ "error": "no such conversation" });
    for path in [
        "/api/threads/s1/evidence".to_owned(),
        "/api/threads/s1/evidence.tar".to_owned(),
        format!("/api/threads/s1/evidence/{RUN}/step-000001.jpg"),
    ] {
        let (status, body) = said(fixture.get(&path, member).await).await;
        assert_eq!(
            (status, body),
            (StatusCode::NOT_FOUND, missing.clone()),
            "{path}"
        );
    }
    let (status, _) = said(fixture.get("/api/threads/s1/evidence", None).await).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = said(fixture.get("/api/threads/t1/evidence", member).await).await;
    assert_eq!(status, StatusCode::OK);
    for path in [
        "/api/threads/nobody/evidence",
        "/api/threads/nobody/evidence.tar",
    ] {
        let (status, body) = said(fixture.get(path, None).await).await;
        assert_eq!(
            (status, body),
            (StatusCode::NOT_FOUND, missing.clone()),
            "{path}"
        );
    }
    let response = fixture
        .app
        .clone()
        .oneshot(request("DELETE", "/api/threads/t1/evidence", None))
        .await
        .unwrap();
    let (status, body) = said(response).await;
    assert_eq!(
        (status, body),
        (
            StatusCode::NOT_FOUND,
            json!({ "error": "no route: DELETE /api/threads/t1/evidence" })
        )
    );
}

/// The entries of a tar stream: name, mode, size and body.
fn entries(tar: &[u8]) -> Vec<(String, String, Vec<u8>)> {
    let mut found = Vec::new();
    let mut at = 0;
    loop {
        let block = &tar[at..at + BLOCK];
        if block.iter().all(|byte| *byte == 0) {
            assert!(tar[at..].iter().all(|byte| *byte == 0));
            assert_eq!(tar.len() - at, 2 * BLOCK);
            return found;
        }
        let mut copy = block.to_vec();
        copy[148..156].fill(b' ');
        let sum: u32 = copy.iter().map(|byte| u32::from(*byte)).sum();
        assert_eq!(&block[148..156], format!("{sum:06o}\0 ").as_bytes());
        let name = String::from_utf8(
            block[..100]
                .iter()
                .copied()
                .take_while(|byte| *byte != 0)
                .collect(),
        )
        .unwrap();
        let mode = String::from_utf8(block[100..107].to_vec()).unwrap();
        let size = u64::from_str_radix(std::str::from_utf8(&block[124..135]).unwrap(), 8).unwrap()
            as usize;
        at += BLOCK;
        found.push((name, mode, tar[at..at + size].to_vec()));
        at += size.div_ceil(BLOCK) * BLOCK;
    }
}

#[tokio::test]
async fn the_export_holds_the_index_and_each_kept_screenshot_once() {
    let fixture = Fixture::new();
    fixture.steps(
        "t1",
        RUN,
        &[
            step(1, RUN, Some("step-000001.jpg")),
            step(2, RUN, Some("step-000001.jpg")),
            step(3, RUN, Some("step-000003.jpg")),
            step(4, RUN, None),
        ],
    );
    let image = vec![9u8; 70_000];
    std::fs::write(fixture.turn("t1", RUN).join("step-000001.jpg"), &image).unwrap();
    let (status, headers, body) =
        bytes(fixture.get("/api/threads/t1/evidence.tar", None).await).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "application/x-tar");
    assert_eq!(
        headers[header::CONTENT_DISPOSITION],
        "attachment; filename=\"browser-steps-t1.tar\""
    );
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    let found = entries(&body);
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].0, "index.json");
    assert_eq!(found[0].1, "0000600");
    assert_eq!(
        found[1],
        (format!("{RUN}/step-000001.jpg"), "0000600".into(), image)
    );
    let text = String::from_utf8(found[0].2.clone()).unwrap();
    assert!(
        text.ends_with("}\n")
            && text.starts_with("{\n \"v\": 1,\n \"threadId\": \"t1\",\n \"exportedAt\": ")
    );
    let index: Value = serde_json::from_str(&text).unwrap();
    let images: Vec<_> = index["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|step| step["image"].clone())
        .collect();
    let kept = json!(format!("{RUN}/step-000001.jpg"));
    assert_eq!(images, vec![kept.clone(), kept, Value::Null, Value::Null]);
    assert_eq!(index["steps"][2]["imageGone"], "evicted");
    assert!(
        index["steps"]
            .as_array()
            .unwrap()
            .iter()
            .all(|step| step.get("imageUrl").is_none())
    );
    let keys: Vec<_> = index["steps"][2]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert_eq!(
        keys,
        [
            "v",
            "step",
            "at",
            "threadId",
            "generation",
            "image",
            "action",
            "imageGone"
        ]
    );
}

#[test]
fn a_closed_download_stops_the_writer() {
    let (sender, receiver) = mpsc::channel(1);
    drop(receiver);
    let mut out = Channel {
        sender,
        buffer: Vec::new(),
    };
    let dir = tempfile::tempdir().unwrap();
    let thread = File::open(dir.path()).unwrap();
    assert!(
        write_tar("t1", Some(&thread), 0, &mut out)
            .and_then(|()| out.flush())
            .is_err()
    );
}
