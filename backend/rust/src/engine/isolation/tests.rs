use super::broker::{Broker, CredentialGrant, Denied, EnvName, MemoryStore, Secret, ServiceName};
use super::layout::BotLayout;
use super::network::{Endpoint, Host, NetworkPolicy};
use super::policy::{BotId, BotPolicy, Fleet, PolicyError, PolicySpec, Protected, SharedFolder};
use super::{Engine, Launch, LaunchError, launch};
use std::fs::{self, Permissions};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

const CRM_TOKEN: &str = "fake-crm-token-7f3a2c";
const ERP_TOKEN: &str = "fake-erp-token-91bc4d";
const PARENT_SECRET: &str = "fake-parent-secret-5e0d1a";
const PARENT_VAR: &str = "OMB_ISOLATION_FAKE_PARENT_SECRET";
const READ: &str = "IFS= read -r line < \"$1\" && printf '%s' \"$line\"";

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    protected: Protected,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for path in [
        "user/.ssh",
        "user/.claude",
        "user/projects",
        "data",
        "projects/other/.git",
        "shared/docs",
    ] {
        fs::create_dir_all(root.join(path)).unwrap();
    }
    fs::write(root.join("user/.ssh/id_fake"), "fake-ssh-key\n").unwrap();
    fs::write(
        root.join("projects/other/.git/HEAD"),
        "ref: refs/heads/fake-secret\n",
    )
    .unwrap();
    fs::write(root.join("shared/docs/readme"), "shared-doc\n").unwrap();
    fs::write(root.join("outside"), "outside-secret\n").unwrap();
    let protected = Protected::new(&root.join("user"), &[root.join("data")]);
    Fixture {
        _dir: dir,
        root,
        protected,
    }
}

impl Fixture {
    fn spec(&self, id: &str) -> PolicySpec {
        let workspace = self.root.join("bots").join(id).join("ws");
        fs::create_dir_all(workspace.join(".git")).unwrap();
        fs::write(
            workspace.join(".env"),
            format!("TOKEN=fake-{id}-env-secret\n"),
        )
        .unwrap();
        fs::write(
            workspace.join(".git/HEAD"),
            format!("ref: refs/heads/{id}\n"),
        )
        .unwrap();
        PolicySpec {
            bot: id.to_owned(),
            workspace,
            state_root: self.root.join("bots").join(id).join("state"),
            shares: vec![],
            credentials: vec![],
            network: NetworkPolicy::none(),
            may_run: true,
        }
    }

    fn fleet(&self, specs: Vec<PolicySpec>) -> Result<Fleet, PolicyError> {
        Fleet::new(specs, &self.protected)
    }
}

fn crm() -> ServiceName {
    ServiceName::new("crm").unwrap()
}

fn erp() -> ServiceName {
    ServiceName::new("erp").unwrap()
}

fn grant(service: ServiceName, env: &str) -> CredentialGrant {
    CredentialGrant {
        service,
        env: EnvName::new(env).unwrap(),
    }
}

fn broker() -> Broker<MemoryStore> {
    let mut store = MemoryStore::default();
    store.insert(
        crm(),
        Some(Host::parse("crm.example.com").unwrap()),
        Secret::new(CRM_TOKEN),
    );
    store.insert(
        erp(),
        Some(Host::parse("erp.example.com").unwrap()),
        Secret::new(ERP_TOKEN),
    );
    Broker::new(store)
}

fn engine() -> Engine {
    Engine {
        program: "/bin/bash".into(),
        runtime: "/bin".into(),
    }
}

fn policy<'a>(fleet: &'a Fleet, id: &str) -> &'a BotPolicy {
    fleet.policy(&BotId::new(id).unwrap()).unwrap()
}

fn launched(fleet: &Fleet, id: &str) -> (Launch, BotLayout) {
    let policy = policy(fleet, id);
    let layout = BotLayout::prepare(policy).unwrap();
    (
        launch(policy, &layout, &broker(), &engine()).unwrap(),
        layout,
    )
}

