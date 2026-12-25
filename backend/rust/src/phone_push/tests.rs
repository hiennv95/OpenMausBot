use super::*;
use std::sync::Mutex as StdMutex;

const APNS: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const APNS_OTHER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const CREDENTIAL: &str =
    "omb_install_AAAAAAAAAAAAAAAAAAAAAA.BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";

fn apns(token: &str) -> Registration {
    Registration::parse(&json!({ "platform": "apns", "token": token })).unwrap()
}

fn ask(thread: &str) -> Value {
    json!({ "kind": "approval", "botId": "bot-1", "botName": "Ada", "threadId": thread, "body": "secret words" })
}

struct FakeRelay {
    answers: StdMutex<Vec<Option<RelayAnswer>>>,
    calls: StdMutex<Vec<(&'static str, Value)>>,
}

impl FakeRelay {
    fn new(answers: Vec<Option<RelayAnswer>>) -> Self {
        Self {
            answers: StdMutex::new(answers),
            calls: StdMutex::new(Vec::new()),
        }
    }

    fn calls(&self) -> Vec<(&'static str, Value)> {
        self.calls.lock().unwrap().clone()
    }
}

impl Relay for FakeRelay {
    fn access(&self) -> Option<Access> {
        Some(Access {
            control_plane: "http://127.0.0.1:1".into(),
            credential: CREDENTIAL.into(),
        })
    }

    fn post(
        &self,
        path: &'static str,
        body: &Value,
    ) -> impl Future<Output = Option<RelayAnswer>> + Send {
        self.calls.lock().unwrap().push((path, body.clone()));
        let mut answers = self.answers.lock().unwrap();
        let answer = if answers.is_empty() {
            Some(ok())
        } else {
            answers.remove(0)
        };
        async move { answer }
    }
}

use std::future::Future;

fn ok() -> RelayAnswer {
    RelayAnswer {
        status: 200,
        code: None,
        retry_after_ms: None,
    }
}

fn status(status: u16, code: Option<&str>) -> RelayAnswer {
    RelayAnswer {
        status,
        code: code.map(str::to_owned),
        retry_after_ms: None,
    }
}

#[test]
fn validators_follow_the_protocol() {
    assert!(apns_token(APNS));
    assert!(!apns_token(&APNS.to_uppercase()));
    assert!(!apns_token(&APNS[..63]));
    assert!(fcm_token(&format!("{}:x-_", "A".repeat(61))));
    assert!(!fcm_token(&"A".repeat(4097)));
    assert!(device_key("session:abc_-1") && device_key("companion:x"));
    assert!(
        !device_key("phone:x")
            && !device_key("session:")
            && !device_key(&format!("session:{}", "a".repeat(129)))
    );
    assert!(!device_key("session:é"));
    assert!(installation_credential(CREDENTIAL));
    assert!(!installation_credential(&CREDENTIAL[1..]));
    assert_eq!(collapse_id_of("t1", 7).as_deref(), Some("openmaus.t1.7"));
    assert_eq!(collapse_id_of(&"t".repeat(60), 7), None);
}

#[test]
fn a_registration_is_strict_and_normalized() {
    let parsed = Registration::parse(&json!({ "platform": "apns", "token": format!("  {}  ", APNS.to_uppercase()), "environment": "sandbox" })).unwrap();
    assert_eq!(parsed.token, APNS);
    assert!(parsed.sandbox);
    assert!(
        Registration::parse(&json!({ "platform": "apns", "token": APNS, "botChannels": [] }))
            .is_none()
    );
    assert!(
        Registration::parse(&json!({ "platform": "apns", "token": APNS, "extra": 1 })).is_none()
    );
    assert!(
        Registration::parse(
            &json!({ "platform": "fcm", "token": "A".repeat(64), "environment": "sandbox" })
        )
        .is_none()
    );
    assert!(
        Registration::parse(
            &json!({ "platform": "apns", "token": APNS, "kinds": ["approval", "nope"] })
        )
        .is_none()
    );
    assert!(
        Registration::parse(&json!({ "platform": "apns", "token": APNS, "pairing": null }))
            .is_none()
    );
    assert!(
        Registration::parse(&json!({ "platform": "apns", "token": APNS, "routineReports": "no" }))
            .is_none()
    );
    assert!(Registration::parse(&json!({ "token": APNS })).is_none());
    let fcm = Registration::parse(&json!({ "platform": "fcm", "token": "A".repeat(64), "botChannels": ["b1", "b1"], "pairing": "pairing-1" })).unwrap();
    assert_eq!(
        fcm.bot_channels.as_deref(),
        Some(&["b1".to_owned(), "b1".to_owned()][..])
    );
}

#[test]
fn registrations_round_trip_in_nodes_format() {
    let folder = tempfile::tempdir().unwrap();
    let (mut state, readable) = State::open(folder.path());
    assert!(readable && state.devices().is_empty());
    let input = Registration::parse(&json!({ "platform": "fcm", "token": "A".repeat(64), "kinds": ["done", "done"], "botChannels": ["b1", "b1"], "mutedBots": [], "routineReports": false })).unwrap();
    state
        .register("session:s1", &input, Number::from(5))
        .unwrap()
        .unwrap();
    let text = fs::read_to_string(folder.path().join(FILE)).unwrap();
    let expected = format!(
        "{{\n  \"version\": 1,\n  \"devices\": [\n    {{\n      \"key\": \"session:s1\",\n      \"platform\": \"fcm\",\n      \"token\": \"{}\",\n      \"environment\": \"production\",\n      \"kinds\": [\n        \"done\"\n      ],\n      \"botChannels\": [\n        \"b1\"\n      ],\n      \"routineReports\": false,\n      \"createdAt\": 5,\n      \"updatedAt\": 5\n    }}\n  ]\n}}\n",
        "A".repeat(64)
    );
    assert_eq!(text, expected);
    use std::os::unix::fs::MetadataExt;
    assert_eq!(
        fs::metadata(folder.path().join(FILE)).unwrap().mode() & 0o777,
        0o600
    );
    let (again, readable) = State::open(folder.path());
    assert!(readable);
    assert_eq!(again.devices(), state.devices());
    assert_eq!(
        again.device("session:s1").unwrap().public(),
        json!({ "platform": "fcm", "environment": "production", "kinds": ["done"], "botChannels": ["b1"], "mutedBots": [], "routineReports": false, "updatedAt": 5 })
    );
}

#[test]
fn a_file_node_would_refuse_reads_as_none() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join(FILE);
    fs::write(&file, json!({ "version": 1, "devices": [{ "key": "session:s1", "platform": "apns", "token": "short", "environment": "production", "kinds": [], "createdAt": 1, "updatedAt": 1 }] }).to_string()).unwrap();
    let (state, readable) = State::open(folder.path());
    assert!(!readable && state.devices().is_empty());
    fs::write(&file, json!({ "version": 1, "devices": [{ "key": "session:s1", "platform": "apns", "token": APNS, "environment": "production", "kinds": [], "createdAt": 1, "updatedAt": 1.5, "unknown": true }] }).to_string()).unwrap();
    let (state, readable) = State::open(folder.path());
    assert!(readable);
    assert_eq!(state.devices().len(), 1);
}

