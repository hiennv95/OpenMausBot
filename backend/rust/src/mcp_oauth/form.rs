//! The token requests a sign-in makes (pinned Node server/mcp-oauth-form.ts): a form POST with the app's proof, and the
//! tokens out of its answer. An https endpoint is verified against the Mozilla roots Node bundles (`webpki-roots`).
//!
//! Security invariant: the form and the Basic credentials go only to the endpoint the record names, and only when
//! `allowed_endpoint` accepts it. A redirect is an error, as Node's `redirect: "error"`.
use super::{Tokens, allowed_endpoint, now_ms};
use crate::json_input;
use axum::body::Body;
use base64::Engine;
use futures_util::StreamExt;
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use serde_json::{Map, Value};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{ClientConfig, RootCertStore, crypto};

const REQUEST_WITHIN: Duration = Duration::from_secs(10);
const MAX_TOKEN_RESPONSE_BYTES: usize = 256 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    None,
    Post,
    Basic,
}

#[derive(Clone, PartialEq, Eq)]
pub struct ClientAuth {
    pub id: String,
    pub secret: Option<String>,
    pub method: Method,
}

impl std::fmt::Debug for ClientAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientAuth")
            .field("id", &self.id)
            .field("secret", &self.secret.as_ref().map(|_| "<held>"))
            .field("method", &self.method)
            .finish()
    }
}

pub struct Answer {
    pub status: u16,
    pub body: Map<String, Value>,
    pub retry_after: Option<String>,
    pub too_large: bool,
    pub unreadable: bool,
}

impl std::fmt::Debug for Answer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Answer")
            .field("status", &self.status)
            .field("error", &self.error())
            .finish_non_exhaustive()
    }
}

impl Answer {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn error(&self) -> Option<&str> {
        self.body.get("error").and_then(Value::as_str)
    }
}

/// Why no answer came. `NeverSent`: the connection never opened, so nothing was presented (Node's `neverSent`).
#[derive(Debug, PartialEq, Eq)]
pub enum Failed {
    NeverSent,
    Lost,
}

/// `URLSearchParams` text of one value, as RFC 6749 section 2.3.1 wants Basic credentials encoded.
fn form_encoded(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

/// The fields and headers `postForm` sends.
pub fn request_parts(
    form: &[(&str, &str)],
    client: Option<&ClientAuth>,
) -> (String, Option<String>) {
    let mut fields: Vec<(String, String)> = form
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect();
    let mut authorization = None;
    match client {
        Some(ClientAuth {
            id,
            secret: Some(secret),
            method: Method::Basic,
        }) => {
            let pair = format!("{}:{}", form_encoded(id), form_encoded(secret));
            authorization = Some(format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode(pair)
            ));
        }
        Some(client) => {
            set(&mut fields, "client_id", &client.id);
            if let (Method::Post, Some(secret)) = (client.method, &client.secret) {
                set(&mut fields, "client_secret", secret);
            }
        }
        None => {}
    }
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(fields.iter())
        .finish();
    (body, authorization)
}

fn set(fields: &mut Vec<(String, String)>, key: &str, value: &str) {
    match fields.iter_mut().find(|(name, _)| name == key) {
        Some(field) => field.1 = value.to_owned(),
        None => fields.push((key.to_owned(), value.to_owned())),
    }
}

/// `readBoundedJson`: an answer whose body is too large or could not be read is told apart from one that issued nothing.
pub fn read_body(
    declared: Option<u64>,
    body: Result<Vec<u8>, BodyFault>,
) -> (Map<String, Value>, bool, bool) {
    if declared.is_some_and(|length| length > MAX_TOKEN_RESPONSE_BYTES as u64) {
        return (Map::new(), true, false);
    }
    let bytes = match body {
        Ok(bytes) => bytes,
        Err(BodyFault::TooLarge) => return (Map::new(), true, false),
        Err(BodyFault::Lost) => return (Map::new(), false, true),
    };
    let text = String::from_utf8_lossy(&bytes);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    match json_input::from_str::<Value>(text) {
        Ok(Value::Object(body)) => (body, false, false),
        Ok(_) => (Map::new(), false, false),
        Err(_) => (Map::new(), false, true),
    }
}

pub enum BodyFault {
    TooLarge,
    Lost,
}