fn run(launch: Launch, script: &str, paths: &[&Path]) -> Output {
    launch
        .into_command()
        .arg("-c")
        .arg(script)
        .arg("engine")
        .args(paths)
        .output()
        .unwrap()
}

fn assert_denied(output: &Output, what: &str) {
    assert!(!output.status.success(), "{what} was allowed");
    assert!(output.stdout.is_empty(), "{what} leaked");
}

fn two_bots(fixture: &Fixture) -> Fleet {
    let mut a = fixture.spec("a");
    a.credentials = vec![grant(crm(), "FAKE_CRM_TOKEN")];
    fixture.fleet(vec![a, fixture.spec("b")]).unwrap()
}

#[test]
fn the_bot_reads_and_writes_its_own_workspace_home_temp_config_and_session() {
    let fixture = fixture();
    let fleet = two_bots(&fixture);
    let (launch, _layout) = launched(&fleet, "a");
    let script = "for dir in \"$PWD\" \"$HOME\" \"$TMPDIR\" \"$XDG_CONFIG_HOME\" \"$XDG_STATE_HOME\"; do echo mine > \"$dir/f\" && IFS= read -r line < \"$dir/f\" && printf '%s ' \"$line\"; done";
    let output = run(launch, script, &[]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "mine mine mine mine mine "
    );
}

#[test]
fn another_bots_env_git_history_and_another_project_are_denied() {
    let fixture = fixture();
    let fleet = two_bots(&fixture);
    for other in [
        "bots/b/ws/.env",
        "bots/b/ws/.git/HEAD",
        "projects/other/.git/HEAD",
    ] {
        let (launch, _layout) = launched(&fleet, "a");
        assert_denied(&run(launch, READ, &[&fixture.root.join(other)]), other);
    }
}

#[test]
fn files_outside_the_workspace_are_denied_through_bash() {
    let fixture = fixture();
    let fleet = two_bots(&fixture);
    for outside in ["outside", "user/.ssh/id_fake"] {
        let (launch, _layout) = launched(&fleet, "a");
        let script = format!("/bin/bash -c '{READ}' engine \"$1\"; {READ}");
        assert_denied(
            &run(launch, &script, &[&fixture.root.join(outside)]),
            outside,
        );
    }
}

#[test]
fn a_symlink_out_of_the_workspace_is_denied() {
    let fixture = fixture();
    let fleet = two_bots(&fixture);
    let link = policy(&fleet, "a").workspace().join("escape");
    symlink(fixture.root.join("bots/b/ws/.env"), &link).unwrap();
    let (launch, _layout) = launched(&fleet, "a");
    assert_denied(&run(launch, READ, &[&link]), "symlink");
}

#[test]
fn a_subprocess_is_confined_like_the_engine() {
    let fixture = fixture();
    let fleet = two_bots(&fixture);
    let (launch, _layout) = launched(&fleet, "a");
    let script = format!("/bin/bash -c '{READ}' engine \"$1\"");
    assert_denied(
        &run(launch, &script, &[&fixture.root.join("bots/b/ws/.env")]),
        "subprocess",
    );
}

#[test]
fn another_bots_config_and_session_are_denied() {
    let fixture = fixture();
    let fleet = two_bots(&fixture);
    let other = BotLayout::prepare(policy(&fleet, "b")).unwrap();
    for dir in [other.config(), other.session(), other.home()] {
        fs::write(dir.join("state.json"), "{\"session\":\"fake-other\"}\n").unwrap();
        let (launch, _layout) = launched(&fleet, "a");
        assert_denied(
            &run(launch, READ, &[&dir.join("state.json")]),
            "other bot state",
        );
        let (launch, _layout) = launched(&fleet, "a");
        let written = run(launch, "echo planted > \"$1\"", &[&dir.join("planted")]);
        assert!(!written.status.success());
        assert!(!dir.join("planted").exists());
    }
}

