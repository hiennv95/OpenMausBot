//! A Codex home of OpenMausBot's own, with the person's Codex home linked into it, so a turn on their sign-in keeps its chats out
//! of their Codex and ChatGPT history. Pinned Node: `server/drivers/codex-shared-home.ts`.
//!
//! `auth.json` is never copied, hard-linked, opened or read here: it is linked (a symbolic link) and looked at with `stat`.
//! Writes: directories under the person's home (`worktrees`, `skills`, `plugins`, `cache`, `logs`, `mcp-oauth-locks`), and, in
//! OpenMausBot's home, directories and symbolic links, a removed stale link, and a removed home-made empty folder.
use crate::engine::claude_invocation::Entries;
use regex::Regex;
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    ffi::OsString,
    fs, io,
    os::unix::fs::{DirBuilderExt, symlink},
    path::{Component, Path, PathBuf},
    sync::{LazyLock, Mutex},
};

const SHARED_FOLDERS: [&str; 6] = [
    "worktrees",
    "skills",
    "plugins",
    "cache",
    "logs",
    "mcp-oauth-locks",
];
const PRIVATE: [&str; 3] = ["auth.json", "auth.lock", "models_cache.json"];
/// Where Codex keeps its chats and the list the apps show (codex-cli 0.167.2): never linked, so each home has its own.
const CHATS: [&str; 9] = [
    "sessions",
    "archived_sessions",
    "sqlite",
    "shell_snapshots",
    "thread-writer-locks",
    "history.jsonl",
    "session_index.jsonl",
    "session_index.jsonl.lock",
    ".sqlite-maintenance.lock",
];
/// The person's own instructions, which Codex adds to every turn (codex-cli 0.169.0).
const USER_INSTRUCTIONS: [&str; 2] = ["AGENTS.md", "AGENTS.override.md"];
const LOCAL: [&str; 4] = ["log", "memories", "tmp", ".DS_Store"];
const RUNTIME_LOCKS: [&str; 1] = ["mcp-oauth-locks"];
/// What Codex writes into a folder by itself and rebuilds.
const REBUILT: [&str; 2] = [".system", ".DS_Store"];
/// System-wide Codex settings an administrator can use to choose where logins are kept (codex-cli 0.167.2).
pub const MANAGED_CONFIGS: [&str; 2] = [
    "/etc/codex/managed_config.toml",
    "/etc/codex/requirements.toml",
];

static SQLITE_JOURNAL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"-(?:wal|shm|journal)$").expect("pattern"));
static SECTION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^\s*\[").expect("pattern"));
static KEYRING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?m)^\s*cli_auth_credentials_store\s*=\s*["'](?:keyring|auto)["']"#)
        .expect("pattern")
});

/// Whose login a home of OpenMausBot's uses.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Login {
    Own,
    Person,
}

/// Where a turn's chats stay.
#[derive(PartialEq, Eq, Debug)]
pub enum Placement {
    Isolated,
    Person,
    Unlinked,
}

static NOTED: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Mutex::default);

fn note(path: &Path, message: &str) {
    let first = NOTED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(path.to_owned());
    if first {
        eprintln!("codex: {message}");
    }
}

/// `path.resolve` for a path that is already absolute: `.` and `..` and repeated separators go, links stay.
pub fn resolve(path: &Path) -> PathBuf {
    let mut out = PathBuf::from("/");
    for part in path.components() {
        match part {
            Component::Normal(name) => out.push(name),
            Component::ParentDir => {
                out.pop();
            }
            _ => {}
        }
    }
    out
}

fn inside(parent: &Path, child: &Path) -> bool {
    child.starts_with(parent)
}

