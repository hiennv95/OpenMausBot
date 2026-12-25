use crate::companion::{WITHHELD_KEYS, scrub};
use axum::{
    Json,
    body::{Body, Bytes, to_bytes},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::StreamExt;
use serde_json::{Value, json};

/// Pinned Companion (0.1.213) scrubs a JSON reply up to this size whole; it streams larger ones through its scrubber.
const WHOLE_JSON_BODY_BYTES: usize = 32 * 1024 * 1024;
/// Pinned Companion (0.1.213) drops an event stream whose pending event passes this size.
const MAX_SSE_EVENT_BYTES: usize = 4 * 1024 * 1024;

/// Security invariant: a decoded key can equal a withheld name only if the raw text spells it out or holds a
/// `\u` escape, so text with neither cannot carry one.
fn may_hold_withheld(bytes: &[u8]) -> bool {
    WITHHELD_KEYS
        .iter()
        .map(|key| key.as_bytes())
        .chain([b"\\u".as_slice()])
        .any(|needle| bytes.windows(needle.len()).any(|window| window == needle))
}

fn is_json(content_type: &str) -> bool {
    let media = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    media == "application/json" || media.ends_with("+json")
}

fn refusal(message: &'static str) -> Response {
    (StatusCode::BAD_GATEWAY, Json(json!({ "error": message }))).into_response()
}

/// What a paired phone receives of a response: withheld keys never cross, as in pinned Companion's proxy. File bytes
/// and encoded bodies pass untouched.
pub(super) async fn for_phone(response: Response, file_download: bool) -> Response {
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_owned();
    if content_type.contains("text/event-stream") {
        return event_stream(response);
    }
    let encoded = response
        .headers()
        .get(header::CONTENT_ENCODING)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.trim().to_ascii_lowercase())
        .is_some_and(|value| !value.is_empty() && value != "identity");
    if file_download || encoded || !is_json(&content_type) {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let Ok(bytes) = to_bytes(body, WHOLE_JSON_BODY_BYTES).await else {
        return refusal("the response from OpenMausBot was too large");
    };
    if !may_hold_withheld(&bytes) {
        return Response::from_parts(parts, Body::from(bytes));
    }
    let Ok(mut value) = serde_json::from_slice::<Value>(&bytes) else {
        return refusal("the response could not be prepared for this device");
    };
    scrub(&mut value);
    let Ok(text) = serde_json::to_vec(&value) else {
        return refusal("the response could not be prepared for this device");
    };
    parts.headers.remove(header::CONTENT_LENGTH);
    parts.headers.remove(header::TRANSFER_ENCODING);
    Response::from_parts(parts, Body::from(text))
}

fn event_stream(response: Response) -> Response {
    let (mut parts, body) = response.into_parts();
    parts.headers.remove(header::CONTENT_LENGTH);
    parts.headers.remove(header::CONTENT_ENCODING);
    parts.headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    let stream = futures_util::stream::unfold(
        Some((body.into_data_stream(), Events::default())),
        |state| async move {
            let (mut stream, mut events) = state?;
            loop {
                match stream.next().await {
                    None => return None,
                    Some(Err(error)) => return Some((Err(error), None)),
                    Some(Ok(chunk)) => match events.push(&chunk) {
                        Some(out) if out.is_empty() => continue,
                        Some(out) => return Some((Ok(Bytes::from(out)), Some((stream, events)))),
                        None => return None,
                    },
                }
            }
        },
    );
    Response::from_parts(parts, Body::from_stream(stream))
}

#[derive(Default)]
struct Events {
    pending: Vec<u8>,
    scanned: usize,
}

impl Events {
    fn push(&mut self, chunk: &[u8]) -> Option<Vec<u8>> {
        self.pending.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some((index, terminator)) = next_boundary(&self.pending, self.scanned) {
            if index > MAX_SSE_EVENT_BYTES {
                return None;
            }
            out.extend(scrub_event(&self.pending[..index])?);
            out.extend_from_slice(&self.pending[index..index + terminator]);
            self.pending.drain(..index + terminator);
            self.scanned = 0;
        }
        if self.pending.len() > MAX_SSE_EVENT_BYTES {
            return None;
        }
        self.scanned = self.pending.len().saturating_sub(3);
        Some(out)
    }
}

/// Event terminators as pinned Companion (0.1.213) splits them: `\n\n`, `\r\n\r\n` or `\r\r`.
fn next_boundary(text: &[u8], from: usize) -> Option<(usize, usize)> {
    (from..text.len()).find_map(|index| {
        let rest = &text[index..];
        if rest.starts_with(b"\n\n") || rest.starts_with(b"\r\r") {
            Some((index, 2))
        } else if rest.starts_with(b"\r\n\r\n") {
            Some((index, 4))
        } else {
            None
        }
    })
}

/// `None` when a payload that may name a withheld key cannot be read: half-scrubbed text must not reach the phone.
fn scrub_event(event: &[u8]) -> Option<Vec<u8>> {
    if !may_hold_withheld(event) {
        return Some(event.to_vec());
    }
    let eol: &[u8] = if event.windows(2).any(|pair| pair == b"\r\n") {
        b"\r\n"
    } else if event.contains(&b'\r') {
        b"\r"
    } else {
        b"\n"
    };
    let mut out = Vec::with_capacity(event.len());
    for (position, line) in lines(event).enumerate() {
        if position > 0 {
            out.extend_from_slice(eol);
        }
        let Some(payload) = line.strip_prefix(b"data:") else {
            out.extend_from_slice(line);
            continue;
        };
        let raw = payload.trim_ascii_start();
        if raw.is_empty() || !may_hold_withheld(raw) {
            out.extend_from_slice(line);
            continue;
        }
        let mut value = serde_json::from_slice::<Value>(raw).ok()?;
        scrub(&mut value);
        out.extend_from_slice(b"data: ");
        out.extend(serde_json::to_vec(&value).ok()?);
    }
    Some(out)
}

fn lines(event: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut rest = Some(event);
    std::iter::from_fn(move || {
        let text = rest?;
        match text.iter().position(|byte| matches!(byte, b'\r' | b'\n')) {
            None => {
                rest = None;
                Some(text)
            }
            Some(index) => {
                let skip = if text[index..].starts_with(b"\r\n") {
                    2
                } else {
                    1
                };
                rest = Some(&text[index + skip..]);
                Some(&text[..index])
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn json_response(content_type: &str, body: &'static str) -> Response {
        let mut response = Response::new(Body::from(body));
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_str(content_type).unwrap(),
        );
        response
    }

    async fn text(response: Response) -> String {
        String::from_utf8(
            to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn json_replies_lose_withheld_keys_at_any_depth_and_spelling() {
        let body = r#"{"bots":[{"id":"b","resumeCursors":{"x":"y"},"vps":{"sshAlias":"home","vpsAlias":"a"}}],"vpsAliases":["a"],"\u0072esumeCursors":1}"#;
        for content_type in [
            "application/json",
            "application/problem+json; charset=utf-8",
        ] {
            let out = text(for_phone(json_response(content_type, body), false).await).await;
            assert_eq!(out, r#"{"bots":[{"id":"b","vps":{}}]}"#, "{content_type}");
        }
    }

    #[tokio::test]
    async fn replies_without_a_withheld_spelling_pass_byte_for_byte() {
        let body = "{ \"bots\" : [1.0, 2e3] }";
        assert_eq!(
            text(for_phone(json_response("application/json", body), false).await).await,
            body
        );
    }

    #[tokio::test]
    async fn file_bytes_encoded_bodies_and_other_types_pass_untouched() {
        let body = r#"{"resumeCursors":1}"#;
        assert_eq!(
            text(for_phone(json_response("application/json", body), true).await).await,
            body
        );
        assert_eq!(
            text(for_phone(json_response("text/plain", body), false).await).await,
            body
        );
        let mut encoded = json_response("application/json", body);
        encoded
            .headers_mut()
            .insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        assert_eq!(text(for_phone(encoded, false).await).await, body);
    }

    #[tokio::test]
    async fn an_unreadable_json_reply_that_may_name_a_withheld_key_is_refused() {
        let response = for_phone(
            json_response("application/json", r#"{"resumeCursors":"#),
            false,
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    }

    #[test]
    fn events_are_scrubbed_whole_across_chunks_and_line_endings() {
        let mut events = Events::default();
        assert_eq!(
            events
                .push(b": keepalive\n\nid: 7\r\ndata: {\"id\":\"b\",\"resume")
                .unwrap(),
            b": keepalive\n\n"
        );
        assert_eq!(events.push(b"Cursors\":{}}\r\n\r").unwrap(), b"");
        assert_eq!(
            events.push(b"\ndata: plain text\n\n").unwrap(),
            b"id: 7\r\ndata: {\"id\":\"b\"}\r\n\r\ndata: plain text\n\n"
        );
        assert_eq!(
            events
                .push(b"event: bot\rdata:{\"sshAlias\":\"x\",\"n\":1}\r\r")
                .unwrap(),
            b"event: bot\rdata: {\"n\":1}\r\r"
        );
    }

    #[test]
    fn an_event_stream_ends_on_an_oversized_or_unreadable_event() {
        let mut events = Events::default();
        assert!(events.push(&vec![b'x'; MAX_SSE_EVENT_BYTES + 1]).is_none());
        let mut events = Events::default();
        assert!(events.push(b"data: {\"resumeCursors\":\n\n").is_none());
    }
}