#[test]
fn a_read_only_share_is_readable_but_not_writable() {
    let fixture = fixture();
    let mut a = fixture.spec("a");
    a.shares = vec![SharedFolder {
        path: fixture.root.join("shared/docs"),
        writable: false,
    }];
    let fleet = fixture.fleet(vec![a]).unwrap();
    let docs = fixture.root.join("shared/docs");
    let (launch, _layout) = launched(&fleet, "a");
    let read = run(launch, READ, &[&docs.join("readme")]);
    assert_eq!(String::from_utf8_lossy(&read.stdout), "shared-doc");
    let (launch, _layout) = launched(&fleet, "a");
    assert!(
        !run(launch, "echo x > \"$1\"", &[&docs.join("new")])
            .status
            .success()
    );
    assert!(!docs.join("new").exists());
}

/// Runs only as the child of `the_inherited_environment_holds_no_secret_beyond_the_grant`, which sets the fake
/// parent secret in this process's environment.
#[test]
fn parent_environment_child() {
    if std::env::var_os(PARENT_VAR).is_none() {
        return;
    }
    let fixture = fixture();
    let fleet = two_bots(&fixture);
    let (launch, _layout) = launched(&fleet, "a");
    let script = format!(
        "printf '%s|%s|%s' \"${{{PARENT_VAR}-unset}}\" \"${{FAKE_ERP_TOKEN-unset}}\" \"${{FAKE_CRM_TOKEN-unset}}\""
    );
    let output = run(launch, &script, &[]);
    println!("child-env:{}", String::from_utf8_lossy(&output.stdout));
}

#[test]
fn the_inherited_environment_holds_no_secret_beyond_the_grant() {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "engine::isolation::tests::parent_environment_child",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(PARENT_VAR, PARENT_SECRET)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{output:?}");
    assert!(
        stdout.contains(&format!("child-env:unset|unset|{CRM_TOKEN}")),
        "{stdout}"
    );
    assert!(!stdout.contains(PARENT_SECRET));
    assert!(!stdout.contains(ERP_TOKEN));
}

#[test]
fn crm_without_the_grant_is_denied() {
    let fixture = fixture();
    let fleet = two_bots(&fixture);
    let b = policy(&fleet, "b");
    let broker = broker();
    assert_eq!(
        broker.issue(b, &crm()).unwrap_err(),
        Denied::NotGranted {
            bot: b.id().clone(),
            service: crm()
        }
    );
    assert!(matches!(
        broker.issue_for_host(b, "crm.example.com"),
        Err(Denied::NotGranted { .. })
    ));
    assert!(matches!(
        broker.issue_for_host(b, "CRM.example.com."),
        Err(Denied::NotGranted { .. })
    ));
    assert!(matches!(
        broker.issue_for_host(b, "unknown.example.com"),
        Err(Denied::UnknownHost { .. })
    ));
    let a = policy(&fleet, "a");
    assert_eq!(
        broker.issue(a, &crm()).unwrap().secret().expose(),
        CRM_TOKEN
    );
    assert!(matches!(
        broker.issue(a, &erp()),
        Err(Denied::NotGranted { .. })
    ));
    assert_eq!(broker.issue_all(b).unwrap().len(), 0);
    let (launch, _layout) = launched(&fleet, "b");
    let output = run(launch, "printf '%s' \"${FAKE_CRM_TOKEN-unset}\"", &[]);
    assert_eq!(String::from_utf8_lossy(&output.stdout), "unset");
}

#[test]
fn a_business_endpoint_without_its_grant_is_refused() {
    let fixture = fixture();
    let mut b = fixture.spec("b");
    b.network = NetworkPolicy::new(
        vec![Endpoint::business(crm(), "crm.example.com", 443).unwrap()],
        vec![],
    )
    .unwrap();
    assert_eq!(
        fixture.fleet(vec![b]).unwrap_err(),
        PolicyError::EndpointWithoutGrant("crm".into())
    );
}

