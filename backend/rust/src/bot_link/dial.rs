//! The requests this place makes to a place it asks (pinned Node server/bot-link/dial.ts): who answers at its address, and
//! one exchange. An https address is verified against the Mozilla roots Node bundles (`webpki-roots`): the certificate and
//! the host name are always checked, and nothing turns that off.
//!
//! Security invariant: the sign-in goes in one header of the one request to the address the owner named, never into a
//! log, an error or an answer. A redirect is an error, as Node's `redirect: "error"`. Every request is bounded in time and
//! every answer in size.
use super::units;
use crate::json_input;
use axum::body::{Body, to_bytes};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use serde_json::Value;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{ClientConfig, ConfigBuilder, RootCertStore, WantsVersions, crypto};
use url::Url;

pub const LEVEL_HEADER: &str = "x-omb-bot-link";
pub const PROTOCOL_LEVEL: u8 = 3;
pub const HOLD_MS: u64 = 25_000;
const BACKGROUND_HEADER: &str = "x-omb-background";
const IDENTITY_PATH: &str = "/.well-known/openmausbot/environment";
const SYNC_PATH: &str = "/api/bot-link/sync";
const FILE_PATH: &str = "/api/bot-link/file";
const FILE_WITHIN: Duration = Duration::from_secs(10 * 60);
const IDENTITY_MAX: usize = 64 * 1024;
pub const ANSWER_MAX: usize = 4 * 1024 * 1024;
const CONNECT: Duration = Duration::from_secs(10);
const IDENTITY_WITHIN: Duration = Duration::from_secs(10);

/// The body of a successful GET, for a caller that sends its own credential. Redirects are not followed.
pub async fn get(
    origin: &str,
    request: hyper::http::request::Builder,
    limit: usize,
    within: Duration,
) -> Option<axum::body::Bytes> {
    let reply = call(origin, request, Vec::new(), limit, within)
        .await
        .ok()?;
    (200..300)
        .contains(&reply.status)
        .then(|| reply.body.ok())?
}

/// What a place said it reads, or 1.
pub fn level_of(header: Option<&str>) -> u8 {
    match header.and_then(|value| value.trim().parse::<f64>().ok()) {
        Some(said) if said.fract() == 0.0 && said >= 1.0 => {
            said.min(f64::from(PROTOCOL_LEVEL)) as u8
        }
        _ => 1,
    }
}

struct Reply {
    status: u16,
    level: Option<String>,
    body: Result<axum::body::Bytes, ()>,
}

struct Target {
    host: String,
    port: u16,
    header: String,
    tls: bool,
}

fn target(origin: &str) -> Result<Target, String> {
    let url = Url::parse(origin).map_err(|_| "the address is not one".to_owned())?;
    let tls = match url.scheme() {
        "http" => false,
        "https" => true,
        _ => return Err("the address is neither http nor https".into()),
    };
    let host = url.host_str().ok_or("the address has no host")?.to_owned();
    let port = url.port().unwrap_or(if tls { 443 } else { 80 });
    let header = match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.clone(),
    };
    Ok(Target {
        host: host.trim_matches(['[', ']']).to_owned(),
        port,
        header,
        tls,
    })
}

fn ring() -> Arc<crypto::CryptoProvider> {
    // rustls 0.23.49 deprecates the ring provider's `default_provider` because it has no post-quantum key exchange; ring is
    // the provider this build carries, and aws-lc is not built.
    #[allow(deprecated)]
    Arc::new(crypto::ring::default_provider())
}

fn connector(roots: RootCertStore) -> Result<TlsConnector, String> {
    secured(ClientConfig::builder_with_provider(ring()), roots)
}

fn secured(
    builder: ConfigBuilder<ClientConfig, WantsVersions>,
    roots: RootCertStore,
) -> Result<TlsConnector, String> {
    let config = builder
        .with_safe_default_protocol_versions()
        .map_err(|_| "this server could not set up a secure connection".to_owned())?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(TlsConnector::from(Arc::new(config)))
}

pub(crate) fn mozilla() -> Result<&'static TlsConnector, String> {
    static TLS: OnceLock<Result<TlsConnector, String>> = OnceLock::new();
    TLS.get_or_init(|| {
        let mut roots = RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        connector(roots)
    })
    .as_ref()
    .map_err(Clone::clone)
}

