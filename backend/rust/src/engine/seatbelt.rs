//! Kernel confinement of an engine process tree (#9726): everything is denied except the engine, its read-only
//! runtime, system libraries, and the bot's own workspace, HOME and temp. Security invariant: there is no unsandboxed
//! path, so a sandbox that cannot start means the engine does not run.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";
const PROFILE: &str = include_str!("seatbelt.sb");

/// What one bot's engine may touch. Every path must exist; each is resolved before it reaches the profile.
pub struct Confinement {
    pub engine: PathBuf,
    pub runtime: PathBuf,
    pub workspace: PathBuf,
    pub home: PathBuf,
    pub temp: PathBuf,
}

/// A folder outside the workspace that one bot's policy grants, read-only unless `writable`. It must exist.
pub struct Share {
    pub path: PathBuf,
    pub writable: bool,
}

/// The engine command under Seatbelt with an empty environment apart from the bot's HOME and TMPDIR.
pub fn command(confinement: &Confinement) -> io::Result<Command> {
    command_with(PROFILE, confinement)
}

/// [`command`] with extra granted folders. With no shares the profile is exactly [`command`]'s. Share paths reach the
/// profile as `-D` parameters; only their generated parameter names enter the profile text.
pub fn command_sharing(confinement: &Confinement, shares: &[Share]) -> io::Result<Command> {
    let mut profile = String::from(PROFILE);
    let mut parameters = Vec::with_capacity(shares.len());
    for (index, share) in shares.iter().enumerate() {
        let name = format!("SHARE_{index}");
        let operations = if share.writable {
            "file-read* file-write*"
        } else {
            "file-read*"
        };
        profile.push_str(&format!(
            "\n(allow {operations} (subpath (param \"{name}\")))"
        ));
        parameters.push((name, share.path.canonicalize()?));
    }
    if !shares.is_empty() {
        profile.push('\n');
    }
    command_from(&profile, confinement, &parameters)
}

/// Whether the Seatbelt launcher exists on this machine. Its absence means no engine can run.
pub fn available() -> bool {
    Path::new(SANDBOX_EXEC).is_file()
}

fn command_with(profile: &str, confinement: &Confinement) -> io::Result<Command> {
    command_from(profile, confinement, &[])
}