#[test]
fn a_listed_endpoint_is_still_unreachable_under_the_sandbox() {
    let fixture = fixture();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut a = fixture.spec("a");
    a.network = NetworkPolicy::new(
        vec![
            Endpoint::model_provider("127.0.0.1", port)
                .unwrap()
                .internal(),
        ],
        vec![],
    )
    .unwrap();
    let fleet = fixture.fleet(vec![a]).unwrap();
    let (launch, _layout) = launched(&fleet, "a");
    let output = run(launch, &format!("exec 3<>/dev/tcp/127.0.0.1/{port}"), &[]);
    assert!(!output.status.success());
    listener.set_nonblocking(true).unwrap();
    assert!(listener.accept().is_err());
}

#[test]
fn a_bot_not_permitted_to_run_gets_no_command_and_no_credentials() {
    let fixture = fixture();
    let mut a = fixture.spec("a");
    a.credentials = vec![grant(crm(), "FAKE_CRM_TOKEN")];
    a.may_run = false;
    let fleet = fixture.fleet(vec![a]).unwrap();
    let policy = policy(&fleet, "a");
    let layout = BotLayout::prepare(policy).unwrap();
    assert!(matches!(
        launch(policy, &layout, &broker(), &engine()),
        Err(LaunchError::NotPermitted(_))
    ));
    assert!(matches!(
        broker().issue(policy, &crm()),
        Err(Denied::NotRunnable { .. })
    ));
}

#[test]
fn a_sandbox_that_cannot_be_set_up_runs_nothing() {
    let fixture = fixture();
    let fleet = two_bots(&fixture);
    let a = policy(&fleet, "a");
    let b = policy(&fleet, "b");
    let layout = BotLayout::prepare(a).unwrap();
    let other_layout = BotLayout::prepare(b).unwrap();
    assert!(matches!(
        launch(a, &other_layout, &broker(), &engine()),
        Err(LaunchError::LayoutOfAnotherBot { .. })
    ));
    fs::remove_dir(layout.temp()).unwrap();
    assert!(matches!(
        launch(a, &layout, &broker(), &engine()),
        Err(LaunchError::Layout(_))
    ));
    fs::create_dir(layout.temp()).unwrap();
    fs::set_permissions(layout.temp(), Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(
        launch(a, &layout, &broker(), &engine()),
        Err(LaunchError::Layout(_))
    ));
    fs::set_permissions(layout.temp(), Permissions::from_mode(0o700)).unwrap();
    fs::rename(a.workspace(), fixture.root.join("moved")).unwrap();
    symlink(fixture.root.join("bots/b/ws"), a.workspace()).unwrap();
    assert!(matches!(
        launch(a, &layout, &broker(), &engine()),
        Err(LaunchError::Policy(_))
    ));
    fs::remove_file(a.workspace()).unwrap();
    fs::rename(fixture.root.join("moved"), a.workspace()).unwrap();
    let missing_engine = Engine {
        program: fixture.root.join("no-engine"),
        runtime: "/bin".into(),
    };
    assert!(matches!(
        launch(a, &layout, &broker(), &missing_engine),
        Err(LaunchError::Sandbox(_))
    ));
    let mut empty = MemoryStore::default();
    empty.insert(erp(), None, Secret::new(ERP_TOKEN));
    assert!(matches!(
        launch(a, &layout, &Broker::new(empty), &engine()),
        Err(LaunchError::Credentials(Denied::Missing { .. }))
    ));
}