async fn call(
    origin: &str,
    request: hyper::http::request::Builder,
    body: Vec<u8>,
    limit: usize,
    within: Duration,
) -> Result<Reply, String> {
    let wants_tls = target(origin)?.tls;
    let tls = if wants_tls { Some(mozilla()?) } else { None };
    call_via(tls, origin, request, body, limit, within).await
}

async fn call_via(
    tls: Option<&TlsConnector>,
    origin: &str,
    request: hyper::http::request::Builder,
    body: Vec<u8>,
    limit: usize,
    within: Duration,
) -> Result<Reply, String> {
    let at = target(origin)?;
    let exchange = async {
        let connected = tokio::time::timeout(CONNECT, async {
            let stream = TcpStream::connect((at.host.as_str(), at.port))
                .await
                .map_err(|_| "it could not be reached".to_owned())?;
            match tls.filter(|_| at.tls) {
                None if at.tls => {
                    Err("this server could not set up a secure connection".to_owned())
                }
                None => Ok(Connected::Plain(stream)),
                Some(tls) => {
                    let name = ServerName::try_from(at.host.clone())
                        .map_err(|_| "the address is not one".to_owned())?;
                    let secured = tls.connect(name, stream).await.map_err(|_| {
                        "it did not prove who it is, or did not answer securely".to_owned()
                    })?;
                    Ok(Connected::Secure(Box::new(secured)))
                }
            }
        })
        .await
        .map_err(|_| "it did not answer".to_owned())??;
        match connected {
            Connected::Plain(stream) => talk(stream, &at.header, request, body, limit).await,
            Connected::Secure(stream) => talk(*stream, &at.header, request, body, limit).await,
        }
    };
    tokio::time::timeout(within, exchange)
        .await
        .map_err(|_| "it did not answer in time".to_owned())?
}

enum Connected {
    Plain(TcpStream),
    Secure(Box<tokio_rustls::client::TlsStream<TcpStream>>),
}

async fn talk<S>(
    stream: S,
    header: &str,
    request: hyper::http::request::Builder,
    body: Vec<u8>,
    limit: usize,
) -> Result<Reply, String>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|_| "it did not answer".to_owned())?;
    let request = request
        .header("host", header)
        .header("connection", "close")
        .body(Body::from(body))
        .map_err(|_| "the request could not be made".to_owned())?;
    let reading = async {
        let response = sender
            .send_request(request)
            .await
            .map_err(|_| "it did not answer".to_owned())?;
        let status = response.status().as_u16();
        let level = response
            .headers()
            .get(LEVEL_HEADER)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let body = if (200..300).contains(&status) {
            to_bytes(Body::new(response.into_body()), limit)
                .await
                .map_err(|_| ())
        } else {
            Ok(axum::body::Bytes::new())
        };
        Ok::<_, String>(Reply {
            status,
            level,
            body,
        })
    };
    tokio::pin!(connection);
    tokio::pin!(reading);
    tokio::select! {
        biased;
        reply = &mut reading => reply,
        _ = &mut connection => reading.await,
    }
}

/// Who answers at `origin`, by its own word and with no sign-in.
pub async fn identity(origin: &str) -> Result<String, String> {
    let request = hyper::Request::get(IDENTITY_PATH)
        .header("accept", "application/json")
        .header("cache-control", "no-cache")
        .header("pragma", "no-cache");
    let reply = call(origin, request, Vec::new(), IDENTITY_MAX, IDENTITY_WITHIN).await?;
    let said = (200..300)
        .contains(&reply.status)
        .then(|| reply.body.ok())
        .flatten()
        .and_then(|body| json_input::from_slice::<Value>(&body).ok())
        .and_then(|body| body.get("environmentId")?.as_str().map(str::to_owned))
        .filter(|id| !id.is_empty());
    said.ok_or_else(|| "the other place did not say who it is".to_owned())
}

pub struct Answer {
    pub session: String,
    pub frames: Vec<(u64, Value)>,
}

