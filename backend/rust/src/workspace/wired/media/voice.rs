//! The voice routes of pinned Node's `server/routes/tts.ts` this backend serves: `POST /api/tts/prepare`,
//! `POST /api/tts/speak` and `GET /api/tts/voices` where Node asks no provider for the list. Adding a shared voice,
//! transcribing and voice memos answer 501.
use super::{Media, answer, body_json, config, env, error, not_served};
use axum::body::Body;
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use omb_backend::routines::js_to_string;
use omb_backend::speech::{Spoken, Voices, list_voices, speak, voice_ready};
use omb_backend::speech_text::voice_utterances;
use omb_backend::template_privacy::redact_credentials;
use serde_json::{Value, json};

/// Node's `readBody` limit.
const BODY_MAX: usize = 1_000_000;
/// A hard ceiling, so a local request cannot turn the voice account into an unbounded billable job.
const SPOKEN_MAX: usize = 500;

/// `String(body.text ?? "")`.
fn text_of(body: &Value) -> String {
    match &body["text"] {
        Value::Null => String::new(),
        text => js_to_string(text),
    }
}

/// `typeof body.voiceId === "string" ? body.voiceId : undefined`.
fn voice_of(body: &Value) -> Option<&str> {
    body["voiceId"].as_str()
}

pub(super) async fn serve(media: &Media, method: &Method, path: &str, body: Body) -> Response {
    match (method.as_str(), path) {
        ("POST", "/api/tts/prepare") => {
            let asked = match body_json(body, BODY_MAX).await {
                Ok(asked) => asked,
                Err(response) => return *response,
            };
            let Some(settings) = config(media).await else {
                return error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Settings could not be read",
                );
            };
            prepare(&settings, &env, &asked)
        }
        ("POST", "/api/tts/speak") => {
            let asked = match body_json(body, BODY_MAX).await {
                Ok(asked) => asked,
                Err(response) => return *response,
            };
            let text = text_of(&asked);
            let text = omb_backend::js_data::trim(&text);
            if text.is_empty() {
                return error(StatusCode::BAD_REQUEST, "text required");
            }
            if text.encode_utf16().count() > SPOKEN_MAX {
                return answer(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    json!({
                        "error": "voice utterances are limited to 500 characters",
                        "errorKey": "serverError.voice.utteranceTooLong",
                    }),
                );
            }
            let Some(settings) = config(media).await else {
                return error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Settings could not be read",
                );
            };
            spoken(speak(&settings, &env, text, voice_of(&asked)).await)
        }
        ("GET", "/api/tts/voices") => {
            let Some(settings) = config(media).await else {
                return error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Settings could not be read",
                );
            };
            match list_voices(&settings, &env) {
                Voices::List(voices) => answer(StatusCode::OK, json!({ "voices": voices })),
                Voices::NotServed(what) => not_served(what),
            }
        }
        ("POST", "/api/tts/voices/add") => not_served("adding a shared voice"),
        ("POST", "/api/tts/transcribe") | ("GET" | "POST", "/api/tts/voice-memo") => {
            not_served("hearing speech")
        }
        _ => error(StatusCode::NOT_FOUND, &format!("no route: {method} {path}")),
    }
}

/// Replies speak while they are still being written, from text no stored message has scrubbed yet: secrets are masked
/// here. The first block is short so the first sound comes soon.
fn prepare(settings: &Value, env: &impl Fn(&str) -> Option<String>, asked: &Value) -> Response {
    let text = redact_credentials(&text_of(asked), &[]);
    answer(
        StatusCode::OK,
        json!({
            "ready": voice_ready(settings, env, voice_of(asked)),
            "utterances": voice_utterances(&text),
        }),
    )
}