#[test]
fn a_token_moves_to_the_phone_that_paired_again_and_the_cap_holds() {
    let folder = tempfile::tempdir().unwrap();
    let (mut state, _) = State::open(folder.path());
    state
        .register("session:old", &apns(APNS), Number::from(1))
        .unwrap()
        .unwrap();
    let (_, drop) = state
        .register("session:new", &apns(APNS), Number::from(2))
        .unwrap()
        .unwrap();
    assert_eq!(drop, None);
    assert_eq!(state.devices().len(), 1);
    let (_, drop) = state
        .register("session:new", &apns(APNS_OTHER), Number::from(3))
        .unwrap()
        .unwrap();
    assert_eq!(drop.unwrap().path, UNREGISTER_PATH);
    assert_eq!(
        state.device("session:new").unwrap().created_at,
        Number::from(2)
    );
    for n in 0..49 {
        let token = format!("{n:064x}");
        state
            .register(&format!("session:p{n}"), &apns(&token), Number::from(4))
            .unwrap()
            .unwrap();
    }
    assert!(
        state
            .register(
                "session:one-more",
                &apns(&format!("{:064x}", 999)),
                Number::from(5)
            )
            .unwrap()
            .is_err()
    );
    assert!(state.remove("session:new").unwrap().unwrap().is_some());
    assert!(state.remove("session:new").unwrap().is_none());
}

