//! The checks pinned Node's Email tools (server/email/tools.ts, client.ts) make on a bot's send or draft before anything
//! reaches a mail server: recipients, the argument budget, inline PNGs, and where a draft goes. The tool host that runs
//! them is not ported yet.
use base64::Engine;
use serde_json::Value;

pub const MAX_RECIPIENTS: usize = 50;
pub const MAX_SEND_JSON_BYTES: usize = 900_000;
pub const MAX_INLINE_BYTES: usize = 256 * 1024;
pub const MAX_INLINE_BASE64_CHARS: usize = 4 * MAX_INLINE_BYTES.div_ceil(3);

/// The `ADDRESSES` schema: 1 to 50 entries, each 3 to 320 characters on one line.
pub fn recipients_ok(value: &Value) -> bool {
    let Some(list) = value.as_array() else {
        return false;
    };
    (1..=MAX_RECIPIENTS).contains(&list.len())
        && list.iter().all(|entry| {
            entry.as_str().is_some_and(|text| {
                (3..=320).contains(&super::store::js_len(text)) && !text.contains(['\r', '\n'])
            })
        })
}

/// `checkSendBudget`: the arguments as UTF-8 JSON fit 900000 bytes.
pub fn within_budget(arguments: &Value) -> bool {
    arguments.to_string().len() <= MAX_SEND_JSON_BYTES
}

/// `draftsFolder`: the folder named, else the one marked `\Drafts`, else one called Drafts or INBOX.Drafts.
pub fn drafts_folder<'a>(
    boxes: &'a [(String, Option<String>)],
    named: Option<&'a str>,
) -> Option<&'a str> {
    if let Some(named) = named {
        return Some(named);
    }
    boxes
        .iter()
        .find(|(_, role)| role.as_deref() == Some("\\Drafts"))
        .or_else(|| {
            boxes.iter().find(|(path, _)| {
                let lower = path.to_ascii_lowercase();
                lower == "drafts" || lower == "inbox.drafts" || lower == "inbox/drafts"
            })
        })
        .map(|(path, _)| path.as_str())
}

fn cid_ok(cid: &str) -> bool {
    let bytes = cid.as_bytes();
    (1..=128).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'@' | b'-'))
}

fn word(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn png_ok(content: &[u8]) -> Result<(), &'static str> {
    if content.len() < 45
        || &content[..8] != b"\x89PNG\r\n\x1a\n"
        || word(content, 8) != Some(13)
        || &content[12..16] != b"IHDR"
    {
        return Err("Inline images must be PNG, at most 256 KiB combined.");
    }
    let (mut offset, mut data, mut ended) = (8usize, false, false);
    while offset + 12 <= content.len() {
        let length = word(content, offset).unwrap_or(0) as usize;
        let kind = &content[offset + 4..offset + 8];
        if offset + length + 12 > content.len() {
            return Err("Truncated PNG chunk.");
        }
        data |= kind == b"IDAT";
        offset += length + 12;
        if kind == b"IEND" {
            ended = length == 0;
            break;
        }
    }
    let tail = &content[offset.min(content.len())..];
    if !ended
        || tail.len() > 16
        || tail.iter().any(|b| *b != 0)
        || !data
        || word(content, 16) == Some(0)
        || word(content, 20) == Some(0)
    {
        return Err("Invalid PNG structure.");
    }
    Ok(())
}