fn command_from(
    profile: &str,
    confinement: &Confinement,
    extra: &[(String, PathBuf)],
) -> io::Result<Command> {
    let resolve = |path: &Path| path.canonicalize();
    let engine = resolve(&confinement.engine)?;
    let workspace = resolve(&confinement.workspace)?;
    let home = resolve(&confinement.home)?;
    let temp = resolve(&confinement.temp)?;
    let mut command = Command::new(SANDBOX_EXEC);
    command.arg("-p").arg(profile);
    for (name, path) in [
        ("ENGINE", &engine),
        ("RUNTIME", &resolve(&confinement.runtime)?),
        ("WORKSPACE", &workspace),
        ("HOME", &home),
        ("TEMP", &temp),
    ] {
        let mut definition = std::ffi::OsString::from(format!("{name}="));
        definition.push(path);
        command.arg("-D").arg(definition);
    }
    for (name, path) in extra {
        let mut definition = std::ffi::OsString::from(format!("{name}="));
        definition.push(path);
        command.arg("-D").arg(definition);
    }
    command
        .arg(&engine)
        .current_dir(&workspace)
        .env_clear()
        .env("HOME", &home)
        .env("TMPDIR", &temp);
    Ok(command)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::process::Output;

    struct Bots {
        _root: tempfile::TempDir,
        root: PathBuf,
        own: Confinement,
    }

    fn bots_under(name: &str) -> Bots {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join(name);
        for path in ["a/ws", "a/home", "a/tmp", "b/ws/.git", "b/home"] {
            fs::create_dir_all(root.join(path)).unwrap();
        }
        fs::write(root.join("b/ws/.env"), "TOKEN=other-bot-secret\n").unwrap();
        fs::write(root.join("b/ws/.git/HEAD"), "ref: refs/heads/secret\n").unwrap();
        fs::write(
            root.join("b/home/session.json"),
            "{\"session\":\"other\"}\n",
        )
        .unwrap();
        let own = Confinement {
            engine: "/bin/bash".into(),
            runtime: "/bin".into(),
            workspace: root.join("a/ws"),
            home: root.join("a/home"),
            temp: root.join("a/tmp"),
        };
        Bots {
            _root: dir,
            root,
            own,
        }
    }

    fn bots() -> Bots {
        bots_under("bots")
    }

    fn run(confinement: &Confinement, script: &str, paths: &[&Path]) -> Output {
        command(confinement)
            .unwrap()
            .arg("-c")
            .arg(script)
            .arg("engine")
            .args(paths)
            .output()
            .unwrap()
    }

    const READ: &str = "IFS= read -r line < \"$1\" && printf '%s' \"$line\"";

    #[test]
    fn the_bot_reads_and_writes_its_own_workspace_home_and_temp() {
        let bots = bots();
        let script = "for dir in \"$1\" \"$HOME\" \"$TMPDIR\"; do echo mine > \"$dir/f\" && IFS= read -r line < \"$dir/f\" && printf '%s ' \"$line\"; done";
        let output = run(&bots.own, script, &[&bots.own.workspace]);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(String::from_utf8_lossy(&output.stdout), "mine mine mine ");
    }

    #[test]
    fn another_bots_files_and_another_projects_history_are_denied() {
        let bots = bots();
        for other in ["b/ws/.env", "b/ws/.git/HEAD", "b/home/session.json"] {
            let output = run(&bots.own, READ, &[&bots.root.join(other)]);
            assert!(!output.status.success(), "{other} was read");
            assert!(output.stdout.is_empty(), "{other} leaked");
        }
    }

    #[test]
    fn a_symlink_out_of_the_workspace_is_denied() {
        let bots = bots();
        let link = bots.own.workspace.join("link");
        symlink(bots.root.join("b/ws/.env"), &link).unwrap();
        let output = run(&bots.own, READ, &[&link]);
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
    }

    #[test]
    fn a_subprocess_is_confined_like_its_parent() {
        let bots = bots();
        let script = format!("/bin/bash -c '{READ}' engine \"$1\"");
        let output = run(&bots.own, &script, &[&bots.root.join("b/ws/.env")]);
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
    }

    #[test]
    fn the_engine_inherits_no_environment_but_its_home_and_temp() {
        let bots = bots();
        assert!(std::env::var_os("CARGO_PKG_NAME").is_some());
        let output = run(&bots.own, "printf '%s' \"${CARGO_PKG_NAME-unset}\"", &[]);
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout), "unset");
    }

    #[test]
    fn the_engine_cannot_open_a_network_connection() {
        let bots = bots();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let output = run(
            &bots.own,
            &format!("exec 3<>/dev/tcp/127.0.0.1/{port}"),
            &[],
        );
        assert!(!output.status.success());
        listener.set_nonblocking(true).unwrap();
        assert!(
            listener.accept().is_err(),
            "the engine reached the listener"
        );
    }

    #[test]
    fn a_profile_the_kernel_refuses_runs_nothing() {
        let bots = bots();
        let marker = bots.own.workspace.join("ran");
        let output = command_with("(version 1)(deny default", &bots.own)
            .unwrap()
            .arg("-c")
            .arg("echo ran > \"$1\"")
            .arg("engine")
            .arg(&marker)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(!marker.exists());
    }

    #[test]
    fn a_missing_directory_is_refused_before_launch() {
        let bots = bots();
        let missing = Confinement {
            home: bots.root.join("a/missing"),
            ..bots.own
        };
        assert!(command(&missing).is_err());
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(16))]
        #[test]
        fn odd_directory_names_keep_the_boundary(name in "[ a-zA-Z0-9'\"();=é\\\\-]{1,12}") {
            prop_assume!(name != "." && name != "..");
            let bots = bots_under(&name);
            let own = run(&bots.own, &format!("echo mine > \"$1\" && {READ}"), &[&bots.own.workspace.join("f")]);
            prop_assert!(own.status.success(), "{:?}", own);
            let other = run(&bots.own, READ, &[&bots.root.join("b/ws/.env")]);
            prop_assert!(!other.status.success());
            prop_assert!(other.stdout.is_empty());
        }
    }
}