#[test]
fn the_push_says_names_and_never_the_body() {
    let push = notification(
        &Pushable::of(&ask("t1")).unwrap(),
        Some(("room-1", "Team\nRoom")),
    )
    .unwrap();
    assert_eq!(
        push,
        json!({ "kind": "approval", "title": "Ada needs approval", "botId": "bot-1", "botName": "Ada", "threadId": "t1", "roomId": "room-1", "roomName": "Team Room" })
    );
    let done = json!({ "kind": "done", "botId": "b", "botName": "  ", "threadId": "t", "pushLine": "Daily sales\u{0}ready" });
    assert_eq!(
        notification(&Pushable::of(&done).unwrap(), None).unwrap()["title"],
        "MausBot: Daily sales ready"
    );
    assert!(
        notification(
            &Pushable::of(
                &json!({ "kind": "notice", "botId": "b", "botName": "n", "threadId": "t" })
            )
            .unwrap(),
            None
        )
        .is_none()
    );
    assert_eq!(clip(&"x".repeat(81), NAME_MAX).chars().count(), NAME_MAX);
    assert!(clip(&"x".repeat(81), NAME_MAX).ends_with('…'));
}

#[test]
fn offers_go_to_phones_that_are_away_and_coalesce() {
    let folder = tempfile::tempdir().unwrap();
    let (mut state, _) = State::open(folder.path());
    state
        .register("session:away", &apns(APNS), Number::from(1))
        .unwrap()
        .unwrap();
    state
        .register("session:live", &apns(APNS_OTHER), Number::from(1))
        .unwrap()
        .unwrap();
    let live = |key: &str| key == "session:live";
    let reaches = |_: &str| true;
    assert!(state.offer(&ask("t1"), 3, None, &live, &reaches, 1_000));
    assert_eq!(state.pending().len(), 1);
    assert_eq!(
        state.pending()[0].collapse_id.as_deref(),
        Some("openmaus.t1.3")
    );
    assert!(state.offer(&ask("t1"), 4, None, &live, &reaches, 1_001));
    assert_eq!(state.pending().len(), 1);
    assert_eq!(
        state.pending()[0].collapse_id.as_deref(),
        Some("openmaus.t1.4")
    );
    let job = state.next_due(1_001).unwrap();
    let attempt = state.prepare(&job, true, true, false, 1_001).unwrap();
    assert!(!attempt.send.to_string().contains("secret words"));
    assert_eq!(
        state.settle(job, Some(&ok()), 1_001).unwrap(),
        Outcome::Sent
    );
    state.offer(&ask("t1"), 5, None, &live, &reaches, 1_002);
    assert!(
        state.pending().is_empty(),
        "a sent slot waits out the coalescing window"
    );
    state.offer(&ask("t1"), 6, None, &live, &reaches, 1_001 + COALESCE_MS);
    assert_eq!(state.pending().len(), 1);
}

#[test]
fn failures_retry_pause_throttle_and_forget() {
    let folder = tempfile::tempdir().unwrap();
    let (mut state, _) = State::open(folder.path());
    state
        .register("session:a", &apns(APNS), Number::from(1))
        .unwrap()
        .unwrap();
    let none = |_: &str| false;
    let all = |_: &str| true;
    state.offer(&ask("t1"), 1, None, &none, &all, 0);
    let mut now = 0;
    for wait in RETRY_MS {
        let job = state.next_due(now).unwrap();
        state.prepare(&job, true, true, false, now).unwrap();
        assert_eq!(state.settle(job, None, now).unwrap(), Outcome::Retry);
        assert!(state.next_due(now + wait - 1).is_none());
        now += wait;
    }
    let job = state.next_due(now).unwrap();
    assert_eq!(
        state.settle(job, Some(&status(503, None)), now).unwrap(),
        Outcome::Retry
    );
    assert!(
        state.pending().is_empty(),
        "three retries, then the push is dropped"
    );

    state.offer(&ask("t2"), 2, None, &none, &all, now);
    let job = state.next_due(now).unwrap();
    assert_eq!(
        state.prepare(&job, true, true, false, now + MAX_AGE_MS + 1),
        Err(Outcome::Stale)
    );
    assert_eq!(
        state.prepare(&job, true, true, true, now),
        Err(Outcome::Live)
    );

    state.offer(&ask("t3"), 3, None, &none, &all, now);
    let job = state.next_due(now).unwrap();
    let throttled = RelayAnswer {
        status: 429,
        code: None,
        retry_after_ms: Some(5_000),
    };
    assert_eq!(
        state.settle(job, Some(&throttled), now).unwrap(),
        Outcome::Throttled
    );
    state.offer(&ask("t4"), 4, None, &none, &all, now + 4_999);
    assert!(state.pending().is_empty());

    now += 5_000;
    state.offer(&ask("t5"), 5, None, &none, &all, now);
    state.offer(
        &json!({ "kind": "question", "botId": "bot-1", "botName": "Ada", "threadId": "t6" }),
        6,
        None,
        &none,
        &all,
        now,
    );
    let job = state.next_due(now).unwrap();
    assert_eq!(
        state.settle(job, Some(&status(401, None)), now).unwrap(),
        Outcome::Paused
    );
    assert!(state.pending().is_empty());
    state.offer(&ask("t7"), 7, None, &none, &all, now);
    assert!(state.next_due(now + UNAVAILABLE_PAUSE_MS - 1).is_none());
    let job = state.next_due(now + UNAVAILABLE_PAUSE_MS).unwrap();
    assert_eq!(
        state.settle(job, Some(&status(410, None)), now).unwrap(),
        Outcome::Gone
    );
    assert!(state.devices().is_empty());
    assert!(
        fs::read_to_string(folder.path().join(FILE))
            .unwrap()
            .contains("\"devices\": []")
    );
}