/// The person's Codex home: `CODEX_HOME` when absolute, else `<home>/.codex`; none when that is not an absolute path.
pub fn codex_home(env: &Entries<String>, fallback_home: &Path) -> Option<PathBuf> {
    if let Some(home) = env.get("CODEX_HOME").filter(|home| !home.is_empty()) {
        return Path::new(home)
            .is_absolute()
            .then(|| resolve(Path::new(home)));
    }
    let home = env
        .get("HOME")
        .filter(|home| !home.is_empty())
        .or_else(|| env.get("USERPROFILE").filter(|home| !home.is_empty()))
        .map_or_else(|| fallback_home.to_owned(), PathBuf::from);
    home.is_absolute().then(|| resolve(&home).join(".codex"))
}

fn is_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

fn is_link(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}

fn names(dir: &Path) -> io::Result<Vec<OsString>> {
    fs::read_dir(dir)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect()
}

fn make_dir(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}

/// A real entry the home made itself that holds nothing of its own, or only locks no one holds any more.
fn gives_way(path: &Path, name: &str) -> io::Result<bool> {
    if !fs::symlink_metadata(path)?.is_dir() {
        return Ok(RUNTIME_LOCKS.contains(&name));
    }
    let entries = names(path)?;
    let entries = entries.iter().map(|entry| entry.to_string_lossy());
    Ok(if RUNTIME_LOCKS.contains(&name) {
        !entries
            .into_iter()
            .any(|entry| entry.ends_with(".lock") && entry != ".coordination.lock")
    } else {
        entries.into_iter().all(|entry| REBUILT.contains(&&*entry))
    })
}

/// Links one entry; false when the home keeps a real one of its own.
fn link_entry(target: &Path, link: &Path, name: &str) -> io::Result<bool> {
    match fs::symlink_metadata(link) {
        Ok(meta) if meta.file_type().is_symlink() => {
            if let (Ok(a), Ok(b)) = (fs::canonicalize(link), fs::canonicalize(target))
                && a == b
            {
                return Ok(true);
            }
            fs::remove_file(link)?;
        }
        Ok(_) => {
            if !gives_way(link, name)? {
                return Ok(false);
            }
            if is_dir(link) {
                fs::remove_dir_all(link)?;
            } else {
                fs::remove_file(link)?;
            }
        }
        Err(_) => {}
    }
    fs::metadata(target)?;
    match symlink(target, link) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => Err(error),
        _ => Ok(true),
    }
}

fn apart(name: &str, login: Login) -> bool {
    CHATS.contains(&name)
        || name.ends_with(".sqlite")
        || (login == Login::Own && PRIVATE.contains(&name))
        || USER_INSTRUCTIONS.contains(&name)
}

/// Makes OpenMausBot's Codex home and links the person's own Codex home into it. Linking never fails the turn: an entry that
/// cannot be linked stays as the home had it. True when the home has the login it should: its own, or the person's (none when
/// they have none).
pub fn link_shared(shared: &Path, home: &Path, login: Login) -> io::Result<bool> {
    make_dir(home)?;
    if !home.is_absolute() {
        return Ok(false);
    }
    let own = resolve(home);
    // A link from before chats were kept apart goes, even when sharing fails below; the person's own files behind it stay.
    for name in names(&own)? {
        let name = name.to_string_lossy();
        if apart(&name, login) && is_link(&own.join(&*name)) {
            let _ = fs::remove_file(own.join(&*name));
        }
    }
    if !shared.is_absolute() {
        return Ok(false);
    }
    let shared = resolve(shared);
    if inside(&shared, &own) || inside(&own, &shared) {
        return Ok(false);
    }
    let listed = (|| {
        for name in SHARED_FOLDERS {
            make_dir(&shared.join(name))?;
        }
        names(&shared)
    })();
    let listed = match listed {
        Ok(listed) => listed,
        Err(error) => {
            note(
                &shared,
                &format!("could not share your Codex home with MausBot's: {error}"),
            );
            return Ok(false);
        }
    };
    let mut seen = HashSet::new();
    let mut kept = Vec::new();
    let all = SHARED_FOLDERS.iter().map(|name| (*name).to_owned()).chain(
        listed
            .iter()
            .map(|name| name.to_string_lossy().into_owned()),
    );
    for name in all {
        if !seen.insert(name.clone())
            || apart(&name, login)
            || LOCAL.contains(&name.as_str())
            || SQLITE_JOURNAL.is_match(&name)
        {
            continue;
        }
        match link_entry(&shared.join(&name), &own.join(&name), &name) {
            Ok(true) => {}
            Ok(false) => kept.push(name),
            Err(error) => note(
                &own.join(&name),
                &format!("could not link {name:?} of your Codex home into MausBot's: {error}"),
            ),
        }
    }
    if !kept.is_empty() {
        note(
            &own,
            &format!(
                "MausBot's Codex home keeps its own {} from earlier turns; the rest of your Codex home is shared",
                kept.join(", ")
            ),
        );
    }
    Ok(login == Login::Own || person_login(&shared, &own))
}

