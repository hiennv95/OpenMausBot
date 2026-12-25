//! Reads one JSON request per line on stdin and answers one JSON line per request, for the differential Markdown
//! corpus (`tests/differential/markdown-links.test.mjs`): `{"text", "plainPaths"}` gives the rendered targets,
//! `{"text", "offset"}` the image target at a UTF-16 offset, `{"text", "html": true}` the standalone HTML values and
//! `{"text", "fence": true}` the text with an unfinished fence closed.
use omb_backend::markdown_links;
use serde_json::{Value, json};
use std::io::{BufRead, Write};

fn main() {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line.expect("stdin");
        let request: Value = omb_backend::json_input::from_str(&line).expect("request line");
        let text = request["text"].as_str().unwrap_or_default();
        let answer = if request["fence"] == true {
            json!(markdown_links::close_unfinished_code_fence(text))
        } else if request["html"] == true {
            json!(markdown_links::standalone_html(text))
        } else if let Some(offset) = request["offset"].as_u64() {
            json!(markdown_links::image_target_at(text, offset))
        } else {
            json!(markdown_links::rendered_targets(
                text,
                request["plainPaths"] == true
            ))
        };
        // Node's readline (v26) also ends a line at U+2028 and U+2029, which JSON leaves raw.
        let line = answer
            .to_string()
            .replace('\u{2028}', "\\u2028")
            .replace('\u{2029}', "\\u2029");
        writeln!(stdout, "{line}").expect("stdout");
        stdout.flush().expect("stdout");
    }
}
