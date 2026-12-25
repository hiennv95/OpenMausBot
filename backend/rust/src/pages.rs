//! Pages bots put online (pinned Node server/pages/ and server/host/netlify-sites.ts): the records of pages this server
//! published to a MausBot link (`published-pages.json`, `owner-pages.json`), the owner-only pages' files and links, the
//! sites bots published to the person's own Netlify account, and the saved Netlify token a Delete may use.
pub mod access;
pub mod netlify;
pub mod owner_files;
pub mod owner_links;
pub mod store;
pub mod vault_token;

use serde_json::Value;

/// The MausBot pages Worker's page ids: one DNS label of lowercase letters and digits (`PAGE_ID`).
pub fn page_id(value: &str) -> bool {
    (20..=63).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
}

/// `PAGE_FILE_TYPES`: must match the pages Worker's list (openmaus-cloud pages-worker/src/files.ts).
pub fn page_file_type(extension: &str) -> Option<&'static str> {
    Some(match extension {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" | "topojson" => "application/json; charset=utf-8",
        "txt" => "text/plain; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "tsv" => "text/tab-separated-values; charset=utf-8",
        "ndjson" => "application/x-ndjson; charset=utf-8",
        "md" => "text/markdown; charset=utf-8",
        "geojson" => "application/geo+json",
        "parquet" => "application/vnd.apache.parquet",
        "arrow" => "application/vnd.apache.arrow.file",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        _ => return None,
    })
}

/// `extname(file).slice(1).toLowerCase()`.
pub fn extension(file: &str) -> String {
    let name = file.rsplit('/').next().unwrap_or(file);
    match name.rfind('.') {
        Some(at) if at > 0 => name[at + 1..].to_ascii_lowercase(),
        _ => String::new(),
    }
}

/// JavaScript's `decodeURIComponent`: None where it throws (a stray `%`, or bytes that are not UTF-8).
pub fn decode_component(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%' {
            let hex = bytes.get(at + 1..at + 3)?;
            let text = std::str::from_utf8(hex).ok()?;
            out.push(u8::from_str_radix(text, 16).ok()?);
            at += 3;
        } else {
            out.push(bytes[at]);
            at += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// JavaScript's `encodeURIComponent`.
pub fn encode_component(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `pageFilePath` (pinned Node server/page-files.ts): a path inside the page, as stored; segments of the folder's own
/// names, never "." or "..", no backslash or NUL. None for anything else.
pub fn page_file_path(raw: &str) -> Option<String> {
    if raw.is_empty() {
        return Some("index.html".into());
    }
    let mut segments = Vec::new();
    for part in raw.split('/') {
        let segment = decode_component(part)?;
        if segment.is_empty()
            || segment == "."
            || segment == ".."
            || segment.contains(['\\', '\0', '/'])
        {
            return None;
        }
        segments.push(segment);
    }
    Some(segments.join("/"))
}

/// `cardText` (pinned Node server/pages/publisher.ts): the message text every client shows for a page's card.
pub fn card_text(card: &Value) -> String {
    let title = card["title"].as_str().unwrap_or("");
    let url = card["url"].as_str().unwrap_or("");
    match card["state"].as_str() {
        Some("limit") => card["message"]
            .as_str()
            .unwrap_or("This account's pages are used up.")
            .to_owned(),
        Some("unpublished") => format!("Unpublished “{title}”. Its link no longer opens."),
        _ if card["uncertain"] == true => {
            format!("“{title}” may be live: {url}. Unpublish it to remove it.")
        }
        _ if card["visibility"] == "owner" => {
            format!("“{title}” is published for you: {url}. Only you can open it.")
        }
        _ => {
            let usage = match (
                card["usage"]["pages"].as_i64(),
                card["usage"]["limit"].as_i64(),
            ) {
                (Some(pages), Some(limit)) => format!(" ({pages} of {limit} pages)"),
                _ => String::new(),
            };
            format!("Published “{title}”: {url}{usage}")
        }
    }
}

/// JavaScript's `\s`, with the C0 and C1 controls `\p{Cc}` adds.
pub(crate) fn js_space_or_control(c: char) -> bool {
    c.is_whitespace() || c.is_control() || c == '\u{feff}'
}

/// A string's length as JavaScript counts it, in UTF-16 code units.
pub(crate) fn js_length(text: &str) -> usize {
    text.encode_utf16().count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn page_ids_are_one_dns_label_of_20_to_63_lowercase_letters_and_digits() {
        assert!(page_id("abcdefghij0123456789"));
        assert!(!page_id("abcdefghij012345678"));
        assert!(!page_id("ABCDEFGHIJ0123456789"));
        assert!(!page_id(&"a".repeat(64)));
    }

    #[test]
    fn a_page_file_path_is_decoded_segment_by_segment_and_refuses_what_leaves_the_page() {
        assert_eq!(page_file_path("").as_deref(), Some("index.html"));
        assert_eq!(page_file_path("a%20b/c.js").as_deref(), Some("a b/c.js"));
        assert_eq!(page_file_path("a/../b"), None);
        assert_eq!(page_file_path("a//b"), None);
        assert_eq!(page_file_path("a%2Fb"), None);
        assert_eq!(page_file_path("a%5Cb"), None);
        assert_eq!(page_file_path("a%00"), None);
        assert_eq!(page_file_path("%E0%A4%A"), None);
        assert_eq!(page_file_path("%FF"), None);
    }

    #[test]
    fn encode_component_keeps_what_javascript_keeps() {
        assert_eq!(encode_component("a b/ü!*'()~"), "a%20b%2F%C3%BC!*'()~");
    }

    #[test]
    fn card_text_says_what_each_card_says() {
        assert_eq!(
            card_text(&json!({"state": "unpublished", "title": "T"})),
            "Unpublished “T”. Its link no longer opens."
        );
        assert_eq!(
            card_text(
                &json!({"state": "live", "title": "T", "url": "u", "usage": {"pages": 2, "limit": 5}})
            ),
            "Published “T”: u (2 of 5 pages)"
        );
        assert_eq!(
            card_text(&json!({"state": "live", "title": "T", "url": "u", "visibility": "owner"})),
            "“T” is published for you: u. Only you can open it."
        );
    }

    #[test]
    fn the_extension_is_the_last_dot_of_the_file_name() {
        assert_eq!(extension("a/b.HTML"), "html");
        assert_eq!(extension("a.b/c"), "");
        assert_eq!(extension(".hidden"), "");
    }
}
