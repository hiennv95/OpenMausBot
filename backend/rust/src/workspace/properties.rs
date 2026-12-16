use super::*;
use proptest::prelude::*;

fn person() -> impl Strategy<Value = Option<String>> {
    prop::option::of(prop::sample::select(vec!["p_ada", "p_ben", ""]).prop_map(str::to_owned))
}

fn publish(workspace: &Workspace, person: Option<String>) {
    let mut state = workspace.state.lock().expect("workspace lock");
    workspace.publish_event(
        &mut state,
        "bot",
        json!({ "bot": { "id": "b" } }),
        None,
        None,
        person,
    );
}

/// The sequences a stream yields until nothing more arrives.
async fn drain(mut subscriber: Subscriber) -> (Vec<u64>, Subscriber) {
    let mut seen = Vec::new();
    loop {
        let parked = Subscriber {
            workspace: subscriber.workspace.clone(),
            updates: subscriber.updates.clone(),
            sequence: subscriber.sequence,
            hello: None,
            whole_listener: None,
            next_heartbeat: subscriber.next_heartbeat,
            reader: ReadGrant::Owner,
            person: subscriber.person.clone(),
            seen: read_grant::Seen::default(),
            _slot: subscriber
                .workspace
                .slots
                .clone()
                .try_acquire_owned()
                .unwrap(),
        };
        match tokio::time::timeout(Duration::from_millis(5), parked.next()).await {
            Ok(Some((_, next))) => {
                seen.push(next.sequence);
                subscriber = next;
            }
            _ => return (seen, subscriber),
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 200,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn a_stream_yields_exactly_the_frames_its_person_may_see(
        viewer in person(),
        replayed in prop::collection::vec(person(), 0..6),
        live in prop::collection::vec(person(), 0..6),
    ) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .unwrap();
        runtime.block_on(async {
            let workspace = Arc::new(Workspace::from_fixture(Fixture {
                epoch: "fixture".into(),
                snapshot: Map::new(),
            }));
            let tip = workspace.state.lock().expect("workspace lock").sequence;
            // Pinned Node's rule: an unaddressed frame reaches every stream, an addressed one
            // only that person's.
            let visible = |frames: &[Option<String>], first: u64| -> Vec<u64> {
                (first..)
                    .zip(frames)
                    .filter(|(_, to)| to.is_none() || **to == viewer)
                    .map(|(seq, _)| seq)
                    .collect()
            };
            for to in &replayed {
                publish(&workspace, to.clone());
            }
            let subscriber = Subscriber {
                workspace: workspace.clone(),
                updates: workspace.updates.subscribe(),
                sequence: tip,
                hello: None,
                whole_listener: None,
                next_heartbeat: Instant::now() + DEFAULT_HEARTBEAT,
                reader: ReadGrant::Owner,
                person: viewer.clone(),
                seen: read_grant::Seen::default(),
                _slot: workspace.slots.clone().try_acquire_owned().unwrap(),
            };
            let (seen, subscriber) = drain(subscriber).await;
            prop_assert_eq!(seen, visible(&replayed, tip + 1));
            for to in &live {
                publish(&workspace, to.clone());
            }
            let (seen, _) = drain(subscriber).await;
            prop_assert_eq!(seen, visible(&live, tip + 1 + replayed.len() as u64));
            Ok(())
        })?;
    }
}