#[test]
fn invalid_policies_are_refused() {
    let fixture = fixture();
    let refuse = |spec: PolicySpec| assert!(fixture.fleet(vec![spec]).is_err());
    for bad in ["", "-a", "a/b", "..", "a b", "é"] {
        let mut spec = fixture.spec("valid");
        spec.bot = bad.into();
        refuse(spec);
    }
    let mut relative = fixture.spec("a");
    relative.workspace = "bots/a/ws".into();
    refuse(relative);
    let mut dotted = fixture.spec("a");
    dotted.workspace = fixture.root.join("bots/a/ws/../ws");
    refuse(dotted);
    let link = fixture.root.join("linked-ws");
    symlink(fixture.root.join("bots/a/ws"), &link).unwrap();
    let mut linked = fixture.spec("a");
    linked.workspace = link.clone();
    refuse(linked);
    let mut through_link = fixture.spec("a");
    through_link.state_root = link.join("state");
    refuse(through_link);
    let mut missing = fixture.spec("a");
    missing.workspace = fixture.root.join("missing");
    refuse(missing);
    let mut state_in_workspace = fixture.spec("a");
    state_in_workspace.state_root = fixture.root.join("bots/a/ws/state");
    refuse(state_in_workspace);
    let mut twice = fixture.spec("a");
    twice.credentials = vec![
        grant(crm(), "FAKE_CRM_TOKEN"),
        grant(crm(), "FAKE_CRM_TOKEN_2"),
    ];
    refuse(twice);
    assert!(
        fixture
            .fleet(vec![fixture.spec("a"), fixture.spec("a")])
            .is_err()
    );
    for reserved in [
        "HOME",
        "PATH",
        "TMPDIR",
        "DYLD_INSERT_LIBRARIES",
        "LD_PRELOAD",
        "XDG_CONFIG_HOME",
        "lower",
    ] {
        assert!(EnvName::new(reserved).is_err(), "{reserved}");
    }
}

#[test]
fn protected_paths_are_never_given_to_a_bot() {
    let fixture = fixture();
    let user = fixture.root.join("user");
    for (workspace, state_root) in [
        (user.join(".ssh"), None),
        (user.join(".claude"), None),
        (user.clone(), None),
        (fixture.root.clone(), None),
        (fixture.root.join("data"), None),
        (
            fixture.root.join("bots/a/ws"),
            Some(user.join(".claude/bot")),
        ),
    ] {
        let mut spec = fixture.spec("a");
        spec.workspace = workspace.clone();
        if let Some(state_root) = state_root {
            spec.state_root = state_root;
        }
        assert!(
            matches!(
                fixture.fleet(vec![spec]),
                Err(PolicyError::Protected(_) | PolicyError::OverlappingOwnPaths(_))
            ),
            "{}",
            workspace.display()
        );
    }
    let mut share = fixture.spec("a");
    share.shares = vec![SharedFolder {
        path: user.clone(),
        writable: false,
    }];
    assert!(fixture.fleet(vec![share]).is_err());
    let mut inside_home = fixture.spec("a");
    inside_home.workspace = user.join("projects");
    assert!(fixture.fleet(vec![inside_home]).is_ok());
}

#[test]
fn two_bots_with_different_rights_never_share_a_path() {
    let fixture = fixture();
    let a = fixture.spec("a");
    let mut b = fixture.spec("b");
    b.workspace = a.workspace.clone();
    b.credentials = vec![grant(crm(), "FAKE_CRM_TOKEN")];
    assert!(matches!(
        fixture.fleet(vec![a.clone(), b.clone()]),
        Err(PolicyError::SharedPath { .. })
    ));

    let mut nested = fixture.spec("b");
    nested.workspace = a.workspace.join(".git");
    nested.credentials = vec![grant(crm(), "FAKE_CRM_TOKEN")];
    assert!(matches!(
        fixture.fleet(vec![a.clone(), nested]),
        Err(PolicyError::SharedPath { .. })
    ));

    let mut same_rights = fixture.spec("b");
    same_rights.workspace = a.workspace.clone();
    assert!(fixture.fleet(vec![a.clone(), same_rights]).is_ok());

    let mut state_in_other = fixture.spec("b");
    state_in_other.workspace = a.workspace.clone();
    state_in_other.state_root = a.state_root.clone();
    assert!(matches!(
        fixture.fleet(vec![a.clone(), state_in_other]),
        Err(PolicyError::SharedPath { .. })
    ));

    let mut reads_a = fixture.spec("b");
    reads_a.shares = vec![SharedFolder {
        path: a.workspace.clone(),
        writable: false,
    }];
    assert!(matches!(
        fixture.fleet(vec![a.clone(), reads_a]),
        Err(PolicyError::SharedPath { .. })
    ));

    let docs = SharedFolder {
        path: fixture.root.join("shared/docs"),
        writable: false,
    };
    let mut reader_a = fixture.spec("a");
    reader_a.shares = vec![docs.clone()];
    let mut reader_b = fixture.spec("b");
    reader_b.credentials = vec![grant(crm(), "FAKE_CRM_TOKEN")];
    reader_b.shares = vec![docs.clone()];
    assert!(
        fixture
            .fleet(vec![reader_a.clone(), reader_b.clone()])
            .is_ok()
    );
    reader_b.shares = vec![SharedFolder {
        writable: true,
        ..docs
    }];
    assert!(matches!(
        fixture.fleet(vec![reader_a, reader_b]),
        Err(PolicyError::SharedPath { .. })
    ));
}

