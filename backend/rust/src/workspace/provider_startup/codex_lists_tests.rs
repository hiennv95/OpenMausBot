use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const NOW: f64 = 1_000_000.0;

fn store(data: &Path, expires: f64) -> String {
    let token = format!("fixture-{}", uuid::Uuid::new_v4().simple());
    let directory = data
        .join("providers/chatgpt-plan")
        .join(format!("{:x}", Sha256::digest("chatgpt")));
    std::fs::create_dir_all(&directory).unwrap();
    let record = json!({"clientId": "client", "subject": "someone", "hostId": "host", "tokens": {
        "access": token, "refresh": "r", "id": "i", "scopes": [DIRECT_SCOPE], "expiresAt": expires,
    }});
    std::fs::write(directory.join("credentials.json"), record.to_string()).unwrap();
    std::fs::write(
        directory.join("refused-models.json"),
        json!({"subject": "someone", "models": ["refused"]}).to_string(),
    )
    .unwrap();
    token
}

/// Answers one request on loopback and hands back what it asked.
async fn server(body: Value) -> (String, tokio::task::JoinHandle<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let asked = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut asked = Vec::new();
        let mut part = [0; 1024];
        while !asked.windows(4).any(|end| end == b"\r\n\r\n") {
            let read = stream.read(&mut part).await.unwrap();
            assert!(read > 0);
            asked.extend_from_slice(&part[..read]);
        }
        let body = body.to_string();
        let answer = format!(
            "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(answer.as_bytes()).await.unwrap();
        String::from_utf8(asked).unwrap()
    });
    (origin, asked)
}

#[tokio::test]
async fn a_plan_lists_the_models_the_account_is_offered() {
    let data = tempfile::tempdir().unwrap();
    let token = store(data.path(), NOW + 120_000.0);
    let row = |slug: &str, visibility: &str| json!({"slug": slug, "display_name": "Model", "visibility": visibility});
    let (origin, asked) = server(json!({"models": [
        row("one", "list"), row("hidden", "hide"), row("has space", "list"), row("refused", "list"),
        row("one", "list"), row("two", "list"), {"slug": "unnamed", "visibility": "list"},
    ]}))
    .await;
    let catalog = plan_models(data.path(), "chatgpt", &origin, NOW)
        .await
        .unwrap();
    let ids: Vec<_> = catalog
        .options()
        .iter()
        .map(|option| option["id"].clone())
        .collect();
    assert_eq!(ids, ["one", "two"]);
    let asked = asked.await.unwrap();
    assert!(asked.starts_with("GET /v1/models "));
    assert!(asked.contains(&format!("authorization: Bearer {token}\r\n")));
}

#[tokio::test]
async fn a_token_that_needs_renewing_is_not_sent() {
    let data = tempfile::tempdir().unwrap();
    store(data.path(), NOW + 30_000.0);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    assert!(
        plan_models(data.path(), "chatgpt", &origin, NOW)
            .await
            .is_none()
    );
    assert!(listener.accept().is_err(), "nothing connected");
}

#[test]
fn a_codex_home_that_adds_models_is_left_to_node() {
    let home = tempfile::tempdir().unwrap();
    assert_eq!(native_default(home.path()), Ok(NativeSelection::default()));
    std::fs::write(
        home.path().join("config.toml"),
        "[features]\nmodels = true\n",
    )
    .unwrap();
    assert_eq!(native_default(home.path()), Ok(NativeSelection::default()));
    for text in [
        "model_catalog_json = \"x\"",
        " model_provider=\"y\"",
        "[model_providers.z]",
        "[model_providers]",
        "model_providers = { z = {} }",
        "model_providers.z.base_url = 'http://localhost:8080'",
    ] {
        std::fs::write(home.path().join("config.toml"), text).unwrap();
        assert!(native_default(home.path()).is_err(), "{text}");
    }
    std::fs::remove_file(home.path().join("config.toml")).unwrap();
    std::fs::write(home.path().join("fast.config.toml"), "").unwrap();
    assert!(native_default(home.path()).is_err());
}

