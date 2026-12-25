#![no_main]
#![allow(dead_code)]

use libfuzzer_sys::fuzz_target;
use serde_json::Value;

#[path = "../../src/workspace/share/github_link/address.rs"]
mod address;
#[path = "../../src/workspace/share/github_link/named.rs"]
mod named;
#[path = "../../src/workspace/share/github_link/reply.rs"]
mod reply;

fn plain_names(url: &str) {
    let rest = url
        .strip_prefix(address::RAW_ORIGIN)
        .and_then(|rest| rest.strip_prefix('/'))
        .expect("every address is on the raw host");
    for part in rest.split('/') {
        assert!(!part.is_empty() && part != "." && part != "..", "{url}");
        assert!(
            part.bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')),
            "{url}"
        );
    }
}

fn links(text: &str) {
    if let Some(prepared) = address::prepare(text) {
        assert!(prepared.encode_utf16().count() <= 2_000);
        assert!(!prepared.is_empty());
    }
    let _ = address::repository_link(text);
    match address::source(text) {
        Ok(address::Source::Folders(folders)) => {
            assert!(!folders.is_empty() && folders.len() <= 2);
            for folder in folders {
                plain_names(&folder.base);
                assert!(!folder.names.is_empty());
                assert!(folder.names.iter().all(|name| matches!(
                    *name,
                    "bot.md" | "team.md" | "botmrr.md" | "team.mausteam.json"
                )));
            }
        }
        Ok(address::Source::File { url, name }) => {
            plain_names(&url);
            assert!(name.ends_with(".md") || name.ends_with(".json"));
            assert!(url.ends_with(&name));
        }
        Err(refusal) => assert_eq!(refusal.status, 400),
    }
}

fn manifest(bytes: &[u8]) {
    let Ok(Value::Object(front)) = omb_backend::json_input::from_slice::<Value>(bytes) else {
        return;
    };
    let names = named::named_folder_files(&front);
    assert!(names.len() <= named::MAX_NAMED);
    let mut seen = std::collections::HashSet::new();
    for path in &names {
        assert!(seen.insert(path.clone()), "{path}");
        assert!(path.starts_with("skills/") || path.starts_with("avatars/"), "{path}");
        assert!(path.split('/').all(|part| !part.is_empty() && part != ".." && part != "."), "{path}");
        assert!(!path.contains(['\\', '\0']), "{path}");
        if !path.starts_with("avatars/") && !path.ends_with("/SKILL.md") {
            assert!(named::skill_file_path(path), "{path}");
        }
        let encoded = reply::encode_path(path);
        assert!(encoded.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-_.!~*'()%/".contains(&byte)));
    }
}

fn bodies(bytes: &[u8]) {
    let text = reply::text(bytes);
    assert_eq!(reply::utf16_len(&text), text.encode_utf16().count());
    if let Ok(value) = std::str::from_utf8(bytes) {
        if let Some(length) = reply::declared_length(value) {
            assert!(value.bytes().all(|byte| byte.is_ascii_digit()));
            assert!(length == u64::MAX || length.to_string().trim_start_matches('0') == value.trim_start_matches('0'));
        }
    }
}

fn paths(text: &str) {
    let encoded = reply::encode_path(text);
    assert_eq!(encoded.split('/').count(), text.split('/').count());
    assert!(encoded.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-_.!~*'()%/".contains(&byte)));
    let _ = named::beside_skill(text);
    let _ = named::skill_file_path(text);
}

fuzz_target!(|data: &[u8]| {
    let Some((&mode, rest)) = data.split_first() else {
        return;
    };
    match mode % 4 {
        0 => links(&String::from_utf8_lossy(rest)),
        1 => manifest(rest),
        2 => bodies(rest),
        _ => paths(&String::from_utf8_lossy(rest)),
    }
});