pub async fn post_form(
    endpoint: &str,
    form: &[(&str, &str)],
    client: Option<&ClientAuth>,
) -> Result<Answer, Failed> {
    if !allowed_endpoint(endpoint) {
        return Err(Failed::NeverSent);
    }
    let url = url::Url::parse(endpoint).map_err(|_| Failed::NeverSent)?;
    let tls = url.scheme() == "https";
    let host = url.host_str().ok_or(Failed::NeverSent)?.to_owned();
    let port = url.port_or_known_default().ok_or(Failed::NeverSent)?;
    let header_host = match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.clone(),
    };
    let target = match url.query() {
        Some(query) => format!("{}?{query}", url.path()),
        None => url.path().to_owned(),
    };
    let (body, authorization) = request_parts(form, client);
    let mut request = hyper::Request::post(target)
        .header("host", header_host)
        .header("content-type", "application/x-www-form-urlencoded")
        .header("accept", "application/json")
        .header("connection", "close");
    if let Some(authorization) = authorization {
        request = request.header("authorization", authorization);
    }
    let request = request
        .body(Body::from(body))
        .map_err(|_| Failed::NeverSent)?;
    let bare = host.trim_matches(['[', ']']).to_owned();
    let exchange = async move {
        let stream = TcpStream::connect((bare.as_str(), port))
            .await
            .map_err(|_| Failed::NeverSent)?;
        if tls {
            let name = ServerName::try_from(bare).map_err(|_| Failed::Lost)?;
            let secured = mozilla()
                .ok_or(Failed::Lost)?
                .connect(name, stream)
                .await
                .map_err(|_| Failed::Lost)?;
            talk(secured, request).await
        } else {
            talk(stream, request).await
        }
    };
    tokio::time::timeout(REQUEST_WITHIN, exchange)
        .await
        .map_err(|_| Failed::Lost)?
}

fn mozilla() -> Option<&'static TlsConnector> {
    static TLS: OnceLock<Option<TlsConnector>> = OnceLock::new();
    TLS.get_or_init(|| {
        let mut roots = RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        // rustls 0.23.49 deprecates the ring provider's `default_provider` because it has no post-quantum key
        // exchange; ring is the provider this build carries, and aws-lc is not built.
        #[allow(deprecated)]
        let provider = Arc::new(crypto::ring::default_provider());
        let config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .ok()?
            .with_root_certificates(roots)
            .with_no_client_auth();
        Some(TlsConnector::from(Arc::new(config)))
    })
    .as_ref()
}

async fn talk<S>(stream: S, request: hyper::Request<Body>) -> Result<Answer, Failed>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|_| Failed::Lost)?;
    let reading = async {
        let response = sender
            .send_request(request)
            .await
            .map_err(|_| Failed::Lost)?;
        let status = response.status().as_u16();
        if (300..400).contains(&status) {
            return Err(Failed::Lost);
        }
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
        };
        let retry_after = header("retry-after");
        let declared =
            header("content-length").and_then(|length| length.trim().parse::<u64>().ok());
        let body = if declared.is_some_and(|length| length > MAX_TOKEN_RESPONSE_BYTES as u64) {
            Ok(Vec::new())
        } else {
            let mut stream = Body::new(response.into_body()).into_data_stream();
            let mut bytes = Vec::new();
            let mut fault = None;
            while let Some(chunk) = stream.next().await {
                match chunk {
                    Ok(chunk) => {
                        bytes.extend_from_slice(&chunk);
                        if bytes.len() > MAX_TOKEN_RESPONSE_BYTES {
                            fault = Some(BodyFault::TooLarge);
                            break;
                        }
                    }
                    Err(_) => {
                        fault = Some(BodyFault::Lost);
                        break;
                    }
                }
            }
            fault.map_or(Ok(bytes), Err)
        };
        let (body, too_large, unreadable) = read_body(declared, body);
        Ok(Answer {
            status,
            body,
            retry_after,
            too_large,
            unreadable,
        })
    };
    tokio::pin!(connection);
    tokio::pin!(reading);
    tokio::select! {
        biased;
        answer = &mut reading => answer,
        _ = &mut connection => reading.await,
    }
}