#[test]
fn only_a_listed_root_model_overrides_the_cli_default() {
    let home = tempfile::tempdir().unwrap();
    for (config, expected) in [
        ("model = \"extra\"\n[profile]\nmodel = 'missing'", "extra"),
        (" model = 'extra' ", "extra"),
        ("model_provider = 'openai'\nmodel = 'extra'", "extra"),
        ("model_provider = 'openai'", "first"),
        ("model = extra # preferred", "extra"),
        ("model = \"extra\" # preferred", "first"),
        ("model = 'unknown'", "first"),
        ("model_provider = 'openai'\nmodel = 'bad id'", "first"),
        ("[profile]\nmodel = 'extra'", "first"),
    ] {
        std::fs::write(home.path().join("config.toml"), config).unwrap();
        let catalog = startup_catalog::ModelCatalog::from_value(json!({
            "default": "first", "options": [
                {"id": "first", "label": "First"}, {"id": "extra", "label": "Extra"}
            ]
        }))
        .unwrap();
        let model = native_default(home.path()).unwrap();
        assert_eq!(model.apply(catalog).default, expected, "{config}");
    }
}

#[test]
fn an_unlisted_explicit_openai_model_is_a_refreshable_custom_row() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("config.toml"),
        "model = 'other'\nmodel_provider = 'openai'",
    )
    .unwrap();
    let selection = native_default(home.path()).unwrap();
    let catalog = startup_catalog::ModelCatalog::from_value(json!({
        "default": "first", "options": [{"id": "first", "label": "First"}]
    }))
    .unwrap();
    let catalog = selection.apply(catalog);
    assert_eq!(catalog.default, "openai::other");
    assert_eq!(catalog.options()[1]["label"], "other");
    assert!(codex_catalog::is_native_openai_row(&catalog.options()[1]));
    let fleet = provider_fleet(
        json!({"instances":{"native":{"driver":"codex","environment":{
            "HOME":home.path(),"CODEX_HOME":home.path()
        }}}})
        .to_string()
        .as_bytes(),
    )
    .unwrap();
    let entry = fleet.native_codex_instances().next().unwrap();
    let root = std::fs::File::open(home.path()).unwrap();
    startup_catalog::write_instance(&root, &entry.id, &catalog, 0.0, "test").unwrap();
    assert!(native_source(&root, entry).is_some());

    let other_provider = startup_catalog::ModelCatalog::from_value(json!({
        "default":"local::other",
        "options":[{"id":"local::other","label":"other","custom":true}]
    }))
    .unwrap();
    startup_catalog::write_instance(&root, &entry.id, &other_provider, 0.0, "test").unwrap();
    assert!(native_source(&root, entry).is_none());
}

#[test]
fn pending_native_list_is_discarded_on_login_or_config_change() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path();
    let config = json!({"instances":{"native":{"driver":"codex","environment":{"HOME":path,"CODEX_HOME":path}}}});
    let fleet = provider_fleet(config.to_string().as_bytes()).unwrap();
    let entry = fleet.native_codex_instances().next().unwrap();
    let root = std::fs::File::open(path).unwrap();
    let source = native_source(&root, entry).unwrap();
    assert!(source.still_current(path, entry));
    std::fs::write(path.join("auth.json"), "{}").unwrap();
    assert!(!source.still_current(path, entry));
    let source = native_source(&root, entry).unwrap();
    std::fs::write(path.join("config.toml"), "model = 'other'").unwrap();
    assert!(!source.still_current(path, entry));
    let source = native_source(&root, entry).unwrap();
    std::fs::remove_file(path.join("auth.json")).unwrap();
    assert!(!source.still_current(path, entry));
}

#[test]
fn pending_plan_list_is_discarded_on_token_replacement_or_sign_out() {
    let data = tempfile::tempdir().unwrap();
    let path = data.path();
    let fleet = provider_fleet(
        br#"{"instances":{"chatgpt":{"driver":"codex","config":{"authMode":"chatgpt-plan"}}}}"#,
    )
    .unwrap();
    let entry = &fleet.instances[0];
    store(path, NOW + 120_000.0);
    let source = Source::Plan(plan_identity(path, &entry.id).unwrap());
    assert!(source.still_current(path, entry));
    let credentials = plan_directory(path, &entry.id).join("credentials.json");
    std::fs::write(&credentials, "{}").unwrap();
    assert!(!source.still_current(path, entry));
    let source = Source::Plan(plan_identity(path, &entry.id).unwrap());
    std::fs::remove_file(credentials).unwrap();
    assert!(!source.still_current(path, entry));
}
