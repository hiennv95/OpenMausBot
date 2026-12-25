//! The cases of pinned Node's `server/tts/speech-text.test.ts`, with the answers it expects.
use super::*;

fn utterances(text: &str) -> Vec<String> {
    to_utterances(text, 12, 320, None)
}

fn len(text: &str) -> usize {
    units(text)
}

#[test]
fn names_a_code_block_instead_of_reading_it() {
    let out = speakable(
        "Here's the fix:\n\n```ts\nconst x: number = 1;\nif (x) throw new Error('no');\n```\n\nThat's it.",
    );
    assert!(out.contains("TypeScript code block"), "{out}");
    assert!(!out.contains("const x") && !out.contains("throw"));
    assert!(out.contains("That's it."));
}

#[test]
fn closes_an_unterminated_fence_rather_than_swallowing_the_rest() {
    let out = speakable("Working on it:\n\n```sh\nnpm test");
    assert!(
        out.contains("Working on it") && out.contains("code block"),
        "{out}"
    );
    assert!(!out.contains("npm test"));
}

#[test]
fn reads_links_paths_and_code_as_node_does() {
    for (input, expected) in [
        (
            "See [the README](https://example.com/a/b?c=d) for more",
            "See the README for more",
        ),
        (
            "Deployed to https://openmausbot.example.com/status now",
            "Deployed to a link now",
        ),
        (
            "I changed server/drivers/acp/core.ts today",
            "I changed core.ts today",
        ),
        ("Run `pnpm test` first", "Run pnpm test first"),
        (
            "- first thing\n- second thing\n- third thing",
            "first thing. second thing. third thing",
        ),
        (
            "**Done** ✅ — [x] shipped the _thing_",
            "Done — shipped the thing",
        ),
        ("## Results\nAll green", "Results. All green"),
        ("Done.\n\n\n- one\n\n- two", "Done. one. two"),
        ("", ""),
        ("   \n\n  ", ""),
    ] {
        assert_eq!(speakable(input), expected, "{input:?}");
    }
    assert_eq!(
        speakable(&format!("Use `{}` here", "x".repeat(60))),
        "Use that snippet here"
    );
}

#[test]
fn reads_a_table_as_rows_not_pipes() {
    let out = speakable("| Name | State |\n| --- | --- |\n| Scout | idle |");
    assert!(!out.contains('|') && !out.contains("---"), "{out}");
    assert!(out.contains("Scout, idle"), "{out}");
}

#[test]
fn removes_only_markdown_emphasis() {
    for (input, expected) in [
        (
            "Set API_KEY and API_URL before running the command.",
            "Set API_KEY and API_URL before running the command.",
        ),
        ("Open my_config_file.json.", "Open my_config_file.json."),
        (
            "Use snake_case here and _emphasis_ there.",
            "Use snake_case here and emphasis there.",
        ),
        (
            "Set **API_KEY** and **API_URL**.",
            "Set API_KEY and API_URL.",
        ),
        (
            "Run `npm run build_app` and set `API_KEY`.",
            "Run npm run build_app and set API_KEY.",
        ),
        (
            "Use `*.ts` and `*.js` to match files.",
            "Use *.ts and *.js to match files.",
        ),
        (
            "***Important***: __do _not_ change__ the name.",
            "Important: do not change the name.",
        ),
    ] {
        assert_eq!(speakable(input), expected, "{input:?}");
    }
}

#[test]
fn prepares_an_image_description() {
    for (input, expected) in [
        ("See ![*diagram*](x.png).", "See. (image: diagram)."),
        ("See ![**API_KEY**](x.png).", "See. (image: API_KEY)."),
        ("See ![API_KEY](x.png).", "See. (image: API_KEY)."),
        ("See ![](x.png).", "See. (an image)."),
    ] {
        assert_eq!(speakable(input), expected, "{input:?}");
    }
}

#[test]
fn splits_on_sentences_but_not_inside_a_decimal_or_an_abbreviation() {
    let out = utterances("The tests pass now. I changed two files. Want me to push it?");
    assert_eq!(out.len(), 3);
    assert_eq!(out[0], "The tests pass now.");
    assert_eq!(out[2], "Want me to push it?");
    assert_eq!(
        utterances("It dropped to 11.7 seconds per step, i.e. about half of what it was before.")
            .len(),
        1
    );
    let out = utterances("Yes. The whole suite is green and nothing else changed.");
    assert_eq!(out.len(), 1);
    assert!(out[0].contains("Yes."));
    assert_eq!(
        utterances("Ask Dr. Smith. He knows the answer to the question."),
        vec!["Ask Dr. Smith.", "He knows the answer to the question."]
    );
}

#[test]
fn breaks_a_runaway_sentence_at_a_clause_never_mid_word() {
    let items: Vec<String> = (0..40).map(|at| format!("item {at}")).collect();
    let long = format!("I looked at {} and finished.", items.join(", "));
    let out = to_utterances(&long, 12, 120, None);
    assert!(out.len() > 1);
    assert!(out.iter().all(|piece| len(piece) <= 140));
    assert!(out.join(" ").contains("item 39"));
}

#[test]
fn speaks_nothing_for_code_alone() {
    let out = utterances("Fixed it.\n\n```js\nconsole.log(1)\n```\n\nShipped.");
    assert!(!out.join(" ").contains("console.log"));
    assert!(
        !utterances("```\ncode only\n```")
            .join(" ")
            .contains("code only")
    );
    assert!(utterances("").is_empty());
}

