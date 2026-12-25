use axum::http::{HeaderMap, StatusCode, Uri, header, uri::Authority};
use serde::Deserialize;
use std::io::{self, BufRead, BufReader, Read};
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock, RwLock};
use subtle::ConstantTimeEq;
use uuid::Uuid;

const PROXY_HEADERS: &[&str] = &[
    "x-forwarded-for",
    "x-forwarded-proto",
    "x-forwarded-host",
    "forwarded",
    "x-real-ip",
    "cf-connecting-ip",
    "true-client-ip",
    "x-client-ip",
];

/// A request that came through a proxy, as pinned Node's `isProxied` reads its headers.
pub(super) fn proxied(headers: &HeaderMap) -> bool {
    PROXY_HEADERS.iter().any(|&name| headers.contains_key(name))
}

type Token = [u8; 43];

struct Capabilities {
    owner: Token,
    companion: Option<Token>,
}

fn parse_token(value: String) -> Option<Token> {
    let token: Token = value.into_bytes().try_into().ok()?;
    token
        .iter()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        .then_some(token)
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum ParentMessage {
    #[serde(rename = "openmausbot:desktop-mutation-token")]
    Owner {
        token: String,
        #[serde(rename = "companionToken")]
        companion_token: Option<String>,
    },
    #[serde(rename = "openmausbot:link-commands")]
    LinkCommands {
        on: Option<serde_json::Value>,
        places: Option<serde_json::Value>,
    },
}

/// Which of the person's other places may run commands here, as the desktop says over its parent port. Security: anything
/// but `true` is off, and nothing is granted until the desktop speaks.
#[derive(Default)]
pub(super) struct LinkCommands {
    on: bool,
    places: std::collections::HashMap<String, bool>,
}

impl LinkCommands {
    fn said(on: Option<serde_json::Value>, places: Option<serde_json::Value>) -> Self {
        let places = match places {
            Some(serde_json::Value::Object(places)) => places
                .into_iter()
                .filter(|(key, _)| {
                    key == "cloud"
                        || (key.len() == 9
                            && key.starts_with('s')
                            && key[1..]
                                .bytes()
                                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')))
                })
                .map(|(key, on)| (key, on == serde_json::Value::Bool(true)))
                .collect(),
            _ => Default::default(),
        };
        Self {
            on: on == Some(serde_json::Value::Bool(true)),
            places,
        }
    }

    /// Whether the person let `place`, a place of this `kind` (`s<key>` is how the desktop names the others), run
    /// commands here.
    pub(super) fn lets(&self, cloud: bool, key: &str) -> bool {
        if cloud {
            self.on && self.places.get("cloud") != Some(&false)
        } else {
            self.places.get(&format!("s{key}")) == Some(&true)
        }
    }
}

impl ParentMessage {
    fn capabilities(self) -> Option<Capabilities> {
        let Self::Owner {
            token,
            companion_token,
        } = self
        else {
            return None;
        };
        let owner = parse_token(token)?;
        Some(Capabilities {
            owner,
            companion: companion_token
                .and_then(parse_token)
                .filter(|token| token != &owner),
        })
    }
}

#[cfg(any(unix, feature = "contract-fixture"))]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FixturePeer {
    Local,
    Companion,
}

pub(super) struct Desktop {
    environment_id: String,
    cookie_name: String,
    capabilities: Arc<OnceLock<Capabilities>>,
    commands: Arc<RwLock<LinkCommands>>,
    #[cfg(unix)]
    sessions: OnceLock<std::sync::Weak<crate::standalone_sessions::StandaloneAuth>>,
}

impl Desktop {
    #[cfg(test)]
    pub(super) fn for_fixture_test(token: [u8; 43]) -> Self {
        Self {
            environment_id: "fixture".to_owned(),
            cookie_name: "omb_session_0_fixture".to_owned(),
            capabilities: Arc::new(OnceLock::from(Capabilities {
                owner: token,
                companion: None,
            })),
            commands: Arc::default(),
            #[cfg(unix)]
            sessions: OnceLock::new(),
        }
    }

    pub(super) fn link_commands(&self) -> std::sync::RwLockReadGuard<'_, LinkCommands> {
        self.commands
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
    pub fn environment_id(&self) -> &str {
        &self.environment_id
    }

    pub(super) fn cookie_name(&self) -> &str {
        &self.cookie_name
    }

    #[cfg(unix)]
    pub(super) fn bind_sessions(
        &self,
        authority: &Arc<crate::standalone_sessions::StandaloneAuth>,
    ) -> io::Result<()> {
        self.sessions.set(Arc::downgrade(authority)).map_err(|_| {
            io::Error::new(
                io::ErrorKind::AlreadyExists,
                "session authority already installed",
            )
        })
    }

    #[cfg(unix)]
    pub(super) fn session_authority(
        &self,
    ) -> Option<Arc<crate::standalone_sessions::StandaloneAuth>> {
        self.sessions.get()?.upgrade()
    }

    pub fn from_env(port: u16, read_parent: bool) -> io::Result<Option<Self>> {
        Self::from_settings(
            std::env::var("OMB_DESKTOP_PARENT").as_deref() == Ok("1"),
            std::env::var_os("OMB_DATA_DIR").map(PathBuf::from),
            port,
            read_parent,
        )
    }

    fn from_settings(
        desktop_parent: bool,
        data_dir: Option<PathBuf>,
        port: u16,
        read_parent: bool,
    ) -> io::Result<Option<Self>> {
        if !desktop_parent {
            return Ok(None);
        }
        let dir = data_dir
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing OMB_DATA_DIR"))?;
        let contents = std::fs::read_to_string(dir.join("environment-id"))?;
        let environment_id = contents.trim().to_owned();
        environment_id
            .parse::<Uuid>()
            .ok()
            .filter(|id| {
                id.hyphenated()
                    .to_string()
                    .eq_ignore_ascii_case(&environment_id)
                    && (1..=8).contains(&id.get_version_num())
                    && id.get_variant() == uuid::Variant::RFC4122
            })
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "invalid environment identity")
            })?;
        let cookie_suffix: String = environment_id
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(12)
            .collect();
        let cookie_name = format!("omb_session_{port}_{cookie_suffix}");
        let capabilities = Arc::new(OnceLock::new());
        let commands = Arc::new(RwLock::new(LinkCommands::default()));
        if read_parent {
            let receiver = Arc::clone(&capabilities);
            let said = Arc::clone(&commands);
            std::thread::Builder::new()
                .name("desktop-bootstrap".into())
                .spawn(move || {
                    let mut input = BufReader::new(io::stdin().lock());
                    let mut frame = Vec::new();
                    if input
                        .by_ref()
                        .take(512)
                        .read_until(b'\n', &mut frame)
                        .is_ok()
                        && frame.last() == Some(&b'\n')
                        && let Ok(message) = serde_json::from_slice::<ParentMessage>(&frame)
                        && let Some(capabilities) = message.capabilities()
                    {
                        let _ = receiver.set(capabilities);
                    } else {
                        return;
                    }
                    loop {
                        frame.clear();
                        if input
                            .by_ref()
                            .take(8192)
                            .read_until(b'\n', &mut frame)
                            .is_err()
                            || frame.last() != Some(&b'\n')
                        {
                            *said
                                .write()
                                .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                                LinkCommands::default();
                            return;
                        }
                        if let Ok(ParentMessage::LinkCommands { on, places }) =
                            serde_json::from_slice::<ParentMessage>(&frame)
                        {
                            *said
                                .write()
                                .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                                LinkCommands::said(on, places);
                        }
                    }
                })?;
        }
        Ok(Some(Self {
            environment_id,
            cookie_name,
            capabilities,
            commands,
            #[cfg(unix)]
            sessions: OnceLock::new(),
        }))
    }

    pub fn authorize_write(&self, headers: &HeaderMap) -> Result<(), Refusal> {
        self.authorize_read(headers)?;
        let owner = self
            .capabilities
            .get()
            .map(|caps| &caps.owner)
            .zip(text(headers, "x-openmausbot-desktop-owner"));
        if !owner.is_some_and(|(expected, actual)| {
            bool::from(expected.as_slice().ct_eq(actual.as_bytes()))
        }) {
            return Err(Refusal::DesktopOrPaired);
        }
        let host = text(headers, "host").ok_or(Refusal::NonLoopback)?;
        if text(headers, "origin")
            .is_some_and(|origin| !origin.eq_ignore_ascii_case(&format!("http://{host}")))
        {
            return Err(Refusal::CrossOrigin);
        }
        Ok(())
    }

    #[cfg(unix)]
    pub fn authorize_fixture_write(&self, headers: &HeaderMap) -> Result<(), Refusal> {
        self.authorize_write(headers)
    }

    #[cfg(unix)]
    pub fn authorize_fixture_mutation(&self, headers: &HeaderMap) -> Result<FixturePeer, Refusal> {
        let peer = self.authorize_fixture_read(headers)?;
        if matches!(peer, FixturePeer::Local) {
            self.authorize_fixture_write(headers)?;
        }
        Ok(peer)
    }

    #[cfg(any(unix, feature = "contract-fixture"))]
    pub fn authorize_fixture_read(&self, headers: &HeaderMap) -> Result<FixturePeer, Refusal> {
        let companion_headers = [
            "x-openmausbot-companion",
            "x-openmausbot-companion-device",
            "x-openmausbot-companion-auth",
        ];
        if !companion_headers
            .iter()
            .any(|name| headers.contains_key(*name))
        {
            return self.authorize_read(headers).map(|_| FixturePeer::Local);
        }
        self.loopback_request(headers)?;
        if [
            header::ORIGIN.as_str(),
            "sec-fetch-site",
            "sec-fetch-dest",
            "upgrade",
            "authorization",
            "cookie",
            "x-openmausbot-desktop-owner",
        ]
        .iter()
        .any(|name| headers.contains_key(*name))
            || companion_headers
                .iter()
                .any(|name| headers.get_all(*name).iter().count() != 1)
            || text(headers, "x-openmausbot-companion") != Some("1")
            || !text(headers, "x-openmausbot-companion-device").is_some_and(|device| {
                (1..=128).contains(&device.len())
                    && device
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
            })
        {
            return Err(Refusal::InvalidCompanion);
        }
        let expected = self
            .capabilities
            .get()
            .and_then(|caps| caps.companion.as_ref());
        let provided = text(headers, "x-openmausbot-companion-auth");
        if !expected.zip(provided).is_some_and(|(expected, provided)| {
            bool::from(expected.as_slice().ct_eq(provided.as_bytes()))
        }) {
            return Err(Refusal::InvalidCompanion);
        }
        Ok(FixturePeer::Companion)
    }

    fn loopback_request(&self, headers: &HeaderMap) -> Result<Authority, Refusal> {
        let bearer = text(headers, "authorization").and_then(|value| {
            let (scheme, value) = value.trim().split_once(char::is_whitespace)?;
            let value = value.trim();
            (scheme.eq_ignore_ascii_case("bearer") && !value.contains(char::is_whitespace))
                .then_some(value)
        });
        let session_cookie = headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(';'))
            .filter_map(|cookie| cookie.split_once('='))
            .filter(|(name, _)| name.trim() == self.cookie_name)
            .map(|(_, value)| value.trim())
            .next_back();
        if [header::AUTHORIZATION, header::COOKIE].iter().any(|name| {
            headers.contains_key(name)
                && headers
                    .get_all(name)
                    .iter()
                    .any(|value| value.to_str().is_err())
        }) || bearer.is_some_and(|value| value.starts_with("omb_sess_"))
            || session_cookie.is_some_and(|value| !value.is_empty())
        {
            return Err(Refusal::UnknownSession);
        }
        if PROXY_HEADERS.iter().any(|&name| headers.contains_key(name)) {
            return Err(Refusal::Proxied);
        }
        let host = text(headers, "host")
            .and_then(|value| value.trim().parse::<Authority>().ok())
            .filter(loopback)
            .ok_or(Refusal::NonLoopback)?;
        let origin = text(headers, "origin").filter(|value| !value.is_empty());
        if headers.contains_key(header::ORIGIN) && text(headers, "origin").is_none()
            || origin.is_some_and(|value| {
                !value.parse::<Uri>().is_ok_and(|uri| {
                    matches!(uri.scheme_str(), Some("http" | "https"))
                        && uri.authority().is_some_and(loopback)
                })
            })
        {
            return Err(Refusal::CrossOrigin);
        }
        Ok(host)
    }

    pub fn authorize_read(&self, headers: &HeaderMap) -> Result<&str, Refusal> {
        let host = self.loopback_request(headers)?;
        let origin = text(headers, "origin").filter(|value| !value.is_empty());
        if headers.contains_key("x-openmausbot-companion-auth") {
            return Err(Refusal::InvalidCompanion);
        }
        let browser = headers.contains_key("sec-fetch-site")
            || headers.contains_key("sec-fetch-dest")
            || (headers.contains_key(header::ORIGIN)
                && text(headers, "upgrade")
                    .is_some_and(|value| value.eq_ignore_ascii_case("websocket")));
        if browser {
            let own_page = origin
                .is_none_or(|value| value.eq_ignore_ascii_case(&format!("http://{host}")))
                && (!headers.contains_key("sec-fetch-site")
                    || text(headers, "sec-fetch-site").is_some_and(|site| {
                        matches!(
                            site.trim().to_ascii_lowercase().as_str(),
                            "same-origin" | "none"
                        )
                    }));
            let owner = self
                .capabilities
                .get()
                .map(|caps| &caps.owner)
                .zip(text(headers, "x-openmausbot-desktop-owner"));
            if !own_page
                || !owner.is_some_and(|(expected, actual)| {
                    bool::from(expected.as_slice().ct_eq(actual.as_bytes()))
                })
            {
                return Err(Refusal::BrowserNotSignedIn);
            }
        }
        Ok(&self.environment_id)
    }
}