/// `tokensFrom`. `carry_scope`: an answer that names no scope keeps the earlier ones, for the Google sign-in only.
pub fn tokens_from(
    body: &Map<String, Value>,
    previous: Option<&Tokens>,
    carry_scope: bool,
) -> Option<Tokens> {
    let access = body
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|access| !access.is_empty())?;
    let refresh = body
        .get("refresh_token")
        .and_then(Value::as_str)
        .filter(|refresh| !refresh.is_empty())
        .map(str::to_owned)
        .or_else(|| previous.and_then(|tokens| tokens.refresh.clone()));
    let expires_at = body
        .get("expires_in")
        .and_then(Value::as_f64)
        .filter(|seconds| *seconds > 0.0)
        .map(|seconds| now_ms() + seconds * 1000.0);
    let scope = match body.get("scope") {
        Some(Value::String(scope)) => Some(scope.clone()),
        _ if carry_scope => previous.and_then(|tokens| tokens.scope.clone()),
        _ => None,
    };
    Some(Tokens {
        access: access.to_owned(),
        refresh,
        expires_at,
        scope,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn object(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn basic_credentials_are_form_encoded_first() {
        let client = ClientAuth {
            id: "a b".into(),
            secret: Some("s:+/".into()),
            method: Method::Basic,
        };
        let (body, authorization) = request_parts(
            &[("grant_type", "refresh_token"), ("refresh_token", "r t")],
            Some(&client),
        );
        assert_eq!(body, "grant_type=refresh_token&refresh_token=r+t");
        let encoded = base64::engine::general_purpose::STANDARD.encode("a+b:s%3A%2B%2F");
        assert_eq!(authorization, Some(format!("Basic {encoded}")));
    }

    #[test]
    fn a_post_client_sends_its_id_and_secret_in_the_form() {
        let client = ClientAuth {
            id: "c".into(),
            secret: Some("s".into()),
            method: Method::Post,
        };
        assert_eq!(
            request_parts(&[("token", "t")], Some(&client)),
            ("token=t&client_id=c&client_secret=s".into(), None)
        );
        let public = ClientAuth {
            id: "c".into(),
            secret: None,
            method: Method::None,
        };
        assert_eq!(
            request_parts(&[("token", "t")], Some(&public)),
            ("token=t&client_id=c".into(), None)
        );
        assert_eq!(
            request_parts(&[("token", "t")], None),
            ("token=t".into(), None)
        );
    }

    #[test]
    fn answers_are_read_as_node_reads_them() {
        assert_eq!(
            read_body(None, Ok(b"\xef\xbb\xbf{\"a\":1}".to_vec())),
            (object(json!({ "a": 1 })), false, false)
        );
        assert_eq!(
            read_body(None, Ok(b"[1]".to_vec())),
            (Map::new(), false, false)
        );
        assert_eq!(
            read_body(None, Ok(b"not json".to_vec())),
            (Map::new(), false, true)
        );
        assert_eq!(
            read_body(Some(300_000), Ok(Vec::new())),
            (Map::new(), true, false)
        );
        assert_eq!(
            read_body(None, Err(BodyFault::TooLarge)),
            (Map::new(), true, false)
        );
        assert_eq!(
            read_body(None, Err(BodyFault::Lost)),
            (Map::new(), false, true)
        );
        assert!(
            read_body(
                None,
                Ok(br#"{"$serde_json::private::RawValue":"{}"}"#.to_vec())
            )
            .2
        );
    }

    #[test]
    fn tokens_keep_the_earlier_refresh_token() {
        let previous = Tokens {
            access: "old".into(),
            refresh: Some("r".into()),
            expires_at: None,
            scope: Some("a".into()),
        };
        let next = tokens_from(
            &object(json!({ "access_token": "new", "expires_in": 60 })),
            Some(&previous),
            false,
        )
        .unwrap();
        assert_eq!(
            (next.access.as_str(), next.refresh.as_deref(), next.scope),
            ("new", Some("r"), None)
        );
        assert!(next.expires_at.unwrap() > now_ms());
        let carried = tokens_from(
            &object(json!({ "access_token": "new" })),
            Some(&previous),
            true,
        )
        .unwrap();
        assert_eq!(carried.scope.as_deref(), Some("a"));
        assert_eq!(
            tokens_from(&object(json!({ "access_token": "" })), None, false),
            None
        );
        assert_eq!(
            tokens_from(
                &object(json!({ "access_token": "x", "expires_in": 0 })),
                None,
                false
            )
            .unwrap()
            .expires_at,
            None
        );
    }

    #[tokio::test]
    async fn an_endpoint_off_this_computer_over_http_is_never_asked() {
        assert_eq!(
            post_form("http://auth.example.com/token", &[], None)
                .await
                .unwrap_err(),
            Failed::NeverSent
        );
    }
}
