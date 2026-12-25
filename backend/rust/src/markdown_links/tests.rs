use super::*;

fn targets(text: &str) -> Vec<String> {
    let mut found = rendered_targets(text, true).expect("parsed");
    found.sort();
    found
}

#[test]
fn links_images_and_used_definitions_are_targets() {
    assert_eq!(
        targets("[a](one.md) ![b](two.png) [c][d]\n\n[d]: three.md\n[unused]: four.md"),
        ["one.md", "three.md", "two.png"]
    );
    assert_eq!(
        targets("[a][x]\n\n[x]: first.md\n[X]: second.md"),
        ["first.md"]
    );
}

#[test]
fn code_and_html_hold_no_links() {
    assert!(targets("```\n[a](one.md)\n```").is_empty());
    assert!(targets("    [a](one.md)").is_empty());
    assert!(targets("`[a](one.md)`").is_empty());
    assert!(targets("<div>\n[a](one.md)\n</div>").is_empty());
}

#[test]
fn a_drive_destination_keeps_its_separators() {
    assert_eq!(
        targets(r"[r](C:\Users\me\.openmausbot\report.md)"),
        [r"C:\Users\me\.openmausbot\report.md"]
    );
    assert_eq!(targets(r"[r](C:\.x)"), [r"C:\.x"]);
    assert_eq!(targets(r"[r](<C:\a\(b\).md>)"), [r"C:\a(b).md"]);
    assert_eq!(targets(r"[r](a\.md)"), ["a.md"]);
    assert_eq!(targets("[r]\n\n[r]: C:\\x\\.y.md"), [r"C:\x\.y.md"]);
    assert_eq!(targets(r"![i](D:\p\_q.png)"), [r"D:\p\_q.png"]);
}

#[test]
fn plain_paths_in_prose_and_backticks_are_links() {
    assert_eq!(
        targets("see /tmp/out/report.md now"),
        ["/tmp/out/report.md"]
    );
    assert_eq!(targets(r"see C:\work\notes.txt"), [r"C:\work\notes.txt"]);
    assert_eq!(
        targets(r"see \\server\share\a.pdf"),
        [r"\\server\share\a.pdf"]
    );
    assert_eq!(targets("`/tmp/my folder/file`"), ["/tmp/my folder/file"]);
    assert!(targets("and/or, /etc, a/b.txt, x/tmp/a.md").is_empty());
    assert!(
        targets("[/tmp/a/b.md](other.md)")
            .iter()
            .all(|t| t == "other.md")
    );
    assert_eq!(targets(r"/tmp/a\_b/c.md"), ["/tmp/a_b/c.md"]);
}

#[test]
fn only_standalone_html_is_reported() {
    let tag = r#"<attached-file path="a/b.txt" name="b.txt" />"#;
    assert_eq!(standalone_html(&format!("hi\n\n{tag}")).unwrap(), [tag]);
    assert!(standalone_html(&format!("hi {tag}")).unwrap().is_empty());
    assert!(
        standalone_html(&format!("```\n{tag}\n```"))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn an_image_is_found_by_its_utf16_offset() {
    let text = "é😀 ![a](x.png) ![b][r]\n\n[r]: y.png";
    assert_eq!(image_target_at(text, 4).as_deref(), Some("x.png"));
    assert_eq!(image_target_at(text, 16).as_deref(), Some("y.png"));
    assert_eq!(image_target_at(text, 5), None);
    assert_eq!(image_target_at(text, 999), None);
}

#[test]
fn unfinished_fences_close_wherever_the_block_starts() {
    assert_eq!(
        close_unfinished_code_fence("a\n```js\nx").unwrap(),
        "a\n```js\nx\n```"
    );
    assert_eq!(
        close_unfinished_code_fence("> q\n\n~~~~\nx\n").unwrap(),
        "> q\n\n~~~~\nx\n~~~~"
    );
    assert_eq!(
        close_unfinished_code_fence("- a\n\n```\nx").unwrap(),
        "- a\n\n```\nx\n```"
    );
    assert_eq!(
        close_unfinished_code_fence("<div>\n\n```\nx").unwrap(),
        "<div>\n\n```\nx\n```"
    );
    assert_eq!(
        close_unfinished_code_fence("```\nx\n```").unwrap(),
        "```\nx\n```"
    );
    assert_eq!(
        close_unfinished_code_fence("> ```\n> x").unwrap(),
        "> ```\n> x"
    );
    assert_eq!(close_unfinished_code_fence("plain").unwrap(), "plain");
}

#[test]
fn large_dense_or_deep_input_is_refused_before_parsing() {
    assert!(rendered_targets(&"a".repeat(MAX_TEXT_BYTES + 1), true).is_none());
    assert!(!affordable(&">".repeat(MAX_LINE_PREFIX + 1)));
    assert!(!affordable(&"- ".repeat(MAX_LINE_PREFIX)));
    assert!(affordable(&">".repeat(MAX_LINE_PREFIX)));
    let list = "- x\n\n".repeat(MAX_CONTAINER_MARKERS);
    assert!(affordable(&list));
    assert!(!affordable(&(list + "- x")));
    let run = "*a* x\n".repeat(11 * 1024 / 6);
    assert!(affordable(&run));
    assert!(!affordable(&(run.clone() + &run)));
    assert!(affordable(&(run.clone() + "\n \t\r\n" + &run)));
    assert!(!affordable(&run.replace('\n', "\r").repeat(2)));
    assert!(
        rendered_targets(
            &format!("{}[a](x.md)", ">".repeat(MAX_LINE_PREFIX + 1)),
            true
        )
        .is_none()
    );
}

#[test]
fn the_costliest_text_allowed_is_read_without_overflow() {
    assert!(
        rendered_targets(
            &format!("{} [a](x.md)", ">".repeat(MAX_LINE_PREFIX - 1)),
            true
        )
        .is_some()
    );
    let brackets = "[".repeat(MAX_TEXT_BYTES / 5) + "](x)";
    assert!(rendered_targets(&brackets, true).is_some());
    let stars = ("*a ".repeat(600) + &"a* ".repeat(600) + "\n\n").repeat(MAX_TEXT_BYTES / 3700);
    assert!(rendered_targets(&stars, true).is_some());
}

#[test]
fn a_path_longer_than_the_cap_gives_no_shorter_link() {
    let long = format!("/{}/b.md", "a/".repeat(5_000));
    assert!(targets(&long).is_empty());
    let pathological = format!("/{}", "a\\.".repeat(5_000));
    assert!(targets(&pathological).is_empty());
}

#[test]
fn an_escape_opening_a_text_node_stays_in_front_of_a_plain_path() {
    for text in ["\\/tmp/a/b.md now", "*a*\\/tmp/a/b.md", "x \\/tmp/a/b.md"] {
        assert!(targets(text).is_empty(), "{text}");
    }
    assert_eq!(targets("\\*/tmp/a/b.md"), ["/tmp/a/b.md"]);
    assert_eq!(targets("*/tmp/a/b.md*"), ["/tmp/a/b.md"]);
}
