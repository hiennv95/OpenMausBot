use std::collections::BTreeMap;
use std::path::Path;

const AUDITED: &[(&str, usize)] = &[
    ("src/engine/probe_process.rs", 1),
    ("src/main.rs", 2),
    ("src/workspace/claude_turn.rs", 5),
];

fn count(dir: &Path, root: &Path, sites: &mut BTreeMap<String, usize>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            count(&path, root, sites);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            let text = std::fs::read_to_string(&path).unwrap();
            let found = text
                .lines()
                .map(str::trim_start)
                .filter(|line| !line.starts_with("//"))
                .map(|line| {
                    line.matches("unsafe {").count()
                        + line.matches("unsafe fn").count()
                        + line.matches("unsafe impl").count()
                })
                .sum::<usize>();
            if found > 0 {
                let relative = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                sites.insert(relative, found);
            }
        }
    }
}

#[test]
fn unsafe_code_stays_in_audited_sites() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut sites = BTreeMap::new();
    count(&root.join("src"), root, &mut sites);
    let audited: BTreeMap<String, usize> = AUDITED
        .iter()
        .map(|(path, count)| ((*path).to_owned(), *count))
        .collect();
    assert_eq!(sites, audited);
}
