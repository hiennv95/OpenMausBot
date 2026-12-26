use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

use axum::Router;
use axum::extract::Request;
use axum::http::{Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use omb_backend::data::load::{FOLDER_ENTRIES_MAX, LoadScope, supported_folder_file};
use omb_backend::data::tools::DataService;
use omb_backend::harness_mcp::Capability;
use omb_backend::skills::manage::SkillCards;
use serde_json::{Value, json};

use super::gate::{Gate, Rule, Scope, gate};
use super::skill_tools::WorkspaceCards;
use super::skills::WorkspaceSkills;
use crate::desktop::Desktop;
use crate::workspace::{Workspace, bot_files, history, projection};

fn id_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn card_image(tail: &str) -> bool {
    let Some(card) = tail
        .strip_prefix("cards/c_")
        .and_then(|rest| rest.strip_suffix("/image"))
    else {
        return false;
    };
    !card.is_empty() && card.bytes().all(|byte| byte.is_ascii_digit())
}

/// Pinned Node's `requiredScope` and `companion/src/routes.ts`: a member and a paired phone reach only the sheet, a page
/// of a table or card, and a chart card's picture; running, changing and exporting stay an admin's.
fn rule(method: &Method, path: &str) -> (Scope, bool) {
    let client = path
        .strip_prefix("/api/bots/")
        .and_then(|rest| rest.split_once('/'))
        .filter(|(bot, _)| id_segment(bot))
        .and_then(|(_, tail)| tail.strip_prefix("data"))
        .is_some_and(|tail| match (method.as_str(), tail) {
            ("GET", "") | ("POST", "/page") => true,
            ("GET", tail) => tail.strip_prefix('/').is_some_and(card_image),
            _ => false,
        });
    (if client { Scope::Client } else { Scope::Admin }, client)
}

/// Pinned Node answers a path no route takes with its own JSON, where the Data routes' matcher answers an empty 404.
fn no_route(method: &Method, path: &str) -> Response {
    (
        StatusCode::NOT_FOUND,
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        json!({ "error": format!("no route: {method} {path}") }).to_string(),
    )
        .into_response()
}

async fn named_no_route(request: Request, next: Next) -> Response {
    let (method, path) = (request.method().clone(), request.uri().path().to_owned());
    let response = next.run(request).await;
    let empty = response.status() == StatusCode::NOT_FOUND
        && response.headers().get(header::CONTENT_TYPE).is_none();
    if empty {
        no_route(&method, &path)
    } else {
        response
    }
}

async fn trailing_slash(request: Request) -> Response {
    no_route(request.method(), request.uri().path())
}

/// The Data tab's routes behind the workspace's gate.
pub(crate) fn data_router(
    desktop: Arc<Desktop>,
    data: Arc<DataService>,
    skills: WorkspaceSkills,
) -> Router {
    let rule: Rule = rule;
    let workspace = skills.workspace.clone();
    omb_backend::data::routes::router_with_panel_scope(
        data,
        move |bot| {
            workspace
                .upgrade()
                .is_some_and(|workspace| workspace.has_bot(bot))
        },
        move |bot| skills.panel_scope(bot),
    )
    .route("/api/bots/{id}/data/", any(trailing_slash))
    .layer(axum::middleware::from_fn(named_no_route))
    .layer(axum::middleware::from_fn_with_state(
        Gate { desktop, rule },
        gate,
    ))
}

/// `dataExportRoots`: the person's Downloads when it exists, the bot's working folder and its workspace folder.
pub(crate) fn export_roots(skills: &WorkspaceSkills, bot: &str) -> Vec<PathBuf> {
    let downloads = std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Downloads"));
    let cwd = skills
        .raw_bot(bot)
        .and_then(|record| record["cwd"].as_str().map(PathBuf::from))
        .filter(|cwd| !cwd.as_os_str().is_empty());
    downloads
        .filter(|downloads| downloads.exists())
        .into_iter()
        .chain(cwd)
        .chain([skills.directory.join("workspaces").join(bot)])
        .collect()
}

impl WorkspaceSkills {
    fn panel_scope(&self, bot: &str) -> Option<LoadScope> {
        let workspace = self.workspace.upgrade()?;
        let attachments = self.directory.join("attachments");
        let state = workspace.state.lock().expect("workspace lock");
        let bots = state.snapshot["bots"].as_array()?;
        let thread = bots
            .iter()
            .find(|record| record["id"] == bot)
            .and_then(|record| record["mainThreadId"].as_str())
            .filter(|thread| projection::owns_thread(bots, bot, thread))
            .map(str::to_owned)?;
        let places = bot_files::places(
            &state.snapshot,
            &self.directory,
            &attachments,
            (bot, &thread),
            &[],
            None,
        );
        drop(state);
        data_file(&places, ".")
    }

    pub(crate) fn data_file(&self, turn: &Capability, source: &str) -> Option<LoadScope> {
        let workspace = self.workspace.upgrade()?;
        let bot = &turn.bot_id;
        let thread = &turn.thread_id;
        let attachments = self.directory.join("attachments");
        let rows = if Path::new(source).parent() == Some(attachments.as_path()) {
            history::open_reader(&self.directory)
                .ok()?
                .map(|db| omb_backend::cloud_send::rows::naming_attachments(&db, thread))
                .transpose()
                .ok()?
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let places = {
            let state = workspace.state.lock().ok()?;
            if !projection::owns_thread(state.snapshot["bots"].as_array()?, bot, thread) {
                return None;
            }
            bot_files::places(
                &state.snapshot,
                &self.directory,
                &attachments,
                (bot, thread),
                &rows,
                None,
            )
        };
        data_file(&places, source)
    }
}

fn data_file(places: &bot_files::source::Places, source: &str) -> Option<LoadScope> {
    if source.is_empty() || !id_segment(places.bot) || !id_segment(places.thread) {
        return None;
    }
    let cwd = places.roots.first()?.clone();
    if !cwd.is_absolute() {
        return None;
    }
    let (requested, glob) = source_folder(&cwd, source)?;
    let real = requested.canonicalize().ok()?;
    let data = places.data_dir.canonicalize().ok()?;
    let workspace = data.join("workspaces").join(places.bot);
    let task = data
        .join("task-workspaces")
        .join(places.bot)
        .join(places.thread);
    let attached = real.parent() == Some(data.join("attachments").as_path())
        && places
            .attached
            .iter()
            .any(|(path, _)| Path::new(path) == requested)
        && !requested.is_symlink();
    if !attached {
        let folder = cwd.canonicalize().ok()?;
        if !real.starts_with(&folder)
            || (cwd.starts_with(places.data_dir) && !folder.starts_with(&data))
            || (real.starts_with(&data)
                && !real.starts_with(&workspace)
                && !real.starts_with(&task))
        {
            return None;
        }
    }
    if history::message_file::in_secret_folder_path(&requested)
        || history::message_file::in_secret_folder_path(&real)
    {
        return None;
    }
    let roots = if real.is_file() && glob.is_none() {
        vec![real]
    } else if !attached
        && real.is_dir()
        && !requested
            .components()
            .any(|part| part == std::path::Component::ParentDir)
    {
        folder_files(&real, &data, glob.as_ref())?
    } else {
        return None;
    };
    Some(LoadScope { cwd, roots })
}

fn source_folder(cwd: &Path, source: &str) -> Option<(PathBuf, Option<GlobSet>)> {
    let path = cwd.join(source);
    if !source.contains(['*', '?', '[', ']']) || path.exists() {
        return Some((path, None));
    }
    let relative = Path::new(source);
    if source.encode_utf16().take(4_001).count() > 4_000
        || relative
            .components()
            .any(|part| part == std::path::Component::ParentDir)
    {
        return None;
    }
    let mut pattern = relative.components().peekable();
    let mut prefix = cwd.to_owned();
    while let Some(part) = pattern.next_if(|part| {
        !part
            .as_os_str()
            .to_string_lossy()
            .contains(['*', '?', '[', ']'])
    }) {
        prefix.push(part.as_os_str());
    }
    let suffix: PathBuf = pattern.map(|part| part.as_os_str()).collect();
    let glob = GlobBuilder::new(suffix.to_str()?)
        .literal_separator(true)
        .backslash_escape(false)
        .build()
        .ok()?;
    let glob = GlobSetBuilder::new().add(glob).build().ok()?;
    Some((prefix, Some(glob)))
}

fn folder_files(folder: &Path, data: &Path, glob: Option<&GlobSet>) -> Option<Vec<PathBuf>> {
    let mut dirs = vec![folder.to_owned()];
    let mut files = Vec::new();
    let mut seen = 0;
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).ok()? {
            seen += 1;
            if seen > FOLDER_ENTRIES_MAX {
                return None;
            }
            let entry = entry.ok()?;
            let path = entry.path();
            if history::message_file::in_secret_folder_path(&path)
                || (!folder.starts_with(data) && path.starts_with(data))
            {
                continue;
            }
            let kind = entry.file_type().ok()?;
            if kind.is_dir() {
                dirs.push(path);
            } else if kind.is_file()
                && match glob {
                    Some(glob) => path
                        .strip_prefix(folder)
                        .is_ok_and(|path| glob.is_match(path)),
                    None => supported_folder_file(&path),
                }
                && path.canonicalize().as_ref().ok() == Some(&path)
            {
                files.push(path);
            }
        }
    }
    files.sort();
    Some(files)
}

