use super::error;
use axum::Json;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::json;
use serde_json::value::RawValue;
use std::{borrow::Cow, collections::BTreeMap, path::PathBuf};

const FOLDER_MAX_BYTES: usize = 5 * 1024 * 1024;
const PICK: &str = "Paste a GitHub link or choose a folder.";
const NO_LIBRARY: &str = "A team's own templates are on a Team Cloud.";

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Source {
    Files(Vec<u8>),
    Path(PathBuf),
}

/// Node's `fromPairedDevice` on a request this route accepts: the mark only narrows, so anyone may set it.
pub(super) fn paired_device(headers: &HeaderMap) -> bool {
    headers
        .get("x-openmausbot-companion")
        .is_some_and(|mark| mark == "1")
}

fn library_slug(slug: &str) -> bool {
    let bytes = slug.as_bytes();
    (1..=48).contains(&bytes.len())
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
}

fn text(raw: &RawValue) -> Option<String> {
    if !raw.get().starts_with('"') {
        return None;
    }
    serde_json::from_str(raw.get()).ok()
}

/// What `/api/share/import` reads from, with Node's `importSource` sentences and its refusals for sources this
/// backend does not read. The files come back as a `{"files": …}` document for the upload reader.
pub(super) fn classify(body: &[u8], paired: bool) -> Result<Source, Box<Response>> {
    let fields: BTreeMap<Cow<'_, str>, &RawValue> = if body.is_empty() {
        BTreeMap::new()
    } else {
        if omb_backend::json_input::check(body).is_err() {
            return Err(Box::new(error(
                StatusCode::BAD_REQUEST,
                crate::botmrr::INVALID_BODY,
            )));
        }
        serde_json::from_slice(body).unwrap_or_default()
    };
    let given: Vec<&str> = ["url", "path", "files", "library"]
        .into_iter()
        .filter(|key| fields.contains_key(*key))
        .collect();
    if given.len() != 1 {
        return Err(Box::new(error(StatusCode::BAD_REQUEST, PICK)));
    }
    let raw = fields[given[0]];
    match given[0] {
        "library" => {
            return Err(match text(raw) {
                Some(slug) if library_slug(&slug) => {
                    Box::new(error(StatusCode::NOT_FOUND, NO_LIBRARY))
                }
                _ => Box::new(error(
                    StatusCode::BAD_REQUEST,
                    "Choose a template from the team's library.",
                )),
            });
        }
        "url" => {
            return match text(raw).as_deref().and_then(super::github_link::prepare) {
                Some(link) => super::github_link::fetch_blocking(&link, paired).map(Source::Files),
                None => Err(Box::new(error(StatusCode::BAD_REQUEST, PICK))),
            };
        }
        "path" => {
            let Some(path) = text(raw) else {
                return Err(Box::new(error(StatusCode::BAD_REQUEST, PICK)));
            };
            if !path.starts_with('/') {
                return Err(Box::new(error(
                    StatusCode::BAD_REQUEST,
                    "Choose a folder on this computer.",
                )));
            }
            if paired {
                return Err(Box::new(paired_refusal()));
            }
            return Ok(Source::Path(PathBuf::from(path)));
        }
        _ => (),
    }
    let Ok(files) = serde_json::from_str::<BTreeMap<Cow<'_, str>, &RawValue>>(raw.get()) else {
        return Err(Box::new(error(StatusCode::BAD_REQUEST, PICK)));
    };
    let mut total = 0usize;
    for value in files.values() {
        let Some(content) = text(value) else {
            return Err(Box::new(error(
                StatusCode::BAD_REQUEST,
                "This folder couldn't be read.",
            )));
        };
        total += content.encode_utf16().count();
        if total * 5 > FOLDER_MAX_BYTES * 7 {
            return Err(Box::new(error(
                StatusCode::BAD_REQUEST,
                "This folder is larger than 4 MB.",
            )));
        }
    }
    if paired {
        return Err(Box::new(paired_refusal()));
    }
    let mut document = Vec::with_capacity(raw.get().len() + 10);
    document.extend_from_slice(b"{\"files\":");
    document.extend_from_slice(raw.get().as_bytes());
    document.push(b'}');
    Ok(Source::Files(document))
}

fn paired_refusal() -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(json!({ "error": "Choose a folder on your computer." })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn refusal(body: &str, paired: bool) -> (StatusCode, String) {
        let response = classify(body.as_bytes(), paired).expect_err("refused");
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        (status, value["error"].as_str().unwrap().to_owned())
    }

    #[tokio::test]
    async fn refuses_in_node_words() {
        let pick = (StatusCode::BAD_REQUEST, PICK.to_owned());
        for body in [
            "",
            "{}",
            "[]",
            "\"x\"",
            "null",
            "{\"url\":\"a\",\"path\":\"/a\"}",
            "{\"url\":\"  \"}",
            "{\"url\":7}",
            "{\"path\":null}",
            "{\"files\":[]}",
            "{\"files\":null}",
            "{\"files\":\"x\"}",
        ] {
            assert_eq!(refusal(body, false).await, pick, "{body}");
        }
        assert_eq!(
            refusal("{not json", false).await,
            (StatusCode::BAD_REQUEST, "invalid JSON body".into())
        );
        assert_eq!(
            refusal("{\"path\":\"relative/x\"}", false).await,
            (
                StatusCode::BAD_REQUEST,
                "Choose a folder on this computer.".into()
            )
        );
        assert_eq!(
            refusal("{\"files\":{\"bot.md\":3}}", false).await,
            (
                StatusCode::BAD_REQUEST,
                "This folder couldn't be read.".into()
            )
        );
        assert_eq!(
            refusal("{\"library\":\"Bad Slug\"}", false).await,
            (
                StatusCode::BAD_REQUEST,
                "Choose a template from the team's library.".into()
            )
        );
        assert_eq!(
            refusal("{\"library\":\"crew-1\"}", true).await,
            (StatusCode::NOT_FOUND, NO_LIBRARY.into())
        );
        for body in ["{\"path\":\"/tmp\"}", "{\"files\":{}}"] {
            assert_eq!(
                refusal(body, true).await,
                (
                    StatusCode::FORBIDDEN,
                    "Choose a folder on your computer.".into()
                )
            );
        }
        let big = format!(
            "{{\"files\":{{\"a\":\"{}\"}}}}",
            "x".repeat(FOLDER_MAX_BYTES * 7 / 5 + 1)
        );
        assert_eq!(
            refusal(&big, false).await,
            (
                StatusCode::BAD_REQUEST,
                "This folder is larger than 4 MB.".into()
            )
        );
    }

    #[test]
    fn hands_over_files_and_paths() {
        assert_eq!(
            classify(b"{\"files\":{\"bot.md\":\"x\"},\"extra\":1}", false).ok(),
            Some(Source::Files(b"{\"files\":{\"bot.md\":\"x\"}}".to_vec()))
        );
        assert_eq!(
            classify(b"{\"path\":\"/tmp/crew\",\"extra\":true}", false).ok(),
            Some(Source::Path(PathBuf::from("/tmp/crew")))
        );
        assert!(classify(b"{\"$serde_json::private::RawValue\":\"{}\"}", false).is_err());
    }
}