#[test]
fn caps_the_first_block_as_node_does() {
    let items: Vec<String> = (0..30).map(|at| format!("item {at}")).collect();
    let long = format!("I looked at {} and finished.", items.join(", "));
    let out = to_utterances(&long, 12, 320, Some(90));
    assert!(out.len() > 1);
    assert!(len(&out[0]) <= 90);
    assert!(out.iter().all(|piece| !piece.is_empty()));
    assert_eq!(out.join(" "), utterances(&long).join(" "));

    let text = format!("{}. Second sentence here.", vec!["word"; 18].join(" "));
    let capped = to_utterances(&text, 12, 320, Some(90));
    assert_eq!(len(&capped[0]), 90);
    assert_eq!(capped, utterances(&text));

    let tail = format!("{}.", vec!["word"; 63].join(" "));
    let text = format!("The tests pass now. {tail}");
    let capped = to_utterances(&text, 12, 320, Some(90));
    assert!(len(&capped[0]) <= 90);
    assert_eq!(len(capped.last().unwrap()), 315);
    assert_eq!(capped, utterances(&text));

    let words = vec!["word"; 18].join(" ");
    let text = format!("{words} plus.");
    let out = to_utterances(&text, 12, 320, Some(90));
    assert_eq!(out, vec![words, "plus.".to_owned()]);
    assert_eq!(out.join(" "), utterances(&text).join(" "));

    let text = format!("{} and then more words here.", "a".repeat(95));
    let capped = to_utterances(&text, 12, 320, Some(90));
    assert_eq!(capped, utterances(&text));
    assert!(capped[0].contains(&"a".repeat(95)));
}

#[test]
fn bounds_unspaced_speech_without_dropping_text() {
    for text in ["漢".repeat(325), "日本語の文章を読み上げます。".repeat(40)] {
        let out = to_utterances(&text, 12, 320, Some(90));
        assert!(out.len() > 1);
        assert!(len(&out[0]) <= 90);
        assert!(
            out.iter()
                .all(|piece| !piece.is_empty() && len(piece) <= 320)
        );
        assert_eq!(out.concat(), speakable(&text));
    }
    let text = "𠮷".repeat(95);
    let out = to_utterances(&text, 12, 320, Some(91));
    assert!(len(&out[0]) <= 91);
    assert_eq!(out.concat(), text);
    let text = "カ\u{3099}".repeat(321);
    let out = to_utterances(&text, 12, 320, Some(91));
    assert!(out.len() > 1);
    assert!(len(&out[0]) <= 91);
    assert!(out.iter().all(|piece| {
        len(piece) > 0
            && len(piece) <= 320
            && piece
                .chars()
                .collect::<Vec<_>>()
                .chunks(2)
                .all(|pair| pair == ['カ', '\u{3099}'])
    }));
    assert_eq!(out.concat(), speakable(&text));
}

#[test]
fn keeps_indivisible_words_whole() {
    let long = format!("{}.", "a".repeat(320));
    assert_eq!(utterances(&long), vec![long.clone()]);
    let first = format!("{}.", "a".repeat(90));
    assert_eq!(
        to_utterances(&first, 12, 320, Some(90)),
        vec![first.clone()]
    );
    let text = format!("({}).", "a".repeat(320));
    assert_eq!(utterances(&text), vec![text.clone()]);
    let text = format!("{}.", "e\u{301}".repeat(200));
    assert_eq!(to_utterances(&text, 12, 320, Some(91)), vec![text.clone()]);
}

fn words(text: &str) -> String {
    text.chars()
        .filter(|character| !is_whitespace(*character))
        .collect()
}

#[test]
fn speaks_every_word_of_a_vietnamese_reply_in_blocks_the_voice_route_accepts() {
    let reply = [
        "Xin chào! Mình là trợ lý của bạn. Hôm nay mình sẽ giúp bạn tìm hiểu về **trí tuệ nhân tạo**, một lĩnh vực đang phát triển rất nhanh trên toàn thế giới, đặc biệt là ở Việt Nam.",
        "",
        "Dưới đây là một số điểm chính:",
        "1. Học máy là nền tảng của hầu hết các hệ thống AI hiện đại, giúp máy tính học từ dữ liệu.",
        "2. Xử lý ngôn ngữ tự nhiên cho phép máy hiểu và tạo ra văn bản giống con người.",
        "- Thị giác máy tính: nhận diện hình ảnh, khuôn mặt, vật thể…",
        "Bạn có muốn mình giải thích thêm không? Giá khoảng 3.5 triệu, tức là 3,500,000 VNĐ!",
    ]
    .join("\n");
    let blocks = voice_utterances(&reply);
    assert!(blocks.len() > 3);
    assert_eq!(words(&blocks.join(" ")), words(&speakable(&reply)));
    assert!(len(&blocks[0]) <= VOICE_FIRST_BLOCK_MAX_CHARS);
    assert!(blocks.iter().all(|block| len(block) <= 320));

    let sentence = (0..60)
        .map(|at| format!("mục thứ {at} đã được kiểm tra"))
        .collect::<Vec<_>>()
        .join(", ");
    let blocks = voice_utterances(&sentence);
    assert_eq!(words(&blocks.join(" ")), words(&speakable(&sentence)));
    assert!(blocks.iter().all(|block| len(block) <= 320));

    // "tiếng Việt" written with combining marks (NFD), eighty times.
    let decomposed = "tie\u{302}\u{301}ng Vie\u{323}\u{302}t";
    let sentence = vec![decomposed; 80].join(" ");
    let blocks = voice_utterances(&sentence);
    assert_eq!(words(&blocks.join(" ")), words(&sentence));
    assert!(blocks.iter().all(|block| {
        !block
            .chars()
            .next()
            .is_some_and(|first| MARK.is_match(first.encode_utf8(&mut [0; 4])))
    }));
}

#[test]
fn a_nul_in_the_text_cuts_as_nodes_marker_does() {
    assert_eq!(
        utterances("first part is here\u{0}second part is here"),
        vec!["first part is here", "second part is here"]
    );
}
