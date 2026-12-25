#![no_main]

use libfuzzer_sys::fuzz_target;
use omb_backend::markdown_links::{
    close_unfinished_code_fence, image_target_at, rendered_targets, standalone_html,
};

fuzz_target!(|data: &[u8]| {
    let Some((&offset, rest)) = data.split_first() else {
        return;
    };
    let text = String::from_utf8_lossy(rest);
    let plain = rendered_targets(&text, true);
    if let Some(linked) = rendered_targets(&text, false) {
        let plain = plain.expect("the same text is read both ways");
        assert!(linked.iter().all(|target| plain.contains(target)));
        if let Some(image) = image_target_at(&text, u64::from(offset)) {
            assert!(linked.contains(&image));
        }
    }
    let _ = standalone_html(&text);
    if let Some(closed) = close_unfinished_code_fence(&text) {
        assert!(closed.starts_with(text.as_ref()));
    }
});
