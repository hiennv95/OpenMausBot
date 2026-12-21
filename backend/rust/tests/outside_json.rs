use std::path::Path;

/// A handler that reads a request body parses it with `omb_backend::json_input`, which refuses the
/// object key serde_json's `raw_value` feature reads as raw JSON.
const BODY_READS: [&str; 2] = ["request.into_body()", "Body::new(incoming)"];
const UNGUARDED: [&str; 3] = [
    "serde_json::from_slice",
    "serde_json::from_str",
    "serde_json::from_reader",
];

fn starts_fn(line: &str) -> bool {
    let line = line.trim_start();
    let line = line
        .strip_prefix("pub(crate) ")
        .or_else(|| line.strip_prefix("pub(super) "))
        .or_else(|| line.strip_prefix("pub "))
        .unwrap_or(line);
    let line = line.strip_prefix("async ").unwrap_or(line);
    line.starts_with("fn ")
}

fn scan(dir: &Path, root: &Path, found: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            scan(&path, root, found);
            continue;
        }
        if path.extension().is_none_or(|ext| ext != "rs") {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let mut functions: Vec<(usize, Vec<&str>)> = Vec::new();
        for (number, line) in text.lines().enumerate() {
            if starts_fn(line) || functions.is_empty() {
                functions.push((number + 1, Vec::new()));
            }
            functions.last_mut().unwrap().1.push(line);
        }
        for (start, lines) in functions {
            let code: Vec<&str> = lines
                .into_iter()
                .filter(|line| !line.trim_start().starts_with("//"))
                .collect();
            let reads_body = code.iter().any(|line| {
                line.contains("to_bytes(") && BODY_READS.iter().any(|read| line.contains(read))
            }) || code.windows(2).any(|pair| {
                pair[0].contains("to_bytes(")
                    && BODY_READS.iter().any(|read| pair[1].contains(read))
            });
            if !reads_body {
                continue;
            }
            for line in &code {
                if UNGUARDED.iter().any(|call| line.contains(call)) {
                    let relative = path
                        .strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/");
                    found.push(format!("{relative} (fn at line {start}): {}", line.trim()));
                }
            }
        }
    }
}

#[test]
fn request_bodies_are_parsed_with_json_input() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut found = Vec::new();
    scan(&root.join("src"), root, &mut found);
    assert!(
        found.is_empty(),
        "parse request bodies with omb_backend::json_input:\n{}",
        found.join("\n")
    );
}