fn spoken(result: Spoken) -> Response {
    match result {
        Spoken::Audio(audio) => {
            let length = audio.bytes.len();
            let mut response = (StatusCode::OK, audio.bytes).into_response();
            let headers = response.headers_mut();
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(audio.mime));
            headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
            headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            response
        }
        Spoken::Failed {
            status,
            error: text,
        } => error(
            StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
            &text,
        ),
        Spoken::NotServed(what) => not_served(what),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_of(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        }
    }

    async fn said(response: Response) -> (StatusCode, Value) {
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    #[tokio::test]
    async fn prepare_masks_secrets_and_splits_the_reply() {
        let asked = json!({
            "text": "The key is sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789. Done now, all good.",
            "voiceId": "Kore",
        });
        let settings = json!({ "tts": { "provider": "gemini", "geminiKey": "g-key-123456" } });
        let (status, body) = said(prepare(&settings, &env_of(&[]), &asked)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["ready"], true);
        let spoken = body["utterances"].as_array().unwrap();
        assert!(!spoken.is_empty());
        let joined: Vec<_> = spoken.iter().filter_map(Value::as_str).collect();
        assert!(!joined.join(" ").contains("abcdefghijklmnop"), "{joined:?}");
        let (_, body) = said(prepare(
            &settings,
            &env_of(&[]),
            &json!({ "voiceId": "Nobody" }),
        ))
        .await;
        assert_eq!(body, json!({ "ready": false, "utterances": [] }));
    }

    #[test]
    fn text_and_voice_are_read_as_node_reads_them() {
        assert_eq!(text_of(&json!({})), "");
        assert_eq!(text_of(&json!({ "text": null })), "");
        assert_eq!(text_of(&json!({ "text": 5 })), "5");
        assert_eq!(text_of(&json!({ "text": ["a", "b"] })), "a,b");
        assert_eq!(text_of(&json!({ "text": { "a": 1 } })), "[object Object]");
        assert_eq!(voice_of(&json!({ "voiceId": 3 })), None);
        assert_eq!(voice_of(&json!({ "voiceId": "v" })), Some("v"));
    }

    #[test]
    fn a_voice_is_ready_only_with_its_key_and_a_voice() {
        let ready =
            |settings: Value, env: &'static [(&'static str, &'static str)], voice: Option<&str>| {
                voice_ready(&settings, &env_of(env), voice)
            };
        assert!(!ready(json!({}), &[], Some("v")));
        assert!(ready(json!({ "tts": { "key": "k" } }), &[], Some("v")));
        assert!(!ready(json!({ "tts": { "key": "k" } }), &[], None));
        assert!(ready(
            json!({ "tts": { "key": "k", "voice": "v" } }),
            &[],
            None
        ));
        assert!(!ready(
            json!({ "tts": { "key": "k", "voice": "v" } }),
            &[("OMB_TTS_KEY", "")],
            None
        ));
        assert!(ready(
            json!({ "tts": {} }),
            &[("OMB_TTS_KEY", "k"), ("OMB_TTS_DEFAULT_VOICE", " preset ")],
            None
        ));
        assert!(ready(
            json!({}),
            &[
                ("OMB_CLOUD_VOICE_URL", "https://relay/v1/"),
                ("OMB_CLOUD_VOICE_TOKEN", "t")
            ],
            Some("v")
        ));
        assert!(!ready(
            json!({}),
            &[("OMB_CLOUD_VOICE_URL", " "), ("OMB_CLOUD_VOICE_TOKEN", "t")],
            Some("v")
        ));
        let deepseek = json!({ "tts": { "provider": "deepseek", "voice": "tide" }, "deepseek": { "key": "d" } });
        assert!(ready(deepseek.clone(), &[], None));
        assert!(ready(deepseek.clone(), &[], Some("Kore")));
        assert!(ready(deepseek.clone(), &[], Some("stella")));
        let unvoiced = json!({ "tts": { "provider": "deepseek", "voice": "Kore" }, "deepseek": { "key": "d" } });
        assert!(!ready(unvoiced, &[], Some("Kore")));
        let gemini = json!({ "tts": { "provider": "gemini", "geminiKey": "g" } });
        assert!(ready(gemini.clone(), &[], Some("Puck")));
        assert!(!ready(gemini.clone(), &[], Some("puck")));
        assert!(!ready(
            json!({ "tts": { "provider": "gemini" } }),
            &[],
            Some("Puck")
        ));
        let fish = json!({ "tts": { "provider": "fish", "voice": "v", "fishKey": " " }, "live": { "keyFor": "fish", "key": "f" } });
        assert!(ready(fish, &[], None));
        let fish = json!({ "tts": { "provider": "fish", "voice": "v" }, "live": { "keyFor": "openai", "key": "f" } });
        assert!(!ready(fish, &[], None));
        let chatterbox =
            json!({ "tts": { "provider": "chatterbox", "voice": "v", "baseUrl": "  " } });
        assert!(!ready(chatterbox, &[], None));
        assert!(ready(
            json!({ "tts": { "provider": "openai", "voice": "v" }, "openai": { "key": "o" } }),
            &[],
            None
        ));
        assert!(ready(
            json!({ "tts": { "provider": "xai" }, "xai": { "key": "x" } }),
            &[],
            Some("v")
        ));
        assert!(ready(
            json!({ "tts": { "provider": "cartesia", "cartesiaKey": "c" } }),
            &[],
            Some("v")
        ));
        assert_eq!(
            ready(json!({ "tts": { "provider": "system" } }), &[], Some("v")),
            cfg!(any(target_os = "macos", target_os = "windows"))
        );
    }

    #[test]
    fn the_voice_list_is_served_only_where_node_asks_no_provider() {
        let list = |settings: Value| match list_voices(&settings, &env_of(&[])) {
            Voices::List(voices) => Some(voices),
            Voices::NotServed(_) => None,
        };
        assert_eq!(list(json!({})), Some(Vec::new()));
        assert_eq!(list(json!({ "tts": { "key": "k" } })), None);
        assert_eq!(
            list(json!({ "tts": { "provider": "fish" } })),
            Some(Vec::new())
        );
        let openai =
            list(json!({ "tts": { "provider": "openai" }, "openai": { "key": "o" } })).unwrap();
        assert_eq!(openai.len(), 10);
        assert_eq!(openai[0], json!({ "id": "alloy", "label": "Alloy" }));
        assert_eq!(
            list(json!({ "tts": { "provider": "deepseek" }, "deepseek": { "key": "d" } })),
            Some(vec![
                json!({ "id": "stella", "label": "Stella (female)" }),
                json!({ "id": "tide", "label": "Tide (male)" })
            ])
        );
        let gemini = list(json!({ "tts": { "provider": "gemini", "geminiKey": "g" } })).unwrap();
        assert_eq!(
            (gemini.len(), gemini[3].clone()),
            (30, json!({ "id": "Kore", "label": "Kore" }))
        );
        assert_eq!(
            list(json!({ "tts": { "provider": "gemini" } })),
            Some(Vec::new())
        );
        assert_eq!(
            list(json!({ "tts": { "provider": "xai" }, "xai": { "key": "x" } })),
            None
        );
    }

    #[tokio::test]
    async fn speaking_refuses_empty_and_long_text_before_any_voice_is_asked() {
        assert_eq!(text_of(&json!({ "text": "   " })).trim(), "");
        let long = "é".repeat(501);
        assert!(long.encode_utf16().count() > SPOKEN_MAX);
        let (status, body) = said(spoken(Spoken::NotServed("this voice provider"))).await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
        assert!(
            body["error"]
                .as_str()
                .unwrap()
                .contains("this voice provider")
        );
        let (status, body) = said(spoken(Spoken::Failed {
            status: 409,
            error: "Pick a voice in the agent profile.".into(),
        }))
        .await;
        assert_eq!(
            (status, body),
            (
                StatusCode::CONFLICT,
                json!({ "error": "Pick a voice in the agent profile." })
            )
        );
        let response = spoken(Spoken::Audio(omb_backend::speech::Audio {
            bytes: vec![1, 2, 3],
            mime: "audio/mpeg",
        }));
        assert_eq!(response.headers()[header::CONTENT_TYPE], "audio/mpeg");
        assert_eq!(response.headers()[header::CONTENT_LENGTH], "3");
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    }
}