/// `inlineAttachments`: at most four PNGs with unique safe CIDs and canonical base64, 256 KiB together. Each comes back
/// as its CID and bytes.
pub fn inline_images(images: Option<&Value>) -> Result<Vec<(String, Vec<u8>)>, &'static str> {
    let Some(images) = images else {
        return Ok(Vec::new());
    };
    let Some(list) = images.as_array().filter(|list| list.len() <= 4) else {
        return Err("At most four inline PNG images are allowed.");
    };
    let mut out: Vec<(String, Vec<u8>)> = Vec::new();
    let mut total = 0;
    for image in list {
        let map = image
            .as_object()
            .filter(|map| map.keys().all(|key| key == "cid" || key == "data_base64"));
        let cid = map.and_then(|map| map.get("cid")).and_then(Value::as_str);
        let Some(cid) = cid.filter(|cid| cid_ok(cid) && !out.iter().any(|(seen, _)| seen == cid))
        else {
            return Err("Inline images need unique, safe CIDs and base64 bytes only.");
        };
        let data = map
            .and_then(|map| map.get("data_base64"))
            .and_then(Value::as_str);
        let Some(data) =
            data.filter(|data| data.len() <= MAX_INLINE_BASE64_CHARS && data.len() % 4 == 0)
        else {
            return Err("Invalid or oversized base64 PNG.");
        };
        let content = base64::engine::general_purpose::STANDARD
            .decode(data)
            .map_err(|_| "Invalid or oversized base64 PNG.")?;
        total += content.len();
        if total > MAX_INLINE_BYTES
            || base64::engine::general_purpose::STANDARD.encode(&content) != data
        {
            return Err("Inline images must be PNG, at most 256 KiB combined.");
        }
        png_ok(&content)?;
        out.push((cid.to_owned(), content));
    }
    Ok(out)
}

/// EMAIL_MOVE_MESSAGES needs exactly one of `to` or `role`.
pub fn move_target_problem(arguments: &Value) -> Option<&'static str> {
    (arguments.get("to").is_none() == arguments.get("role").is_none()).then_some(
        "EMAIL_MOVE_MESSAGES needs exactly one of to (a folder path from EMAIL_LIST_MAILBOXES) or role (trash, junk or archive).",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn png() -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        let chunk = |bytes: &mut Vec<u8>, kind: &[u8], data: &[u8]| {
            bytes.extend_from_slice(&(data.len() as u32).to_be_bytes());
            bytes.extend_from_slice(kind);
            bytes.extend_from_slice(data);
            bytes.extend_from_slice(&[0; 4]);
        };
        chunk(
            &mut bytes,
            b"IHDR",
            &[0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0],
        );
        chunk(&mut bytes, b"IDAT", &[1, 2, 3]);
        chunk(&mut bytes, b"IEND", &[]);
        bytes
    }

    #[test]
    fn recipients_are_one_line_each_and_fifty_at_most() {
        assert!(recipients_ok(&json!(["ann@shop.example"])));
        assert!(!recipients_ok(&json!([])));
        assert!(!recipients_ok(&json!([
            "ann@shop.example\r\nBcc: x@y.example"
        ])));
        assert!(!recipients_ok(&json!(vec!["ann@shop.example"; 51])));
    }

    #[test]
    fn inline_images_are_real_pngs_with_safe_ids() {
        let data = base64::engine::general_purpose::STANDARD.encode(png());
        assert_eq!(
            inline_images(Some(&json!([{ "cid": "logo", "data_base64": data }])))
                .unwrap()
                .len(),
            1
        );
        assert!(inline_images(Some(&json!([{ "cid": "logo", "data_base64": data }, { "cid": "logo", "data_base64": data }]))).is_err());
        assert!(inline_images(Some(&json!([{ "cid": "-x", "data_base64": data }]))).is_err());
        assert!(inline_images(Some(&json!([{ "cid": "x", "data_base64": "AAAA" }]))).is_err());
    }

    #[test]
    fn a_draft_goes_to_the_marked_folder_first() {
        let boxes = vec![
            ("INBOX.Drafts".to_owned(), None),
            ("Entwürfe".to_owned(), Some("\\Drafts".to_owned())),
        ];
        assert_eq!(drafts_folder(&boxes, None), Some("Entwürfe"));
        assert_eq!(drafts_folder(&boxes[..1], None), Some("INBOX.Drafts"));
        assert!(move_target_problem(&json!({ "uids": [1] })).is_some());
    }
}
