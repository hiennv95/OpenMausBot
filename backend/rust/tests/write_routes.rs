use std::path::Path;

const WRITES: [&str; 5] = ["post(", "put(", "patch(", "delete(", "any("];
const ENDS: [&str; 4] = [".route(", ".with_state(", ".layer(", ";"];

fn scan(dir: &Path, found: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            scan(&path, found);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            routes(&std::fs::read_to_string(&path).unwrap(), found);
        }
    }
}

fn routes(text: &str, found: &mut Vec<String>) {
    for (at, _) in text.match_indices(".route(") {
        let rest = text[at + ".route(".len()..].trim_start();
        let Some(rest) = rest.strip_prefix('"') else {
            continue;
        };
        let (path, rest) = rest.split_once('"').unwrap();
        let rest = rest.trim_start().trim_start_matches(',');
        let end = ENDS
            .iter()
            .filter_map(|end| rest.find(end))
            .min()
            .unwrap_or(rest.len());
        let handlers = &rest[..end];
        let writes = WRITES.iter().any(|word| {
            handlers
                .match_indices(word)
                .any(|(at, _)| !handlers[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_'))
        });
        if writes && !path.starts_with("/__contract/") {
            found.push(path.to_owned());
        }
    }
}

/// A frozen server refuses every change here (`backend/rust/tests/differential/move-freeze.test.mjs` walks this list), so
/// a new route that changes something must be named in the list.
#[test]
fn every_route_that_changes_something_is_in_the_list_the_freeze_test_walks() {
    let mut found = Vec::new();
    scan(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut found,
    );
    found.sort();
    found.dedup();
    let listed = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/write-routes.txt"),
    )
    .unwrap();
    assert_eq!(found, listed.lines().collect::<Vec<_>>());
}