#[test]
fn a_layout_never_changes_the_mode_of_what_a_planted_link_points_at() {
    let fixture = fixture();
    let fleet = two_bots(&fixture);
    let a = policy(&fleet, "a");
    let target = fixture.root.join("user/projects");
    fs::set_permissions(&target, Permissions::from_mode(0o755)).unwrap();
    fs::create_dir_all(a.state_root()).unwrap();
    for name in ["home", "tmp", "config", "session"] {
        symlink(&target, a.state_root().join(name)).unwrap();
        assert!(BotLayout::prepare(a).is_err(), "{name}");
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o7777,
            0o755,
            "{name}"
        );
        fs::remove_file(a.state_root().join(name)).unwrap();
    }
    let b = policy(&fleet, "b");
    fs::create_dir_all(b.state_root().parent().unwrap()).unwrap();
    symlink(&target, b.state_root()).unwrap();
    assert!(BotLayout::prepare(b).is_err());
    assert_eq!(
        fs::metadata(&target).unwrap().permissions().mode() & 0o7777,
        0o755
    );
    assert!(!target.join("home").exists());
}

#[test]
fn layout_directories_are_private_and_refuse_symlinks() {
    let fixture = fixture();
    let fleet = two_bots(&fixture);
    let a = policy(&fleet, "a");
    let layout = BotLayout::prepare(a).unwrap();
    for dir in [
        layout.root(),
        layout.home(),
        layout.temp(),
        layout.config(),
        layout.session(),
    ] {
        assert_eq!(
            fs::symlink_metadata(dir).unwrap().permissions().mode() & 0o7777,
            0o700,
            "{}",
            dir.display()
        );
    }
    let user = fixture.root.join("user");
    for dir in [layout.home(), layout.config(), layout.session()] {
        assert!(!dir.starts_with(&user) && !user.starts_with(dir));
    }
    fs::set_permissions(layout.config(), Permissions::from_mode(0o755)).unwrap();
    assert!(layout.verify().is_err());
    assert!(BotLayout::prepare(a).is_ok());

    let b = policy(&fleet, "b");
    fs::create_dir_all(b.state_root()).unwrap();
    symlink(
        fixture.root.join("user/.claude"),
        b.state_root().join("home"),
    )
    .unwrap();
    assert!(BotLayout::prepare(b).is_err());
    fs::remove_file(b.state_root().join("home")).unwrap();
    fs::write(b.state_root().join("home"), "not a dir").unwrap();
    assert!(BotLayout::prepare(b).is_err());
}