/// The home reads the person's login file itself, or, like the person's home, has none.
fn person_login(shared: &Path, own: &Path) -> bool {
    let real = |home: &Path| fs::canonicalize(home.join("auth.json")).ok();
    match real(shared) {
        Some(person) => real(own) == Some(person),
        None => fs::symlink_metadata(own.join("auth.json"))
            .map_or(true, |meta| meta.file_type().is_symlink()),
    }
}

/// `cli_auth_credentials_store = "keyring"` or `"auto"`: Codex may keep the login in the system keyring under a name made from
/// the home's path, which another home cannot reach. Any system-wide setting about the login store counts too.
fn keyring_login(home: &Path, managed_configs: &[&Path]) -> bool {
    let read = |path: &Path| {
        fs::read(path)
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .unwrap_or_default()
    };
    if managed_configs
        .iter()
        .any(|path| read(path).contains("credentials_store"))
    {
        return true;
    }
    let config = read(&home.join("config.toml"));
    let top = SECTION
        .find(&config)
        .map_or(&*config, |found| &config[..found.start()]);
    KEYRING.is_match(top)
}

/// A turn on the person's own Codex sign-in runs in OpenMausBot's Codex home for this instance, so its chats stay out of their
/// Codex and ChatGPT apps. It keeps their home when that is OpenMausBot's already (a Team Cloud's engine homes, anything in the
/// data folder), when their home has no login file or their login may be in the keyring, or when their login cannot be linked
/// or OpenMausBot's home cannot be made: the turn still runs.
pub fn keep_chats_out_of_history(
    env: &mut Entries<String>,
    fallback_home: &Path,
    instance_id: &str,
    data_dir: &Path,
    team_cloud: bool,
    managed_configs: &[&Path],
) -> Placement {
    let Some(person) = codex_home(env, fallback_home) else {
        return Placement::Person;
    };
    if team_cloud
        || inside(&resolve(data_dir), &person)
        || fs::metadata(person.join("auth.json")).is_err()
        || keyring_login(&person, managed_configs)
    {
        return Placement::Person;
    }
    let digest: String = Sha256::digest(instance_id.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let home = resolve(data_dir)
        .join("providers")
        .join("codex-own")
        .join(digest)
        .join("codex");
    match link_shared(&person, &home, Login::Person) {
        Ok(true) => {}
        Ok(false) => {
            note(
                &home,
                "your Codex sign-in is not in MausBot's Codex home, so this turn uses your own home and its chats keep reaching your Codex history",
            );
            return Placement::Unlinked;
        }
        Err(error) => {
            note(
                &home,
                &format!("could not make MausBot's Codex home, so this turn uses yours: {error}"),
            );
            return Placement::Unlinked;
        }
    }
    let home = home.to_string_lossy().into_owned();
    env.set("CODEX_HOME", home.clone());
    env.set("CODEX_SQLITE_HOME", home);
    Placement::Isolated
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    fn put(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().expect("parent")).expect("parent");
        fs::write(path, text).expect("write");
    }

    fn kind(path: &Path) -> &'static str {
        match fs::symlink_metadata(path) {
            Err(_) => "absent",
            Ok(meta) if meta.file_type().is_symlink() => "link",
            Ok(meta) if meta.is_dir() => "dir",
            Ok(_) => "file",
        }
    }

    fn person_with_login(root: &Path) -> PathBuf {
        let person = root.join("person");
        put(&person.join("auth.json"), "fake words");
        put(&person.join("config.toml"), "model = \"x\"\n");
        put(&person.join("skills/a/SKILL.md"), "s");
        for chat in [
            "history.jsonl",
            "state_5.sqlite",
            "state_5.sqlite-wal",
            "AGENTS.md",
            "log/x",
            "memories/m",
        ] {
            put(&person.join(chat), "c");
        }
        put(&person.join("sessions/s.jsonl"), "c");
        person
    }

    #[test]
    fn auth_json_is_linked_never_copied_and_chats_stay_apart() {
        let root = tempfile::tempdir().expect("dir");
        let person = person_with_login(root.path());
        let own = root.path().join("own");
        assert!(link_shared(&person, &own, Login::Person).expect("link"));
        assert_eq!(kind(&own.join("auth.json")), "link");
        assert_eq!(
            fs::metadata(own.join("auth.json"))
                .expect("through the link")
                .ino(),
            fs::metadata(person.join("auth.json"))
                .expect("person")
                .ino()
        );
        assert_eq!(
            fs::read_to_string(person.join("auth.json")).expect("unchanged"),
            "fake words"
        );
        for linked in [
            "config.toml",
            "skills",
            "plugins",
            "cache",
            "logs",
            "worktrees",
            "mcp-oauth-locks",
        ] {
            assert_eq!(kind(&own.join(linked)), "link", "{linked}");
        }
        for apart in [
            "history.jsonl",
            "state_5.sqlite",
            "state_5.sqlite-wal",
            "sessions",
            "AGENTS.md",
            "log",
            "memories",
        ] {
            assert_eq!(kind(&own.join(apart)), "absent", "{apart}");
        }
    }

    #[test]
    fn a_home_of_its_own_keeps_what_it_holds_and_replaces_what_is_stale() {
        let root = tempfile::tempdir().expect("dir");
        let person = person_with_login(root.path());
        let own = root.path().join("own");
        put(&own.join("skills/mine.md"), "mine");
        put(&own.join("plugins/.system/x"), "rebuilt");
        symlink(root.path().join("elsewhere"), own.join("cache")).expect("stale link");
        symlink(person.join("sessions"), own.join("sessions")).expect("old chat link");
        put(&own.join("mcp-oauth-locks/held.lock"), "");
        assert!(link_shared(&person, &own, Login::Person).expect("link"));
        assert_eq!(kind(&own.join("skills")), "dir", "its own folder is kept");
        assert!(own.join("skills/mine.md").exists());
        assert_eq!(
            kind(&own.join("plugins")),
            "link",
            "a folder Codex rebuilds gives way"
        );
        assert_eq!(
            fs::canonicalize(own.join("cache")).expect("cache"),
            fs::canonicalize(person.join("cache")).expect("cache")
        );
        assert_eq!(
            kind(&own.join("sessions")),
            "absent",
            "a link to the person's chats is removed"
        );
        assert!(
            person.join("sessions/s.jsonl").exists(),
            "what it pointed to stays"
        );
        assert_eq!(
            kind(&own.join("mcp-oauth-locks")),
            "dir",
            "a held lock stays"
        );
    }

    #[test]
    fn nested_homes_are_never_linked() {
        let root = tempfile::tempdir().expect("dir");
        let person = person_with_login(root.path());
        let inside = person.join("own");
        assert!(!link_shared(&person, &inside, Login::Person).expect("link"));
        assert_eq!(kind(&inside.join("config.toml")), "absent");
        assert!(!link_shared(&inside, &person, Login::Person).expect("link"));
    }

    #[test]
    fn a_home_with_a_login_of_its_own_is_not_the_persons() {
        let root = tempfile::tempdir().expect("dir");
        let person = person_with_login(root.path());
        let own = root.path().join("own");
        put(&own.join("auth.json"), "other fake words");
        assert!(!link_shared(&person, &own, Login::Person).expect("link"));
        assert_eq!(
            fs::read_to_string(own.join("auth.json")).expect("kept"),
            "other fake words"
        );
        assert!(
            link_shared(&person, &own, Login::Own).expect("link"),
            "its own login is what an own home wants"
        );
    }

    #[test]
    fn a_login_kept_in_the_keyring_keeps_the_persons_home() {
        let root = tempfile::tempdir().expect("dir");
        let home = root.path().join("h");
        let none: [&Path; 0] = [];
        for (text, expected) in [
            ("cli_auth_credentials_store = \"keyring\"\n", true),
            ("  cli_auth_credentials_store = 'auto'\n", true),
            ("cli_auth_credentials_store = \"file\"\n", false),
            (
                "[profile]\ncli_auth_credentials_store = \"keyring\"\n",
                false,
            ),
            ("# cli_auth_credentials_store = \"keyring\"\n", false),
        ] {
            put(&home.join("config.toml"), text);
            assert_eq!(keyring_login(&home, &none), expected, "{text}");
        }
        let managed = root.path().join("managed.toml");
        put(&managed, "credentials_store = \"file\"");
        assert!(keyring_login(&home, &[managed.as_path()]));
    }

    #[test]
    fn chats_go_to_a_home_in_the_data_folder_only_for_a_stored_login() {
        let root = tempfile::tempdir().expect("dir");
        let person = person_with_login(root.path());
        let data = root.path().join("data");
        let none: [&Path; 0] = [];
        let env = || {
            let mut env = Entries::default();
            env.set("CODEX_HOME", person.to_string_lossy().into_owned());
            env
        };
        let fallback = root.path();
        let mut kept = env();
        assert_eq!(
            keep_chats_out_of_history(&mut kept, fallback, "bot", &data, true, &none),
            Placement::Person
        );
        assert_eq!(
            kept.get("CODEX_HOME").map(String::as_str),
            Some(&*person.to_string_lossy())
        );
        let mut inside = Entries::default();
        inside.set(
            "CODEX_HOME",
            data.join("codex").to_string_lossy().into_owned(),
        );
        put(&data.join("codex/auth.json"), "x");
        assert_eq!(
            keep_chats_out_of_history(&mut inside, fallback, "bot", &data, false, &none),
            Placement::Person
        );
        let mut signed_out = Entries::default();
        signed_out.set(
            "CODEX_HOME",
            root.path().join("nobody").to_string_lossy().into_owned(),
        );
        assert_eq!(
            keep_chats_out_of_history(&mut signed_out, fallback, "bot", &data, false, &none),
            Placement::Person
        );
        let mut moved = env();
        assert_eq!(
            keep_chats_out_of_history(&mut moved, fallback, "bot", &data, false, &none),
            Placement::Isolated
        );
        let home = moved.get("CODEX_HOME").expect("home").clone();
        assert!(Path::new(&home).starts_with(data.join("providers/codex-own")));
        assert_eq!(moved.get("CODEX_SQLITE_HOME"), Some(&home));
        assert_eq!(kind(&Path::new(&home).join("auth.json")), "link");
    }

    #[test]
    fn the_home_is_the_variable_or_dot_codex_and_always_absolute() {
        let mut env = Entries::default();
        assert_eq!(
            codex_home(&env, Path::new("/u")),
            Some(PathBuf::from("/u/.codex"))
        );
        env.set("HOME", "/h/./x/..".to_owned());
        assert_eq!(
            codex_home(&env, Path::new("/u")),
            Some(PathBuf::from("/h/.codex"))
        );
        env.set("CODEX_HOME", "relative".to_owned());
        assert_eq!(codex_home(&env, Path::new("/u")), None);
        env.set("CODEX_HOME", "/a//b/../c".to_owned());
        assert_eq!(
            codex_home(&env, Path::new("/u")),
            Some(PathBuf::from("/a/c"))
        );
    }
}
