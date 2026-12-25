use super::*;

struct FakeKeys {
    next: u8,
    file: Option<String>,
}

impl Keys for FakeKeys {
    fn random(&mut self, bytes: &mut [u8]) {
        for byte in bytes {
            self.next = self.next.wrapping_add(1);
            *byte = self.next;
        }
    }
    fn read(&mut self) -> Option<String> {
        self.file.clone()
    }
    fn write(&mut self, text: &str) {
        self.file = Some(text.to_owned());
    }
}

struct NoRuns;

impl RunBook for NoRuns {
    fn receipt(&self, _: &str, _: &str) -> Option<String> {
        None
    }
    fn unfinished(&self, _: &str) -> usize {
        0
    }
}

const NOW: f64 = 1_798_000_000_000.0;

fn present(id: &str) -> bool {
    id == "b1"
}

#[test]
fn a_webhook_is_made_rotated_read_back_and_deleted() {
    let mut keys = FakeKeys {
        next: 0,
        file: None,
    };
    let mut hooks = Webhooks::load(None, false, NOW).expect("empty");
    let made = hooks.create(&json!({ "name": " Hook ", "prompt": "", "botId": "b1", "eventTypes": [" a ", "a", ""] }), NOW, &present, &mut keys).expect("made");
    assert!(made.secret.starts_with("whsec_"));
    let id = made.webhook["id"].as_str().unwrap().to_owned();
    assert_eq!(made.webhook["eventTypes"], json!(["a"]));
    assert!(made.webhook.get("secretHash").is_none());
    let (_, secret) = hooks.current(&id, keys.file.clone()).expect("there");
    assert_eq!(secret.as_deref(), Some(made.secret.as_str()));
    let endpoint = Webhooks::endpoint_of(&made.webhook);
    assert!(hooks.authorize(&endpoint, &made.secret) && !hooks.authorize(&endpoint, "whsec_wrong"));
    let rotated = hooks
        .rotate(&id, NOW + 1.0, &mut keys)
        .expect("ok")
        .expect("there");
    assert!(
        !hooks.authorize(&endpoint, &made.secret) && hooks.authorize(&endpoint, &rotated.secret)
    );
    let text = hooks.file_text().expect("readable");
    let again = Webhooks::load(Some(&text), false, NOW).expect("reload");
    assert_eq!(again.list().len(), 1);
    assert!(hooks.remove(&id, NOW).expect("ok") && !hooks.remove(&id, NOW).expect("ok"));
    assert_eq!(
        hooks
            .create(
                &json!({ "name": "x", "prompt": "", "botId": "b2" }),
                NOW,
                &present,
                &mut keys
            )
            .err(),
        Some(fail(400, "That MAUS no longer exists"))
    );
}

#[test]
fn deliveries_are_captured_ignored_deduplicated_and_limited() {
    let mut keys = FakeKeys {
        next: 0,
        file: None,
    };
    let mut hooks = Webhooks::load(None, false, NOW).expect("empty");
    let made = hooks.create(&json!({ "name": "H", "prompt": "", "botId": "b1", "enabled": false, "verificationPending": true, "payloadFilter": { "action": "opened" } }), NOW, &present, &mut keys).expect("made");
    let endpoint = Webhooks::endpoint_of(&made.webhook);
    let event = |id: &str, action: &str| Event {
        payload: Some(json!({ "action": action })),
        content_type: Some("application/json".into()),
        event_name: None,
        delivery_id: Some(id.into()),
        user_agent: None,
    };
    let captured = hooks
        .receive(
            &endpoint,
            &event("d1", "x"),
            NOW,
            &present,
            &NoRuns,
            &mut keys,
        )
        .expect("captured");
    let Outcome::Done(captured) = captured else {
        panic!("captured")
    };
    assert_eq!(captured["captured"], true);
    assert_eq!(
        hooks
            .receive(
                &endpoint,
                &event("d2", "x"),
                NOW,
                &present,
                &NoRuns,
                &mut keys
            )
            .err(),
        Some(fail(409, "This webhook is paused"))
    );
    let id = made.webhook["id"].as_str().unwrap();
    hooks
        .update(id, &json!({ "enabled": true }), NOW, &present)
        .expect("ok");
    let ignored = hooks
        .receive(
            &endpoint,
            &event("d3", "closed"),
            NOW,
            &present,
            &NoRuns,
            &mut keys,
        )
        .expect("ignored");
    let Outcome::Done(ignored) = ignored else {
        panic!("ignored")
    };
    assert_eq!(ignored["ignored"], true);
    let Ok(Outcome::Run(pending)) = hooks.receive(
        &endpoint,
        &event("d4", "Opened "),
        NOW,
        &present,
        &NoRuns,
        &mut keys,
    ) else {
        panic!("a delivery that clears every check waits for its run")
    };
    assert_eq!(pending.delivery_id, "d4");
    for at in 0..9 {
        let _ = hooks.receive(
            &endpoint,
            &event(&format!("r{at}"), "opened"),
            NOW + 1.0,
            &present,
            &NoRuns,
            &mut keys,
        );
    }
    assert_eq!(
        hooks
            .receive(
                &endpoint,
                &event("r10", "opened"),
                NOW + 2.0,
                &present,
                &NoRuns,
                &mut keys
            )
            .err(),
        Some(fail(429, "Webhook rate limit exceeded"))
    );
    let outcomes: Vec<&str> = hooks
        .attempts
        .iter()
        .map(|a| a["outcome"].as_str().unwrap())
        .collect();
    assert_eq!(outcomes, ["captured", "rejected", "ignored", "rejected"]);
    hooks.record_unauthorized(&endpoint, &Event::default(), false, NOW + 3.0, &mut keys);
    hooks.record_unauthorized(&endpoint, &Event::default(), false, NOW + 4.0, &mut keys);
    assert_eq!(
        hooks.attempts.last().unwrap()["reason"],
        "Invalid webhook URL or secret (2 requests)"
    );
    assert_eq!(
        credential("http://127.0.0.1:9/", "wh_x", "a b/c")["url"],
        "http://127.0.0.1:9/hooks/wh_x/a%20b%2Fc"
    );
}