fn text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok()
}

fn loopback(authority: &Authority) -> bool {
    if authority.as_str().contains('@') {
        return false;
    }
    let host = authority.host();
    host.eq_ignore_ascii_case("localhost")
        || host.eq_ignore_ascii_case("localhost.")
        || host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

pub(super) enum Refusal {
    UnknownSession,
    #[cfg(any(unix, feature = "contract-fixture"))]
    UnknownTicket,
    Proxied,
    NonLoopback,
    CrossOrigin,
    BrowserNotSignedIn,
    InvalidCompanion,
    DesktopOrPaired,
}

impl Refusal {
    pub fn wire(&self) -> (StatusCode, &'static str, &'static str) {
        use StatusCode as Status;
        match self {
            #[cfg(any(unix, feature = "contract-fixture"))]
            Self::UnknownTicket => (
                Status::UNAUTHORIZED,
                "sessionExpired",
                "unauthorized: this session has expired or was revoked; pair this device again",
            ),
            Self::UnknownSession => (
                Status::UNAUTHORIZED,
                "sessionExpired",
                "unauthorized: this session has expired or was revoked; pair this device again",
            ),
            Self::Proxied => (
                Status::FORBIDDEN,
                "proxyPair",
                "forbidden: this request came through a proxy (pair this device to use the server remotely)",
            ),
            Self::NonLoopback => (
                Status::FORBIDDEN,
                "loopbackPair",
                "forbidden: loopback host required (pair this device to use the server remotely)",
            ),
            Self::CrossOrigin => (
                Status::FORBIDDEN,
                "crossOrigin",
                "forbidden: cross-origin request",
            ),
            Self::BrowserNotSignedIn => (
                Status::UNAUTHORIZED,
                "browserNotSignedIn",
                "unauthorized: this browser is not signed in. Open the sign-in link that openmausbot serve or openmausbot pair prints on this computer, or pair it with a code from Settings → Devices",
            ),
            Self::DesktopOrPaired => (
                Status::FORBIDDEN,
                "desktopOrPaired",
                "forbidden: this change must come from the desktop app or a paired device",
            ),
            Self::InvalidCompanion => (
                Status::FORBIDDEN,
                "invalidCompanion",
                "forbidden: invalid companion request",
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderName, HeaderValue};

    const ENVIRONMENT_ID: &str = "environment";
    const COOKIE_NAME: &str = "omb_session_1_environmen";
    const OWNER: [u8; 43] = [b'k'; 43];

    fn desktop(owner: bool) -> Desktop {
        let holder = Arc::new(OnceLock::new());
        if owner {
            let _ = holder.set(Capabilities {
                owner: OWNER,
                companion: None,
            });
        }
        Desktop {
            environment_id: ENVIRONMENT_ID.into(),
            cookie_name: COOKIE_NAME.into(),
            capabilities: holder,
            commands: Arc::default(),
            #[cfg(unix)]
            sessions: OnceLock::new(),
        }
    }

    #[test]
    fn only_a_true_from_the_desktop_lets_another_place_run_commands() {
        use serde_json::json;
        let said = |on, places| LinkCommands::said(Some(on), Some(places));
        let all = said(
            json!(true),
            json!({"cloud": true, "s0a1b2c3d": true, "s0a1b2c3e": "yes", "other": true}),
        );
        assert!(all.lets(true, "") && all.lets(false, "0a1b2c3d"));
        assert!(!all.lets(false, "0a1b2c3e") && !all.lets(false, "0a1b2c3f"));
        assert!(!said(json!("true"), json!({"cloud": true})).lets(true, ""));
        assert!(!said(json!(true), json!({"cloud": false})).lets(true, ""));
        assert!(
            !LinkCommands::default().lets(true, "")
                && !LinkCommands::default().lets(false, "0a1b2c3d")
        );
    }

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:1"));
        for (name, value) in pairs {
            headers.insert(
                HeaderName::from_static(name),
                HeaderValue::from_static(value),
            );
        }
        headers
    }

    fn key(result: Result<&str, Refusal>) -> Result<&str, (StatusCode, &'static str)> {
        result.map_err(|refusal| {
            let (status, key, _) = refusal.wire();
            (status, key)
        })
    }

    #[test]
    fn loopback_without_origin_reads() {
        assert_eq!(
            key(desktop(false).authorize_read(&headers(&[]))),
            Ok(ENVIRONMENT_ID)
        );
    }

    #[test]
    fn refusal_matrix_matches_the_differential_oracle() {
        let owned = desktop(true);
        let denied = |pairs: &[(&'static str, &'static str)]| {
            key(owned.authorize_read(&headers(pairs))).unwrap_err()
        };
        assert_eq!(
            denied(&[("origin", "https://fixture.invalid")]),
            (StatusCode::FORBIDDEN, "crossOrigin")
        );
        assert_eq!(
            denied(&[("x-forwarded-for", "127.0.0.1")]),
            (StatusCode::FORBIDDEN, "proxyPair")
        );
        assert_eq!(
            denied(&[("x-openmausbot-companion-auth", "unverified")]),
            (StatusCode::FORBIDDEN, "invalidCompanion")
        );
        // Only a session-prefixed credential is refused as unknown: the
        // prefix below matches the upstream oracle for dead credentials.
        assert_eq!(
            denied(&[("authorization", concat!("Bear", "er omb_sess_unknown"))]),
            (StatusCode::UNAUTHORIZED, "sessionExpired")
        );
        assert_eq!(
            denied(&[("cookie", "omb_session_1_environmen=unknown")]),
            (StatusCode::UNAUTHORIZED, "sessionExpired")
        );
        // A credential without the prefix is not a credential at all and
        // falls back to loopback, as upstream's own oracle pins.
        assert_eq!(
            key(owned.authorize_read(&headers(&[(
                "authorization",
                concat!("Bear", "er omb_unknown")
            )]))),
            Ok(ENVIRONMENT_ID)
        );
    }

    #[test]
    fn browsers_need_the_desktop_owner_on_their_own_page() {
        let anonymous = desktop(false);
        let owned = desktop(true);
        let owner_header = "kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk";
        let page: &[(&'static str, &'static str)] = &[
            ("origin", "http://127.0.0.1:1"),
            ("sec-fetch-site", "same-origin"),
            ("x-openmausbot-desktop-owner", owner_header),
        ];
        assert_eq!(
            key(anonymous.authorize_read(&headers(page))),
            Err((StatusCode::UNAUTHORIZED, "browserNotSignedIn"))
        );
        assert_eq!(
            key(owned.authorize_read(&headers(page))),
            Ok(ENVIRONMENT_ID)
        );
        let wrong_page: &[(&'static str, &'static str)] = &[
            ("origin", "http://localhost:1234"),
            ("sec-fetch-site", "same-origin"),
            ("x-openmausbot-desktop-owner", owner_header),
        ];
        assert_eq!(
            key(owned.authorize_read(&headers(wrong_page))),
            Err((StatusCode::UNAUTHORIZED, "browserNotSignedIn"))
        );
        let wrong_token: &[(&'static str, &'static str)] = &[
            ("origin", "http://127.0.0.1:1"),
            ("sec-fetch-site", "same-origin"),
            (
                "x-openmausbot-desktop-owner",
                "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx",
            ),
        ];
        assert_eq!(
            key(owned.authorize_read(&headers(wrong_token))),
            Err((StatusCode::UNAUTHORIZED, "browserNotSignedIn"))
        );
    }

    #[test]
    fn token_and_authority_shapes_are_strict() {
        assert!(parse_token("k".repeat(43)).is_some());
        assert!(parse_token("k".repeat(42)).is_none());
        assert!(parse_token(format!("{}!", "k".repeat(42))).is_none());
        assert!(parse_token("k".repeat(44)).is_none());

        let mut userinfo = headers(&[]);
        userinfo.insert(header::HOST, HeaderValue::from_static("user@127.0.0.1:1"));
        assert_eq!(
            key(desktop(false).authorize_read(&userinfo)),
            Err((StatusCode::FORBIDDEN, "loopbackPair"))
        );
        let mut named = headers(&[]);
        named.insert(header::HOST, HeaderValue::from_static("localhost.:1"));
        assert_eq!(
            key(desktop(false).authorize_read(&named)),
            Ok(ENVIRONMENT_ID)
        );
    }

    #[test]
    fn refusal_wire_matrix_is_stable() {
        let cases = [
            (
                Refusal::UnknownSession,
                StatusCode::UNAUTHORIZED,
                "sessionExpired",
            ),
            (Refusal::Proxied, StatusCode::FORBIDDEN, "proxyPair"),
            (Refusal::NonLoopback, StatusCode::FORBIDDEN, "loopbackPair"),
            (Refusal::CrossOrigin, StatusCode::FORBIDDEN, "crossOrigin"),
            (
                Refusal::BrowserNotSignedIn,
                StatusCode::UNAUTHORIZED,
                "browserNotSignedIn",
            ),
            (
                Refusal::InvalidCompanion,
                StatusCode::FORBIDDEN,
                "invalidCompanion",
            ),
        ];
        for (refusal, status, key) in cases {
            let (got_status, got_key, message) = refusal.wire();
            assert_eq!(got_status, status);
            assert_eq!(got_key, key);
            assert!(!message.is_empty());
        }
    }

    #[test]
    fn desktop_settings_validate_the_environment_identity() {
        assert!(
            Desktop::from_settings(false, None, 1, false)
                .unwrap()
                .is_none()
        );
        assert!(Desktop::from_settings(true, None, 1, false).is_err());

        let dir = tempfile::tempdir().expect("data dir");
        let settings =
            |port| Desktop::from_settings(true, Some(dir.path().to_owned()), port, false);
        assert!(settings(1).is_err());

        std::fs::write(dir.path().join("environment-id"), "not-a-uuid").expect("identity");
        assert!(settings(1).is_err());

        std::fs::write(
            dir.path().join("environment-id"),
            "123e4567-e89b-42d3-a456-426614174000\n",
        )
        .expect("identity");
        let desktop = settings(9431).unwrap().expect("desktop");
        assert_eq!(
            desktop.environment_id,
            "123e4567-e89b-42d3-a456-426614174000"
        );
        assert_eq!(desktop.cookie_name, "omb_session_9431_123e4567e89b");
    }
}