/// The answer to one exchange (Node's `syncAnswer`): `{ session, frames: [{ seq, frame }] }`, strict.
pub fn answer(bytes: &[u8]) -> Option<Answer> {
    let Value::Object(body) = json_input::from_slice::<Value>(bytes).ok()? else {
        return None;
    };
    if body.len() != 2 {
        return None;
    }
    let session = body.get("session")?.as_str()?;
    if !(1..=80).contains(&units(session)) {
        return None;
    }
    let frames = body
        .get("frames")?
        .as_array()
        .filter(|frames| frames.len() <= 2_000)?;
    let mut numbered = Vec::new();
    for entry in frames {
        let entry = entry.as_object()?;
        if !entry.keys().all(|key| key == "seq" || key == "frame") {
            return None;
        }
        let seq = entry.get("seq")?.as_f64()?;
        if seq < 1.0 || seq.fract() != 0.0 || seq > 9_007_199_254_740_991.0 {
            return None;
        }
        numbered.push((
            seq as u64,
            entry.get("frame").cloned().unwrap_or(Value::Null),
        ));
    }
    Some(Answer {
        session: session.to_owned(),
        frames: numbered,
    })
}

pub enum Synced {
    Answer {
        answer: Answer,
        level: u8,
    },
    /// 401 or 403: the sign-in is no longer one the other place knows.
    NeedsPairing,
}

/// One exchange: `body` is `{ fresh, ack, frames, wait }`; the other place may hold it for `hold_ms`.
pub async fn sync(
    origin: &str,
    token: &str,
    body: &Value,
    hold_ms: u64,
    foreground: bool,
) -> Result<Synced, String> {
    let mut request = hyper::Request::post(SYNC_PATH)
        .header("content-type", "application/json")
        .header("accept", "application/json")
        .header("cache-control", "no-cache")
        .header("pragma", "no-cache")
        .header("authorization", format!("Bearer {token}"))
        .header("origin", origin)
        .header(LEVEL_HEADER, PROTOCOL_LEVEL.to_string());
    if !foreground {
        request = request.header(BACKGROUND_HEADER, "1");
    }
    let body = serde_json::to_vec(body).map_err(|_| "the request could not be made".to_owned())?;
    let within = Duration::from_millis(hold_ms + 15_000);
    let reply = call(origin, request, body, ANSWER_MAX, within).await?;
    if reply.status == 401 || reply.status == 403 {
        return Ok(Synced::NeedsPairing);
    }
    if !(200..300).contains(&reply.status) {
        return Err(format!("the other place answered {}", reply.status));
    }
    let bytes = reply
        .body
        .map_err(|()| "its answer was too large or broke off".to_owned())?;
    let answer = answer(&bytes).ok_or("the other place's answer did not parse")?;
    Ok(Synced::Answer {
        answer,
        level: level_of(reply.level.as_deref()),
    })
}

/// A file the other place sent with a hand-off, exactly `bytes` long (Node `dial.ts` `pull`).
pub async fn pull(
    origin: &str,
    token: &str,
    (id, index, name): (&str, usize, &str),
    bytes: usize,
) -> Result<Vec<u8>, String> {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("id", id)
        .append_pair("way", "sent")
        .append_pair("index", &index.to_string())
        .append_pair("name", name)
        .finish();
    let request = hyper::Request::get(format!("{FILE_PATH}?{query}"))
        .header("authorization", format!("Bearer {token}"))
        .header("origin", origin);
    let reply = call(origin, request, Vec::new(), bytes, FILE_WITHIN).await?;
    if !(200..300).contains(&reply.status) {
        return Err(format!("the other place answered {}", reply.status));
    }
    reply
        .body
        .ok()
        .filter(|body| body.len() == bytes)
        .map(|body| body.to_vec())
        .ok_or_else(|| "the file was not the size it was said to be".to_owned())
}

/// Why a file did not cross: the other place will not take it, or it may be asked again.
#[derive(Debug, PartialEq, Eq)]
pub enum FileRefused {
    Gone,
    Later,
}

fn refused_file(status: u16) -> FileRefused {
    if (400..500).contains(&status) && ![401, 403, 408, 429].contains(&status) {
        FileRefused::Gone
    } else {
        FileRefused::Later
    }
}

fn file_query(
    (id, index, name): (&str, usize, &str),
) -> url::form_urlencoded::Serializer<'static, String> {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query
        .append_pair("id", id)
        .append_pair("way", "returned")
        .append_pair("index", &index.to_string())
        .append_pair("name", name);
    query
}

