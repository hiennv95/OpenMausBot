//! The stores a move reads that this server does not run (skills, routines, calls, webhooks, app events, the vault, connections).
//! Each check says whether the files of such a store hold anything Node would list; where they do, a route refuses whole.

use super::kinds::{Kind, store_files};
use super::moves::read_file;
use rustix::fs::{AtFlags, statat};
use serde_json::Value;
use std::fs::File;
use std::io;

const VAULT_FILES: [&str; 2] = ["logins.json.enc", "member-secrets.json.enc"];
/// Where a managed connected-apps service is named to Node.
const BROKER_VARIABLES: [&str; 2] = ["OMB_COMPOSIO_BROKER_URL", "OMB_COMPOSIO_BROKER_TOKEN"];

fn exists(root: &File, path: &str) -> bool {
    statat(root, path, AtFlags::SYMLINK_NOFOLLOW).is_ok()
}

/// A store file that lists nothing: absent, or a record whose lists are all empty. A file that cannot be read as a record counts as holding something.
fn lists_nothing(root: &File, name: &str) -> io::Result<bool> {
    let Some(read) = read_file(root, name)? else {
        return Ok(true);
    };
    let Some(bytes) = read else {
        return Ok(false);
    };
    let Ok(Value::Object(record)) = crate::json_input::from_slice::<Value>(&bytes) else {
        return Ok(false);
    };
    Ok(record.values().all(|value| match value {
        Value::Array(list) => list.is_empty(),
        Value::Object(fields) => fields.is_empty(),
        _ => true,
    }))
}

/// Whether a routine, call, webhook or app event is kept, or a finished run of a routine.
pub fn automations_held(root: &File) -> io::Result<bool> {
    for kind in [Kind::Routine, Kind::Call, Kind::Webhook, Kind::AppEvent] {
        for name in store_files(kind) {
            if !lists_nothing(root, name)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Whether the vault keeps a login, 1Password's connection or a saved secret.
pub fn vault_held(root: &File) -> bool {
    VAULT_FILES.iter().any(|name| exists(root, name))
}

/// Whether the person's imported skills are kept, which this server does not list.
pub fn imported_held(root: &File) -> bool {
    ["imported-skills", "skill-state/imported-skills.json"]
        .iter()
        .any(|path| exists(root, path))
}

/// Whether a bot keeps skills where this server does not read them: only in its workspace, as an older server kept them.
pub fn legacy_skills_held(root: &File, bot: &str) -> bool {
    exists(root, &format!("workspaces/{bot}/skills"))
        && !exists(root, &format!("skill-state/{bot}/skills.json"))
}

/// Whether a skill is kept for the bot, in its own state, its workspace or the library every bot shares; and the
/// imported skills of the person.
pub fn skills_held(root: &File, bots: &[&str]) -> bool {
    [
        "skills-library",
        "imported-skills",
        "skill-state/imported-skills.json",
    ]
    .iter()
    .any(|path| exists(root, path))
        || bots.iter().any(|bot| {
            exists(root, &format!("skill-state/{bot}"))
                || exists(root, &format!("workspaces/{bot}/skills"))
        })
}

/// Whether a team keeps a shared context or memory: Team Cloud's. A list of departments alone, with no context, holds none.
pub fn teams_held(root: &File) -> io::Result<bool> {
    if exists(root, "team-memory.json") {
        return Ok(true);
    }
    let Some(read) = read_file(root, "section-contexts.json")? else {
        return Ok(false);
    };
    let Some(bytes) = read else {
        return Ok(true);
    };
    Ok(!matches!(
        crate::json_input::from_slice::<Value>(&bytes),
        Ok(Value::Object(file)) if file.get("contexts").and_then(Value::as_object).is_some_and(serde_json::Map::is_empty)
    ))
}

/// Whether Node would list a connection: a connector or key in the settings or the environment, a mailbox, or a managed
/// connected-apps service. Where one may be held, the route refuses; a setting or variable that holds a key is never read.
pub fn connections_held(root: &File) -> io::Result<bool> {
    if BROKER_VARIABLES
        .iter()
        .any(|name| std::env::var_os(name).is_some())
        || exists(root, "email.json.enc")
        || exists(root, "connected-apps-installation.json")
    {
        return Ok(true);
    }
    super::kinds::credentials_may_be_held(root)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder() -> (tempfile::TempDir, File) {
        let dir = tempfile::tempdir().unwrap();
        let root = File::open(dir.path()).unwrap();
        (dir, root)
    }

    #[test]
    fn an_automation_store_holds_something_when_a_list_of_it_is_not_empty() {
        let (dir, root) = folder();
        assert!(!automations_held(&root).unwrap());
        let write = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
        write("routines.json", r#"{"version":1,"routines":[],"runs":[]}"#);
        assert!(!automations_held(&root).unwrap());
        write(
            "routines.json",
            r#"{"version":1,"routines":[],"runs":[{}]}"#,
        );
        assert!(automations_held(&root).unwrap());
        write("routines.json", "not json");
        assert!(automations_held(&root).unwrap());
        write("routines.json", "[]");
        assert!(automations_held(&root).unwrap());
        std::fs::remove_file(dir.path().join("routines.json")).unwrap();
        write("calendar-calls.json", r#"{"calls":[1]}"#);
        assert!(automations_held(&root).unwrap());
    }

    #[test]
    fn skills_are_held_where_any_of_their_places_exists() {
        let (dir, root) = folder();
        assert!(!skills_held(&root, &["b1"]));
        std::fs::create_dir_all(dir.path().join("workspaces/b1/skills")).unwrap();
        assert!(skills_held(&root, &["b1"]) && !skills_held(&root, &["b2"]));
        std::fs::create_dir_all(dir.path().join("skills-library")).unwrap();
        assert!(skills_held(&root, &["b2"]));
    }

    #[test]
    fn a_team_holds_something_only_where_a_context_or_a_memory_is_kept() {
        let (dir, root) = folder();
        assert!(!teams_held(&root).unwrap());
        let write = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
        write(
            "section-contexts.json",
            r#"{"version":1,"sections":["Sales"],"contexts":{}}"#,
        );
        assert!(!teams_held(&root).unwrap());
        write(
            "section-contexts.json",
            r#"{"version":1,"contexts":{"Sales":{"text":"t","updatedAt":1}}}"#,
        );
        assert!(teams_held(&root).unwrap());
        write("section-contexts.json", "{}");
        assert!(teams_held(&root).unwrap());
        write("section-contexts.json", r#"{"contexts":{}}"#);
        assert!(!teams_held(&root).unwrap());
        write("team-memory.json", "{}");
        assert!(teams_held(&root).unwrap());
    }

    #[test]
    fn the_vault_is_held_where_a_file_of_it_exists() {
        let (dir, root) = folder();
        assert!(!vault_held(&root));
        std::fs::write(dir.path().join("member-secrets.json.enc"), "").unwrap();
        assert!(vault_held(&root));
    }
}
