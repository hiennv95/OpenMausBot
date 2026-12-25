use super::*;
use crate::codex::run::spawn_process;

const GIB: u64 = 1 << 30;

fn settings<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
    |name| {
        pairs
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| (*value).to_owned())
    }
}

#[test]
fn an_idle_app_server_stays_as_long_and_as_many_as_node_keeps() {
    for (pairs, box_bytes, seconds) in [
        (&[][..], 16 * GIB, 600),
        (&[][..], 2 * GIB, 150),
        (&[("OMB_SESSION_IDLE_MS", "20000")][..], 16 * GIB, 20),
        (
            &[
                ("OMB_SESSION_IDLE_MS", "20000"),
                ("OMB_CODEX_SESSION_IDLE_MS", "1"),
            ][..],
            16 * GIB,
            10,
        ),
        (&[("OMB_SESSION_IDLE_MS", "3000000000")][..], 16 * GIB, 600),
    ] {
        assert_eq!(
            idle_time(&settings(pairs), box_bytes),
            Duration::from_secs(seconds)
        );
    }
    for (box_bytes, most) in [(2 * GIB, 1), (4 * GIB, 4), (12 * GIB, 6), (64 * GIB, 8)] {
        assert_eq!(idle_cap(&settings(&[]), box_bytes), most);
    }
    assert_eq!(
        idle_cap(&settings(&[("OMB_IDLE_ENGINES_MAX", "2")]), 64 * GIB),
        2
    );
}

#[test]
fn any_change_to_what_a_process_was_started_with_makes_another_contract() {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir(home.path().join(".codex")).unwrap();
    let cli = home.path().join("codex");
    std::fs::write(&cli, "one").unwrap();
    let cli = cli.to_str().unwrap();
    let env = |key: &str| {
        let mut env = Entries::default();
        env.set("KEY", key.to_owned());
        env
    };
    let args = vec!["app-server".to_owned()];
    let make = |args: &[String], key: &str, cwd: &str, model: &str, login: Option<&str>| {
        Contract::new(
            cli,
            args,
            &env(key),
            home.path(),
            cwd,
            json!({"model": model}),
            login.map(str::to_owned),
        )
    };
    let base = make(&args, "a", "/w", "m", None);
    assert!(base == make(&args, "a", "/w", "m", None));
    for other in [
        make(&[], "a", "/w", "m", None),
        make(&args, "b", "/w", "m", None),
        make(&args, "a", "/x", "m", None),
        make(&args, "a", "/w", "n", None),
        make(&args, "a", "/w", "m", Some("signed in")),
    ] {
        assert!(base != other);
    }
    std::fs::write(home.path().join(".codex/config.toml"), "changed").unwrap();
    assert!(base != make(&args, "a", "/w", "m", None));
    let configured = make(&args, "a", "/w", "m", None);
    std::fs::write(cli, "updated").unwrap();
    assert!(configured != make(&args, "a", "/w", "m", None));
}

fn contract(cwd: &str) -> Contract {
    Contract::new(
        "/bin/sh",
        &[],
        &Entries::default(),
        Path::new("/nowhere"),
        cwd,
        Value::Null,
        None,
    )
}

fn process() -> (Box<Kept>, i32) {
    let argv = vec!["-c".to_owned(), "exec /bin/cat >/dev/null".to_owned()];
    let process = spawn_process("/bin/sh", argv, &Entries::default(), "/").unwrap();
    let pid = i32::try_from(process.pid.unwrap()).unwrap();
    let kept = Box::new(Kept {
        process,
        contract: contract("/"),
        native: "native".into(),
        config: Value::Null,
        cwd: "/".into(),
        next_id: 2,
        usage_total: None,
        approval: Approval {
            thread: Value::Null,
            turn: Value::Null,
        },
        thread_path: Value::Null,
    });
    (kept, pid)
}

fn running(pid: i32) -> bool {
    rustix::process::test_kill_process(rustix::process::Pid::from_raw(pid).unwrap()).is_ok()
}

fn pool() -> Arc<Warm> {
    Arc::new(Warm::from_env(
        settings(&[("OMB_IDLE_ENGINES_MAX", "1")]),
        16 * GIB,
    ))
}

const KEY: (&str, &str) = ("codex", "thread");

#[tokio::test]
async fn a_kept_process_serves_only_the_same_contract_and_native_thread() {
    let warm = pool();
    let (kept, pid) = process();
    warm.keep(KEY, kept, 1);
    assert!(
        warm.take(("other", "thread"), contract("/"), Some("native".into()))
            .await
            .is_none()
    );
    let taken = warm
        .take(KEY, contract("/"), Some("native".into()))
        .await
        .expect("the same turn takes it");
    assert!(running(pid));
    warm.keep(KEY, taken, 1);
    assert!(
        warm.take(KEY, contract("/tmp"), Some("native".into()))
            .await
            .is_none()
    );
    assert!(
        !running(pid),
        "a changed contract ends it before the answer"
    );

    for native in [None, Some("another".to_owned())] {
        let (kept, pid) = process();
        warm.keep(KEY, kept, 1);
        assert!(warm.take(KEY, contract("/"), native).await.is_none());
        assert!(!running(pid));
    }
}

#[tokio::test]
async fn closing_a_conversation_the_cap_and_shutdown_end_the_process() {
    let warm = pool();
    let (first, first_pid) = process();
    let (second, second_pid) = process();
    warm.keep(("codex", "first"), first, 1);
    warm.keep(("codex", "second"), second, 1);
    warm.close_threads(&[]).await;
    assert!(running(second_pid));
    warm.close_threads(&["second".to_owned()]).await;
    assert!(!running(second_pid));
    let (third, third_pid) = process();
    warm.keep(KEY, third, 1);
    warm.close_all().await;
    assert!(!running(first_pid), "past the cap the oldest one is ended");
    assert!(!running(third_pid));
}

#[tokio::test]
async fn a_compaction_keeps_the_process_only_when_codex_compacted() {
    let done = |item: &str| {
        format!(
            r#"read a; echo '{{"id":2,"result":{{"config":null}}}}'; read b; echo '{{"id":3,"result":{{}}}}'
echo '{{"method":"turn/started","params":{{"threadId":"native","turn":{{"id":"t"}}}}}}'
echo '{{"method":"item/completed","params":{{"threadId":"native","turnId":"t","item":{{"type":"{item}"}}}}}}'
echo '{{"method":"turn/completed","params":{{"threadId":"native","turn":{{"id":"t","status":"completed"}}}}}}'
exec /bin/cat >/dev/null"#
        )
    };
    let data = tempfile::tempdir().unwrap();
    for (script, kept_after) in [
        (done("contextCompaction"), true),
        (done("agentMessage"), false),
        (
            r#"read a; echo '{"id":2,"result":{"config":1}}'; exec /bin/cat >/dev/null"#.to_owned(),
            false,
        ),
    ] {
        let warm = pool();
        let (mut kept, unused) = process();
        let argv = vec!["-c".to_owned(), script];
        let fake = spawn_process("/bin/sh", argv, &Entries::default(), "/").unwrap();
        let pid = i32::try_from(fake.pid.unwrap()).unwrap();
        end(std::mem::replace(&mut kept.process, fake)).await;
        assert!(!running(unused));
        warm.keep(KEY, kept, 1);
        let compacted =
            crate::codex::compact(&warm, KEY, data.path(), std::future::pending()).await;
        assert_eq!(compacted.is_ok(), kept_after, "{compacted:?}");
        assert_eq!(running(pid), kept_after);
        assert_eq!(!warm.held(KEY.1).is_empty(), kept_after);
        warm.close_all().await;
    }
}