/// Whether the other place already has these bytes of a file a result returns (Node `dial.ts` `holds`).
pub async fn holds(
    origin: &str,
    token: &str,
    file: (&str, usize, &str),
    bytes: u64,
) -> Result<bool, FileRefused> {
    let query = file_query(file)
        .append_pair("probe", "1")
        .append_pair("bytes", &bytes.to_string())
        .finish();
    let request = hyper::Request::get(format!("{FILE_PATH}?{query}"))
        .header("authorization", format!("Bearer {token}"))
        .header("origin", origin);
    let reply = call(
        origin,
        request,
        Vec::new(),
        ANSWER_MAX,
        Duration::from_secs(30),
    )
    .await
    .map_err(|_| FileRefused::Later)?;
    if !(200..300).contains(&reply.status) {
        return Err(refused_file(reply.status));
    }
    reply
        .body
        .ok()
        .and_then(|body| json_input::from_slice::<Value>(&body).ok())
        .map(|body| body["have"] == true)
        .ok_or(FileRefused::Later)
}

pub async fn push(
    origin: &str,
    token: &str,
    file: (&str, usize, &str),
    body: Vec<u8>,
) -> Result<(), FileRefused> {
    let query = file_query(file).finish();
    let request = hyper::Request::put(format!("{FILE_PATH}?{query}"))
        .header("authorization", format!("Bearer {token}"))
        .header("origin", origin)
        .header("content-type", "application/octet-stream");
    let reply = call(origin, request, body, ANSWER_MAX, FILE_WITHIN)
        .await
        .map_err(|_| FileRefused::Later)?;
    (200..300)
        .contains(&reply.status)
        .then_some(())
        .ok_or_else(|| refused_file(reply.status))
}