pub(crate) fn publish_sheet(workspace: &Weak<Workspace>, frame: Value) {
    let Some(workspace) = workspace.upgrade() else {
        return;
    };
    let mut state = workspace.state.lock().expect("workspace lock");
    if !state.snapshot["bots"]
        .as_array()
        .is_some_and(|bots| bots.iter().any(|bot| bot["id"] == frame["botId"]))
    {
        return;
    }
    workspace.publish_frame(&mut state, "data", frame);
}

/// `onShow`: the card a bot's `data_show` made goes into the conversation the turn runs in.
pub(crate) fn post_shown(skills: &WorkspaceSkills, turn: &Capability, card: &Value) {
    let Some(bot) = skills.raw_bot(&turn.bot_id) else {
        return;
    };
    let mut message = json!({
        "role": "bot",
        "kind": "activity",
        "tool": { "name": "data_show", "ok": true },
        "dataResult": {
            "botId": turn.bot_id,
            "cardId": card["id"],
            "title": card["title"],
            "kind": card["kind"],
            "sql": card["sql"],
        },
    });
    let cards = WorkspaceCards {
        workspace: skills.workspace.clone(),
        skills: skills.clone(),
    };
    if cards.in_room(&turn.thread_id) {
        message["from"] =
            json!({ "botId": turn.bot_id, "name": bot["name"], "color": bot["color"] });
    }
    for key in ["cardId", "title", "kind", "sql"] {
        if message["dataResult"][key].is_null()
            && let Some(result) = message["dataResult"].as_object_mut()
        {
            result.remove(key);
        }
    }
    let _ = cards.append(&turn.thread_id, message);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    #[test]
    fn data_panel_grants_files_from_the_main_conversation() {
        use omb_backend::data::engine::{BotDb, ReadRoot};

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let main = root.join("task-workspaces/bot/main");
        let selected = root.join("task-workspaces/bot/selected");
        let secret = main.join(".openmausbot-secrets");
        fs::create_dir_all(&secret).unwrap();
        fs::create_dir_all(&selected).unwrap();
        fs::write(main.join("panel-sales.csv"), "id\n11\n").unwrap();
        fs::write(selected.join("panel-sales.csv"), "id\n99\n").unwrap();
        fs::write(secret.join("private.csv"), "id\n42\n").unwrap();
        symlink(selected.join("panel-sales.csv"), main.join("alias.csv")).unwrap();
        let workspace = Arc::new(Workspace::from_fixture(crate::workspace::Fixture {
            epoch: "data-panel".into(),
            snapshot: json!({"bots": [{
                "id":"bot", "threadId":"selected", "mainThreadId":"main",
                "tasks":[{"threadId":"main","cwd":main}, {"threadId":"selected","cwd":selected}]
            }]})
            .as_object()
            .unwrap()
            .clone(),
        }));
        let skills = WorkspaceSkills {
            workspace: Arc::downgrade(&workspace),
            directory: root.clone(),
        };
        let scope = skills.panel_scope("bot").unwrap();
        let files: Vec<_> = scope.roots.iter().cloned().map(ReadRoot::File).collect();
        let db = BotDb::open(&root.join("db"), &[], &files)
            .unwrap()
            .second()
            .unwrap();
        assert_eq!(
            db.run(
                &format!(
                    "SELECT id FROM read_csv('{}')",
                    main.join("panel-sales.csv").display()
                ),
                1,
            )
            .unwrap()
            .rows,
            [vec![json!("11")]]
        );
        for file in [
            selected.join("panel-sales.csv"),
            secret.join("private.csv"),
            main.join("alias.csv"),
        ] {
            let sql = format!("SELECT id FROM read_csv('{}')", file.display());
            assert!(db.run(&sql, 1).is_err(), "{file:?}");
        }
        for folder in [&selected, &secret] {
            let sql = format!("SELECT file FROM glob('{}/*.csv')", folder.display());
            assert!(
                !db.run(&sql, 1).is_ok_and(|result| !result.rows.is_empty()),
                "{folder:?}"
            );
        }
        let query = "WITH sales AS (SELECT id FROM read_csv('panel-sales.csv')) SELECT id, 'panel-sales.csv' AS label FROM sales";
        let resolved = db.resolve_panel_sql(query, &scope).unwrap_or_else(|| {
            let ast = format!(
                "SELECT CAST(json_serialize_sql('{}') AS VARCHAR)",
                query.replace('\'', "''")
            );
            panic!(
                "Could not resolve fixture SQL: {:?}",
                db.run(&ast, 1).map(|result| result.rows)
            );
        });
        assert_eq!(
            db.run(&resolved, 1).unwrap().rows,
            [vec![json!("11"), json!("panel-sales.csv")]]
        );
        let outside = "SELECT * FROM read_csv('../selected/panel-sales.csv')";
        assert!(db.resolve_panel_sql(outside, &scope).is_none());
        let secret = "SELECT * FROM read_csv('.openmausbot-secrets/private.csv')";
        assert!(db.resolve_panel_sql(secret, &scope).is_none());
        assert!(skills.panel_scope("missing").is_none());
    }

    #[test]
    fn saved_data_sheet_is_published_only_for_an_existing_bot() {
        use crate::workspace::Fixture;
        use omb_backend::data::sheet::Sheet;

        let tmp = tempfile::tempdir().unwrap();
        let workspace = Arc::new(Workspace::from_fixture(Fixture {
            epoch: "data".into(),
            snapshot: json!({"bots": [
                {"id":"owner-only","threadId":"thread","visibility":"admins"},
                {"id":"shared","threadId":"shared-thread"}
            ]})
            .as_object()
            .unwrap()
            .clone(),
        }));
        for id in ["missing", "owner-only", "shared"] {
            let weak = Arc::downgrade(&workspace);
            let mut sheet = Sheet::load(&tmp.path().join(id), id)
                .with_broadcast(Some(Arc::new(move |frame| publish_sheet(&weak, frame))));
            sheet.record_source(json!({"name":"sales"})).unwrap();
        }

        let state = workspace.state.lock().unwrap();
        let frames: Vec<_> = state.replay.after(0).collect();
        assert_eq!(frames.len(), 2);
        for (frame, id) in frames.into_iter().zip(["owner-only", "shared"]) {
            let value: Value = serde_json::from_str(frame.json.as_deref().unwrap()).unwrap();
            assert_eq!(value["kind"], "data");
            assert_eq!(value["botId"], id);
            assert_eq!(value["sheet"]["sources"][0]["name"], "sales");
        }
    }

    #[tokio::test]
    async fn data_load_uses_only_files_in_the_calling_task_or_its_own_attachment() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let data = root.join("data");
        let attachments = data.join("attachments");
        let work = data.join("task-workspaces/bot/task");
        let secret = work.join(".openmausbot-secrets");
        fs::create_dir_all(&attachments).unwrap();
        fs::create_dir_all(&secret).unwrap();
        let sibling = data.join("task-workspaces/bot/sibling");
        fs::create_dir_all(&sibling).unwrap();
        fs::write(sibling.join("sales.csv"), "id\n2\n").unwrap();
        let own = attachments.join("own.csv");
        let other = attachments.join("other.csv");
        for path in [
            &own,
            &other,
            &work.join("sales.csv"),
            &secret.join("private.csv"),
        ] {
            fs::write(path, "id\n1\n").unwrap();
        }
        symlink(&other, work.join("link.csv")).unwrap();
        symlink(&sibling, work.join("linked-folder")).unwrap();
        fs::create_dir(work.join("nested")).unwrap();
        fs::write(work.join("nested/report.JSON"), "[{}]").unwrap();
        let snapshot = json!({"bots":[{"id":"bot","tasks":[{"threadId":"task","cwd":work}]}]});
        let rows = [json!({"attachments":[{"path":own}]})];
        let places = bot_files::places(
            snapshot.as_object().unwrap(),
            &data,
            &attachments,
            ("bot", "task"),
            &rows,
            None,
        );
        assert_eq!(
            data_file(&places, "sales.csv").unwrap().roots,
            [work.join("sales.csv")]
        );
        assert_eq!(
            data_file(&places, own.to_str().unwrap()).unwrap().roots,
            [own]
        );
        assert_eq!(
            data_file(&places, ".").unwrap().roots,
            [work.join("nested/report.JSON"), work.join("sales.csv")]
        );
        for path in [
            other.to_str().unwrap(),
            "link.csv",
            "../sibling/sales.csv",
            ".openmausbot-secrets/private.csv",
            "linked-folder",
            "../sibling/*.csv",
            ".openmausbot-secrets/*.csv",
            "linked-folder/*.csv",
        ] {
            assert!(data_file(&places, path).is_none(), "{path}");
        }
        let service = DataService::new(data.clone(), |_| None);
        let request = json!({"method":"tools/call", "params":{
            "name":"data_load", "arguments":{"source":".", "name":"reports"}
        }});
        let (result, _) = service
            .call_showing("bot", &request, Arc::new(|| true), data_file(&places, "."))
            .await
            .unwrap();
        let tables = result["structuredContent"]["tables"]
            .as_array()
            .unwrap_or_else(|| {
                panic!("folder load failed: {result}");
            });
        assert_eq!(tables.len(), 2);
        assert!(tables.iter().all(|table| table["rowCount"] == 1));
        assert!(tables.iter().any(|table| table["name"] == "reports_csv"));

        fs::write(work.join("nested/sales.csv"), "id\n3\n").unwrap();
        assert_eq!(
            data_file(&places, "[sS]ales.csv").unwrap().roots,
            [work.join("sales.csv")]
        );
        let pattern = work.join("**/*.csv");
        let source = pattern.to_str().unwrap();
        let scope = data_file(&places, source).unwrap();
        assert_eq!(
            scope.roots,
            [work.join("nested/sales.csv"), work.join("sales.csv")]
        );
        let request = json!({"method":"tools/call", "params":{
            "name":"data_load", "arguments":{"source":source, "name":"csv_files"}
        }});
        let (result, _) = service
            .call_showing("bot", &request, Arc::new(|| true), Some(scope))
            .await
            .unwrap();
        assert_eq!(
            result["structuredContent"]["tables"][0]["rowCount"], 2,
            "{result}"
        );
    }
}