#[test]
fn a_finished_reply_gives_way_near_the_hourly_cap() {
    let folder = tempfile::tempdir().unwrap();
    let (mut state, _) = State::open(folder.path());
    for at in 0..DEVICE_LOW_MAX as u64 {
        state.note_sent("session:a", at);
    }
    assert!(!state.room_for("session:a", false, 100));
    assert!(state.room_for("session:a", true, 100));
    assert!(state.room_for("session:a", false, DEVICE_WINDOW_MS + 100));
}

#[tokio::test]
async fn the_service_registers_sends_and_registers_again_an_unknown_device() {
    let folder = tempfile::tempdir().unwrap();
    let (state, _) = State::open(folder.path());
    let relay = FakeRelay::new(vec![
        Some(ok()),
        Some(status(404, Some(UNKNOWN_DEVICE))),
        Some(ok()),
        Some(ok()),
    ]);
    let push = PhonePush::new(state, relay);
    let answer = push
        .register("session:a", &apns(APNS), true)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(answer["relay"], "registered");
    assert_eq!(answer["push"], "on");
    push.offer(&ask("t1"), 9, None, true, &|_| false, &|_| true);
    push.drain(true, &|_| false).await.unwrap();
    let calls = push.relay.calls();
    let paths: Vec<_> = calls.iter().map(|(path, _)| *path).collect();
    assert_eq!(paths, [REGISTER_PATH, SEND_PATH, REGISTER_PATH, SEND_PATH]);
    assert_eq!(
        calls[0].1,
        json!({ "v": 1, "platform": "apns", "token": APNS, "environment": "production" })
    );
    assert_eq!(calls[1].1["collapseId"], "openmaus.t1.9");
    assert!(push.state().pending().is_empty());
    assert!(push.remove("session:a").await.unwrap());
    assert_eq!(push.relay.calls().last().unwrap().0, UNREGISTER_PATH);
    let off = push
        .register("session:a", &apns(APNS), false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        off,
        json!({ "push": "off", "device": null, "relay": "off" })
    );
}

#[test]
fn access_comes_from_env_or_the_tunnel_file() {
    let folder = tempfile::tempdir().unwrap();
    let env = |pairs: Vec<(&'static str, &'static str)>| {
        move |name: &str| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        }
    };
    assert_eq!(access_from(&env(vec![]), folder.path()), None);
    let found = access_from(
        &env(vec![
            (CREDENTIAL_ENV, CREDENTIAL),
            (CONTROL_PLANE_ENV, "http://127.0.0.1:9/"),
        ]),
        folder.path(),
    )
    .unwrap();
    assert_eq!(found.control_plane, "http://127.0.0.1:9");
    assert_eq!(
        access_from(
            &env(vec![
                (CREDENTIAL_ENV, CREDENTIAL),
                (CONTROL_PLANE_ENV, "http://example.com")
            ]),
            folder.path()
        ),
        None
    );
    assert_eq!(
        access_from(
            &env(vec![
                (CREDENTIAL_ENV, "nope"),
                (INSTALLATION_CREDENTIAL_ENV, CREDENTIAL)
            ]),
            folder.path()
        ),
        None
    );
    fs::write(
        folder.path().join(TUNNEL_FILE),
        json!({ TUNNEL_CREDENTIAL_FIELD: CREDENTIAL }).to_string(),
    )
    .unwrap();
    assert_eq!(
        access_from(&env(vec![]), folder.path())
            .unwrap()
            .control_plane,
        DEFAULT_CONTROL_PLANE
    );
    assert!(control_plane_origin("https://x.test/path").is_none());
    assert!(control_plane_origin("https://u@x.test").is_none());
}
