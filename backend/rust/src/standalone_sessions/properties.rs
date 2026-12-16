use super::*;
use proptest::prelude::*;
use proptest::test_runner::TestRunner;
use std::cell::{Cell, RefCell};

#[path = "../../tests/support/node_oracle.rs"]
mod node_oracle;

use node_oracle::Oracle;

/// One Cookie field as Latin-1 text, which is how Node reads header bytes.
fn cookie_field() -> impl Strategy<Value = String> {
    let part = prop_oneof![
        4 => prop::sample::select(vec![
            "omb", "omb", "theme", "omb_x", "=", "=", " ", "\t", "fresh", "stale", "", "é", "\u{a0}",
            "\u{85}", "\"",
        ]).prop_map(str::to_owned),
        1 => "[!-~]{0,6}",
    ];
    let pair = prop::collection::vec(part, 0..5).prop_map(|parts| parts.concat());
    prop::collection::vec(pair, 0..4).prop_map(|pairs| pairs.join(";"))
}

#[test]
fn the_session_cookie_matches_pinned_node_across_repeated_fields() {
    let oracle = RefCell::new(Oracle::start());
    let config = ProptestConfig {
        cases: 3000,
        failure_persistence: None,
        ..ProptestConfig::default()
    };
    TestRunner::new(config)
        .run(&prop::collection::vec(cookie_field(), 0..4), |fields| {
            let mut headers = HeaderMap::new();
            for field in &fields {
                let bytes: Vec<u8> = field.chars().map(|ch| ch as u8).collect();
                headers.append(header::COOKIE, HeaderValue::from_bytes(&bytes).unwrap());
            }
            let node = oracle.borrow_mut().ask(&serde_json::json!(
                {"op": "cookie", "fields": fields, "name": "omb"}
            ));
            // An empty value or one outside ASCII is never a token.
            let node = node
                .as_str()
                .filter(|value| !value.is_empty() && value.is_ascii());
            let rust = cookie_value(&headers, "omb")
                .filter(|value| !value.is_empty() && value.is_ascii());
            prop_assert_eq!(rust, node);
            Ok(())
        })
        .unwrap();
}

thread_local! {
    static CLOCK: Cell<u64> = const { Cell::new(0) };
}

fn clock() -> u64 {
    CLOCK.get()
}

fn pair(store: &mut SessionStore, installation: Option<&str>) -> ExchangeResult {
    let installation = installation.map(str::to_owned);
    let code = store
        .open_pairing(PairingRequest {
            label: "Fixture phone".into(),
            scopes: Some(vec![Scope::Client]),
            ttl_ms: None,
            token_ttl_ms: None,
            installation: installation.clone(),
            renewal: false,
        })
        .expect("open pairing")
        .credential;
    store
        .exchange(ExchangeInput {
            code,
            label: "Fixture phone".into(),
            source: "192.0.2.42".into(),
            user_agent: None,
            platform: Some("ios".into()),
            installation,
            attempt_id: None,
            browser: false,
        })
        .expect("exchange")
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 200,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn logout_ends_exactly_one_session_and_expiry_ends_each(
        installations in prop::collection::vec(prop::option::of(0..2u8), 1..6),
        logouts in prop::collection::vec(any::<prop::sample::Index>(), 0..4),
    ) {
        CLOCK.set(1_700_000_000_000);
        let dir = tempfile::tempdir().unwrap();
        let mut store = SessionStore::open(dir.path()).unwrap();
        store.now = clock;
        let names = ["installation-aaaaaaaa", "installation-bbbbbbbb"];
        let mut live: Vec<(ExchangeResult, bool)> = installations
            .iter()
            .map(|at| (pair(&mut store, at.map(|at| names[usize::from(at)])), true))
            .collect();
        // Pairing an installation again may replace its earlier session.
        for (session, alive) in &mut live {
            *alive = store.authenticate(&session.token).is_some();
        }
        for logout in logouts {
            let at = logout.index(live.len());
            let ended = store.revoke_session(&live[at].0.session.id, false).unwrap();
            prop_assert_eq!(ended, live[at].1);
            live[at].1 = false;
            let mut reopened = SessionStore::open(dir.path()).unwrap();
            reopened.now = clock;
            for (session, alive) in &live {
                prop_assert_eq!(store.authenticate(&session.token).is_some(), *alive);
                prop_assert_eq!(reopened.authenticate(&session.token).is_some(), *alive);
            }
        }
        CLOCK.set(u64::MAX);
        for (session, _) in &live {
            prop_assert!(store.authenticate(&session.token).is_none());
        }
    }
}
