use serde_json::Value;
use std::path::Path;
use unicode_normalization::UnicodeNormalization;

pub(super) fn mime_for(path: &Path) -> &'static str {
    let extension = extension(
        &path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
    )
    .to_ascii_lowercase();
    match extension.as_str() {
        ".md" => "text/markdown; charset=utf-8",
        ".txt" => "text/plain; charset=utf-8",
        ".csv" => "text/csv; charset=utf-8",
        ".tsv" => "text/tab-separated-values; charset=utf-8",
        ".json" => "application/json",
        ".pdf" => "application/pdf",
        ".rtf" => "application/rtf",
        ".png" => "image/png",
        ".jpg" | ".jpeg" => "image/jpeg",
        ".gif" => "image/gif",
        ".webp" => "image/webp",
        ".mp4" => "video/mp4",
        ".m4v" => "video/x-m4v",
        ".webm" => "video/webm",
        ".mov" => "video/quicktime",
        ".mp3" => "audio/mpeg",
        ".m4a" => "audio/mp4",
        ".aac" => "audio/aac",
        ".wav" => "audio/wav",
        ".ogg" | ".oga" => "audio/ogg",
        ".opus" => "audio/opus",
        ".flac" => "audio/flac",
        ".doc" => "application/msword",
        ".docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        ".xls" => "application/vnd.ms-excel",
        ".xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        ".ppt" => "application/vnd.ms-powerpoint",
        ".pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        ".odt" => "application/vnd.oasis.opendocument.text",
        ".ods" => "application/vnd.oasis.opendocument.spreadsheet",
        ".odp" => "application/vnd.oasis.opendocument.presentation",
        ".zip" => "application/zip",
        ".rar" => "application/vnd.rar",
        ".7z" => "application/x-7z-compressed",
        ".tar" => "application/x-tar",
        ".gz" => "application/gzip",
        ".tgz" => "application/x-compressed-tar",
        ".bz2" => "application/x-bzip2",
        ".xz" => "application/x-xz",
        _ => "application/octet-stream",
    }
}

/// Node's `path.extname`: the last dot of the base name, unless it is the first character.
fn extension(name: &str) -> String {
    match name.rfind('.') {
        Some(at) if at > 0 && name != ".." => name[at..].to_owned(),
        _ => String::new(),
    }
}

pub(super) fn kept_document(name: &str) -> bool {
    let Some((stem, extension)) = name.rsplit_once('.') else {
        return false;
    };
    let hex =
        |part: &str, len: usize| part.len() == len && part.bytes().all(|b| b.is_ascii_hexdigit());
    let parts: Vec<&str> = stem.split('-').collect();
    parts.len() == 5
        && hex(parts[0], 8)
        && hex(parts[1], 4)
        && hex(parts[2], 4)
        && hex(parts[3], 4)
        && hex(parts[4], 12)
        && parts[2].starts_with(|c| ('1'..='8').contains(&c))
        && parts[3].starts_with(|c: char| matches!(c.to_ascii_lowercase(), '8' | '9' | 'a' | 'b'))
        && [
            "md", "txt", "csv", "tsv", "json", "rtf", "doc", "docx", "odt", "xls", "xlsx", "ods",
            "ppt", "pptx", "odp",
        ]
        .contains(&extension.to_ascii_lowercase().as_str())
}

pub(super) fn folder_entry(value: &Value) -> Option<&str> {
    let value = value.as_str()?;
    (!value.is_empty()
        && value.encode_utf16().count() <= 255
        && value != "."
        && value != ".."
        && !value.contains(['/', '\\', '\0']))
    .then_some(value)
}

fn utf8_prefix(value: &str, maximum: usize) -> String {
    let mut bytes = 0;
    let mut out = String::new();
    for c in value.chars() {
        if bytes + c.len_utf8() > maximum {
            break;
        }
        out.push(c);
        bytes += c.len_utf8();
    }
    out
}

fn bounded(value: &str) -> String {
    const MAX: usize = 180;
    if value.len() <= MAX {
        return value.to_owned();
    }
    let extension = extension(value);
    if !extension.is_empty() && extension.len() <= 32 && extension.len() < MAX {
        let stem = utf8_prefix(
            &value[..value.len() - extension.len()],
            MAX - extension.len(),
        );
        if !stem.is_empty() {
            return format!("{stem}{extension}");
        }
    }
    let prefix = utf8_prefix(value, MAX);
    if prefix.is_empty() {
        "download".to_owned()
    } else {
        prefix
    }
}

pub(super) fn safe_display_name(value: &str) -> String {
    let portable = value.rsplit(['/', '\\']).next().unwrap_or_default();
    let clean: String = portable
        .chars()
        .map(|c| {
            let code = c as u32;
            if code <= 31
                || (127..=159).contains(&code)
                || (0x202a..=0x202e).contains(&code)
                || (0x2066..=0x2069).contains(&code)
            {
                '_'
            } else {
                c
            }
        })
        .collect();
    let clean = clean.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    bounded(if clean.is_empty() { "download" } else { clean })
}

const SAFE_TO_OPEN: [&str; 26] = [
    "ts", "mts", "cts", "tsx", "jsx", "jsonc", "json5", "go", "rs", "java", "swift", "dart", "c",
    "h", "cc", "cpp", "cxx", "hpp", "cs", "css", "scss", "sass", "less", "yaml", "yml", "toml",
];

fn downloads_as_code(name: &str) -> bool {
    let tail = name.rsplit_once('.').map_or("", |(_, tail)| tail);
    let tail = tail.to_ascii_lowercase();
    !tail.is_empty()
        && tail.bytes().all(|b| b.is_ascii_alphanumeric())
        && (SAFE_TO_OPEN.contains(&tail.as_str())
            || ["xml", "sql", "graphql", "gql", "proto"].contains(&tail.as_str()))
}

/// A transport name must not disguise the bytes' canonical extension (PDF bytes named setup.exe).
pub(super) fn download_name(display: Option<&str>, canonical: &str) -> String {
    let canonical = safe_display_name(canonical);
    let Some(display) = display else {
        return canonical;
    };
    let display = safe_display_name(display);
    let actual = extension(&canonical);
    if actual.is_empty() {
        return canonical;
    }
    if extension(&display).eq_ignore_ascii_case(&actual) {
        return display;
    }
    if actual.eq_ignore_ascii_case(".txt") && downloads_as_code(&display) {
        return display;
    }
    let shown = extension(&display);
    let stem = &display[..display.len() - shown.len()];
    safe_display_name(&format!(
        "{}{actual}",
        if stem.is_empty() { "download" } else { stem }
    ))
}

pub(super) fn disposition(name: &str) -> String {
    disposition_as(name, "attachment")
}

pub(super) fn disposition_as(name: &str, kind: &str) -> String {
    let safe = safe_display_name(name);
    let fallback: String = safe
        .nfkd()
        .map(|c| {
            if (' '..='~').contains(&c) && c != '"' && c != '\\' {
                c
            } else {
                '_'
            }
        })
        .take(180)
        .collect();
    let fallback = if fallback.is_empty() {
        "download".to_owned()
    } else {
        fallback
    };
    let mut encoded = String::new();
    for byte in safe.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    format!("{kind}; filename=\"{fallback}\"; filename*=UTF-8''{encoded}")
}
