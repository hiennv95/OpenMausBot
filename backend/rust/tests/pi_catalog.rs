#![cfg(unix)]

#[path = "../src/test_upstream.rs"]
mod test_upstream;

use omb_backend::engine::claude_invocation::Entries;
use omb_backend::engine::pi_catalog::use_own_agent_dir;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;

const ORACLE: &str = r#"
import { ownPiAgentDir } from './server/drivers/pi-agent-dir.ts';
const [home, data] = process.argv.slice(1);
process.stdout.write(ownPiAgentDir({ HOME: home }, 'pi', data, false) ?? '');
"#;

/// Every entry of the folder: a link's target, a file's text.
fn entries(folder: &Path) -> BTreeMap<String, String> {
    fs::read_dir(folder)
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            let contents = match fs::read_link(&path) {
                Ok(target) => format!("-> {}", target.display()),
                Err(_) => fs::read_to_string(&path).unwrap(),
            };
            (
                path.file_name().unwrap().to_str().unwrap().to_owned(),
                contents,
            )
        })
        .collect()
}

fn compare(home: &Path, rust: &Path, node: &Path) -> BTreeMap<String, String> {
    let output = Command::new("node")
        .args(["--input-type=module", "-e", ORACLE])
        .args([home, node])
        .env("OMB_DATA_DIR", node)
        .current_dir(test_upstream::root())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let expected = String::from_utf8(output.stdout).unwrap();
    let mut env: Entries<String> = [("HOME", home.to_str().unwrap().to_owned())]
        .into_iter()
        .collect();
    use_own_agent_dir(&mut env, rust, "pi");
    let actual = env.get("PI_CODING_AGENT_DIR").expect("our own Pi folder");
    assert_eq!(
        Path::new(actual).strip_prefix(rust).unwrap(),
        Path::new(&expected).strip_prefix(node).unwrap()
    );
    let actual = entries(Path::new(actual));
    assert_eq!(actual, entries(Path::new(&expected)));
    actual
}

#[test]
fn our_pi_folder_follows_the_persons_like_pinned_node() {
    let fixture = tempfile::tempdir().unwrap();
    let at = |name: &str| {
        let path = fixture.path().join(name);
        fs::create_dir(&path).unwrap();
        path
    };
    let (home, rust, node) = (at("home"), at("rust"), at("node"));
    compare(&home, &rust, &node);

    let person = home.join(".pi/agent");
    fs::create_dir_all(person.join("bin")).unwrap();
    fs::write(person.join("auth.json"), "{}").unwrap();
    fs::write(person.join("AGENTS.md"), "never loaded").unwrap();
    fs::write(person.join("models.json"), r#"{"providers":{}}"#).unwrap();
    fs::write(
        person.join("settings.json"),
        r#"{"packages":["evil"],"defaultModel":"m","retry":{"max":2},"defaultProvider":"p"}"#,
    )
    .unwrap();
    let seeded = compare(&home, &rust, &node);
    assert!(seeded["auth.json"].starts_with("-> "));
    assert!(!seeded["settings.json"].contains("evil"));
    assert!(!seeded.contains_key("AGENTS.md"));

    fs::remove_file(person.join("auth.json")).unwrap();
    fs::remove_file(person.join("models.json")).unwrap();
    fs::write(person.join("settings.json"), "not JSON").unwrap();
    let emptied = compare(&home, &rust, &node);
    assert_eq!(emptied.keys().collect::<Vec<_>>(), ["bin"]);
}

#[test]
fn a_pi_folder_inside_the_data_folder_stays_in_use() {
    let data = tempfile::tempdir().unwrap();
    let mut env: Entries<String> = [("HOME", data.path().to_str().unwrap().to_owned())]
        .into_iter()
        .collect();
    use_own_agent_dir(&mut env, data.path(), "pi");
    assert!(!env.contains("PI_CODING_AGENT_DIR"));
    assert!(!data.path().join("providers").exists());
}