#[test]
fn a_credential_file_is_0600_and_never_follows_a_symlink() {
    let fixture = fixture();
    let fleet = two_bots(&fixture);
    let a = policy(&fleet, "a");
    let layout = BotLayout::prepare(a).unwrap();
    let issued = broker().issue(a, &crm()).unwrap();
    let decoy = fixture.root.join("decoy");
    fs::write(&decoy, "decoy\n").unwrap();
    symlink(&decoy, layout.config().join("token")).unwrap();
    let path = issued.write_file(&layout, "token").unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), CRM_TOKEN);
    assert_eq!(
        fs::symlink_metadata(&path).unwrap().permissions().mode() & 0o7777,
        0o600
    );
    assert_eq!(fs::read_to_string(&decoy).unwrap(), "decoy\n");
    for bad in ["", ".hidden", "../escape", "a/b"] {
        assert!(issued.write_file(&layout, bad).is_err(), "{bad:?}");
    }
    let other = BotLayout::prepare(policy(&fleet, "b")).unwrap();
    assert!(issued.write_file(&other, "token").is_err());
    assert!(!other.config().join("token").exists());

    let (launch, _layout) = launched(&fleet, "b");
    assert_denied(
        &run(launch, READ, &[&path]),
        "another bot's credential file",
    );
}

#[test]
fn secrets_never_appear_in_debug_or_errors() {
    let fixture = fixture();
    let fleet = two_bots(&fixture);
    let a = policy(&fleet, "a");
    let b = policy(&fleet, "b");
    let broker = broker();
    let issued = broker.issue(a, &crm()).unwrap();
    let denied = broker.issue(b, &crm()).unwrap_err();
    let layout = BotLayout::prepare(a).unwrap();
    let ready = launch(a, &layout, &broker, &engine()).unwrap();
    let refused = LaunchError::Credentials(denied.clone());
    let mut store = MemoryStore::default();
    store.insert(crm(), None, Secret::new(CRM_TOKEN));
    let rendered = [
        format!("{fleet:?}"),
        format!("{a:?}"),
        format!("{broker:?}"),
        format!("{store:?}"),
        format!("{issued:?}"),
        format!("{:?}", issued.secret()),
        format!("{denied:?}"),
        format!("{denied}"),
        format!("{ready:?}"),
        format!("{refused:?}"),
        format!("{refused}"),
    ];
    for text in rendered {
        assert!(!text.contains(CRM_TOKEN), "{text}");
        assert!(!text.contains(ERP_TOKEN), "{text}");
    }
}

#[test]
fn many_bots_at_once_leak_nothing_across_bots() {
    const BOTS: usize = 34;
    let fixture = fixture();
    let mut store = MemoryStore::default();
    let mut specs = Vec::new();
    for index in 0..BOTS {
        let id = format!("bot{index:02}");
        let service = ServiceName::new(&format!("svc{index:02}")).unwrap();
        store.insert(
            service.clone(),
            None,
            Secret::new(format!("fake-token-{index:02}")),
        );
        let mut spec = fixture.spec(&id);
        spec.credentials = vec![grant(service, "FAKE_SERVICE_TOKEN")];
        specs.push(spec);
    }
    let fleet = fixture.fleet(specs).unwrap();
    let broker = Broker::new(store);
    let mut layouts = Vec::new();
    for policy in fleet.policies() {
        layouts.push(BotLayout::prepare(policy).unwrap());
    }
    for layout in &layouts {
        fs::write(
            layout.session().join("session.json"),
            format!("fake-session-{}", layout.bot()),
        )
        .unwrap();
    }
    let script = format!(
        "echo mine > \"$PWD/mine\" || exit 9; {READ} 2>/dev/null && exit 3; IFS= read -r line < \"$2\" 2>/dev/null && exit 4; printf '%s' \"$FAKE_SERVICE_TOKEN\""
    );
    let children: Vec<_> = fleet
        .policies()
        .iter()
        .enumerate()
        .map(|(index, policy)| {
            let next = &fleet.policies()[(index + 1) % BOTS];
            let next_layout = &layouts[(index + 1) % BOTS];
            launch(policy, &layouts[index], &broker, &engine())
                .unwrap()
                .into_command()
                .arg("-c")
                .arg(&script)
                .arg("engine")
                .arg(next.workspace().join(".env"))
                .arg(next_layout.session().join("session.json"))
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    for (index, child) in children.into_iter().enumerate() {
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "bot {index}: {output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            format!("fake-token-{index:02}")
        );
        assert!(fleet.policies()[index].workspace().join("mine").exists());
    }
}