/// One request that says a link is over. True when the place took it or no longer knows the link.
pub async fn bye(origin: &str, token: &str) -> bool {
    let request = hyper::Request::post(SYNC_PATH)
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {token}"))
        .header("origin", origin)
        .header(BACKGROUND_HEADER, "1");
    let body = br#"{"ack":0,"frames":[{"t":"bye"}],"wait":0}"#.to_vec();
    call(origin, request, body, ANSWER_MAX, Duration::from_secs(5))
        .await
        .is_ok_and(|reply| {
            (200..300).contains(&reply.status) || reply.status == 401 || reply.status == 403
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_answer_is_strict_and_the_address_is_plain_http() {
        let good = json!({"session": "s", "frames": [{"seq": 1, "frame": {"t": "bye"}}]});
        assert!(answer(good.to_string().as_bytes()).is_some());
        for bad in [
            json!({"session": "", "frames": []}),
            json!({"session": "s", "frames": [{"seq": 0, "frame": null}]}),
            json!({"session": "s", "frames": [{"seq": 1.5, "frame": null}]}),
            json!({"session": "s", "frames": [{"seq": 1, "frame": null, "more": 1}]}),
            json!({"session": "s", "frames": [], "more": 1}),
            json!({"session": 1, "frames": []}),
        ] {
            assert!(answer(bad.to_string().as_bytes()).is_none(), "{bad}");
        }
        assert!(answer(b"[]").is_none());
        assert!(target("ftp://x.test").is_err());
        assert_eq!(target("http://[::1]:9").unwrap().host, "::1");
        assert!(target("https://x.test").unwrap().tls);
        assert_eq!(target("https://x.test").unwrap().port, 443);
        assert_eq!(level_of(Some("7")), 3);
        assert_eq!(level_of(Some("x")), 1);
    }

    mod tls {
        use super::super::*;
        use std::path::Path;
        use std::process::Command;
        use std::sync::Mutex;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        use tokio_rustls::TlsAcceptor;
        use tokio_rustls::rustls::pki_types::{
            CertificateDer, PrivateKeyDer, UnixTime, pem::PemObject,
        };
        use tokio_rustls::rustls::time_provider::TimeProvider;
        use tokio_rustls::rustls::{ServerConfig, version};

        fn openssl(dir: &Path, args: &[&str]) {
            let done = Command::new("openssl")
                .args(args)
                .current_dir(dir)
                .output()
                .expect("the system openssl makes the test certificates");
            assert!(done.status.success(), "openssl {args:?}: {done:?}");
        }

        fn authority(dir: &Path, name: &str) {
            openssl(
                dir,
                &[
                    "req",
                    "-x509",
                    "-sha256",
                    "-newkey",
                    "ec",
                    "-pkeyopt",
                    "ec_paramgen_curve:prime256v1",
                    "-pkeyopt",
                    "ec_param_enc:named_curve",
                    "-nodes",
                    "-keyout",
                    &format!("{name}.key"),
                    "-out",
                    &format!("{name}.pem"),
                    "-subj",
                    &format!("/CN={name}"),
                    "-days",
                    "3650",
                    "-addext",
                    "basicConstraints=critical,CA:TRUE",
                    "-addext",
                    "keyUsage=critical,keyCertSign",
                ],
            );
        }

        /// LibreSSL 3.3.6, macOS's own, writes one P-256 key in 256 a byte short, which ring does not read.
        fn readable_key(dir: &Path, name: &str) -> bool {
            let key = PrivateKeyDer::from_pem_file(dir.join(format!("{name}.key"))).unwrap();
            crypto::ring::sign::any_supported_type(&key).is_ok()
        }

        fn leaf(dir: &Path, name: &str, signer: &str, san: &str) {
            loop {
                openssl(
                    dir,
                    &[
                        "req",
                        "-new",
                        "-newkey",
                        "ec",
                        "-pkeyopt",
                        "ec_paramgen_curve:prime256v1",
                        "-pkeyopt",
                        "ec_param_enc:named_curve",
                        "-nodes",
                        "-keyout",
                        &format!("{name}.key"),
                        "-out",
                        &format!("{name}.csr"),
                        "-subj",
                        &format!("/CN={name}"),
                    ],
                );
                if readable_key(dir, name) {
                    break;
                }
            }
            std::fs::write(
                dir.join(format!("{name}.ext")),
                format!(
                    "subjectAltName={san}\nbasicConstraints=CA:FALSE\nextendedKeyUsage=serverAuth\n"
                ),
            )
            .unwrap();
            let mut args = vec![
                "x509",
                "-req",
                "-sha256",
                "-in",
                "",
                "-CA",
                "",
                "-CAkey",
                "",
                "-CAcreateserial",
                "-out",
                "",
                "-extfile",
                "",
            ];
            let (csr, ca, key, out, ext) = (
                format!("{name}.csr"),
                format!("{signer}.pem"),
                format!("{signer}.key"),
                format!("{name}.pem"),
                format!("{name}.ext"),
            );
            args[4] = &csr;
            args[6] = &ca;
            args[8] = &key;
            args[11] = &out;
            args[13] = &ext;
            openssl(dir, &args);
        }

        fn trusted(dir: &Path) -> RootCertStore {
            let mut store = RootCertStore::empty();
            store
                .add(CertificateDer::from_pem_file(dir.join("trusted.pem")).unwrap())
                .unwrap();
            store
        }

        fn roots(dir: &Path) -> TlsConnector {
            connector(trusted(dir)).unwrap()
        }

        #[derive(Debug)]
        struct Clock(Duration);

        impl TimeProvider for Clock {
            fn current_time(&self) -> Option<UnixTime> {
                Some(UnixTime::since_unix_epoch(self.0))
            }
        }

        fn roots_at(dir: &Path, since_epoch: Duration) -> TlsConnector {
            let builder = ClientConfig::builder_with_details(ring(), Arc::new(Clock(since_epoch)));
            secured(builder, trusted(dir)).unwrap()
        }

        fn years_from_now(years: u64) -> Duration {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap();
            now + Duration::from_secs(years * 365 * 86_400)
        }

        fn acceptor(dir: &Path, name: &str) -> TlsAcceptor {
            let chain = CertificateDer::pem_file_iter(dir.join(format!("{name}.pem")))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            let key = PrivateKeyDer::from_pem_file(dir.join(format!("{name}.key"))).unwrap();
            #[allow(deprecated)]
            let provider = crypto::ring::default_provider();
            let config = ServerConfig::builder_with_provider(Arc::new(provider))
                .with_protocol_versions(&[&version::TLS13, &version::TLS12])
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(chain, key)
                .unwrap();
            TlsAcceptor::from(Arc::new(config))
        }

        struct Far {
            origin: String,
            seen: Arc<Mutex<Vec<u8>>>,
        }

        impl Far {
            fn saw(&self, text: &str) -> bool {
                String::from_utf8_lossy(&self.seen.lock().unwrap()).contains(text)
            }
            fn nothing(&self) -> bool {
                self.seen.lock().unwrap().is_empty()
            }
        }

        async fn far(tls: Option<TlsAcceptor>, silent: bool) -> Far {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let origin = format!(
                "https://127.0.0.1:{}",
                listener.local_addr().unwrap().port()
            );
            let seen = Arc::new(Mutex::new(Vec::new()));
            let heard = seen.clone();
            tokio::spawn(async move {
                let mut held = Vec::new();
                loop {
                    let Ok((stream, _)) = listener.accept().await else {
                        return;
                    };
                    if silent {
                        held.push(stream);
                        continue;
                    }
                    let heard = heard.clone();
                    let tls = tls.clone();
                    tokio::spawn(async move {
                        match tls {
                            Some(tls) => {
                                let Ok(stream) = tls.accept(stream).await else {
                                    return;
                                };
                                answer_on(stream, heard).await;
                            }
                            None => answer_on(stream, heard).await,
                        }
                    });
                }
            });
            Far { origin, seen }
        }

        async fn answer_on<S: AsyncRead + AsyncWrite + Unpin>(
            mut stream: S,
            heard: Arc<Mutex<Vec<u8>>>,
        ) {
            let mut got = Vec::new();
            let mut chunk = [0u8; 4096];
            while !got.windows(4).any(|window| window == b"\r\n\r\n") {
                match stream.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(count) => got.extend_from_slice(&chunk[..count]),
                }
            }
            heard.lock().unwrap().extend_from_slice(&got);
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}")
                .await;
            let _ = stream.shutdown().await;
        }

        async fn ask(tls: &TlsConnector, far: &Far) -> Result<Reply, String> {
            let request =
                hyper::Request::post(SYNC_PATH).header("authorization", "Bearer secret-sign-in");
            call_via(
                Some(tls),
                &far.origin,
                request,
                b"{}".to_vec(),
                1024,
                Duration::from_secs(20),
            )
            .await
        }

        fn made() -> tempfile::TempDir {
            let dir = tempfile::tempdir().unwrap();
            authority(dir.path(), "trusted");
            authority(dir.path(), "stranger");
            leaf(dir.path(), "good", "trusted", "IP:127.0.0.1");
            leaf(dir.path(), "selfmade", "stranger", "IP:127.0.0.1");
            leaf(dir.path(), "wrongname", "trusted", "DNS:other.test");
            dir
        }

        #[tokio::test]
        async fn a_certificate_that_is_right_is_answered_and_every_other_gets_no_sign_in() {
            let dir = made();
            let tls = roots(dir.path());
            let good = far(Some(acceptor(dir.path(), "good")), false).await;
            let reply = ask(&tls, &good).await.unwrap();
            assert_eq!(reply.status, 200);
            assert!(good.saw("Bearer secret-sign-in"));
            for name in ["selfmade", "wrongname"] {
                let bad = far(Some(acceptor(dir.path(), name)), false).await;
                assert!(ask(&tls, &bad).await.is_err(), "{name}");
                assert!(
                    bad.nothing(),
                    "{name}: the sign-in went to a place that did not prove who it is"
                );
            }
        }

        #[tokio::test]
        async fn a_certificate_past_its_date_gets_no_sign_in() {
            let dir = made();
            let far = far(Some(acceptor(dir.path(), "good")), false).await;
            let early = roots_at(dir.path(), years_from_now(0));
            assert_eq!(ask(&early, &far).await.unwrap().status, 200);
            let late = roots_at(dir.path(), years_from_now(11));
            assert!(ask(&late, &far).await.is_err());
            assert!(
                far.saw("Bearer secret-sign-in"),
                "only the first, on time, was answered"
            );
            far.seen.lock().unwrap().clear();
            assert!(ask(&late, &far).await.is_err());
            assert!(far.nothing());
        }

        #[tokio::test]
        async fn plain_http_on_the_secure_port_gets_no_sign_in() {
            let dir = made();
            let tls = roots(dir.path());
            let plain = far(None, false).await;
            assert!(ask(&tls, &plain).await.is_err());
            assert!(!plain.saw("secret-sign-in"));
        }

        #[tokio::test(start_paused = true)]
        async fn a_handshake_that_never_finishes_ends_and_sends_nothing() {
            let dir = made();
            let tls = roots(dir.path());
            let stalled = far(None, true).await;
            assert!(ask(&tls, &stalled).await.is_err());
            assert!(stalled.nothing());
        }

        #[tokio::test]
        async fn an_address_is_never_asked_over_plain_http_when_it_says_https() {
            let request =
                hyper::Request::post(SYNC_PATH).header("authorization", "Bearer secret-sign-in");
            let none = call_via(
                None,
                "https://127.0.0.1:9",
                request,
                Vec::new(),
                1024,
                Duration::from_secs(5),
            )
            .await;
            assert!(none.is_err());
        }
    }
}
