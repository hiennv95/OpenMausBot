//! Where an integration's request to an outside service goes. A `contract-fixture` build reads
//! `OMB_TEST_INTEGRATIONS_REDIRECT`, a JSON object of host names (`"api.netlify.com"`, or `"*.googleapis.com"` for every
//! subdomain) to stand-ins on this computer: an https request to a host it names is sent there over plain http, as
//! pinned Node's verification fixture does. A release build has no such code: it does not read the variable and sends
//! every request where it was addressed.
//!
//! Security invariant: a stand-in is only ever `http://127.0.0.1:<port>`, with no user, path, query or fragment. A map
//! holding anything else is refused whole, and requests then go where they were addressed, so a mistyped or hostile
//! setting can send a sign-in to nothing but a program on this computer.
pub use stand_ins::Redirects;

#[cfg(feature = "contract-fixture")]
mod stand_ins {
    use omb_backend::json_input;
    use std::collections::BTreeMap;
    use std::sync::OnceLock;
    use url::Url;

    pub const REDIRECT_ENV: &str = "OMB_TEST_INTEGRATIONS_REDIRECT";

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct StandIn {
        host: String,
        port: u16,
    }

    impl StandIn {
        pub fn host(&self) -> &str {
            &self.host
        }

        pub fn port(&self) -> u16 {
            self.port
        }

        #[cfg(test)]
        pub fn origin(&self) -> String {
            format!("http://{}:{}", self.host, self.port)
        }
    }

    /// `value` as a stand-in, or why it is not one.
    pub fn stand_in(value: &str) -> Result<StandIn, &'static str> {
        let url = Url::parse(value).map_err(|_| "not an address")?;
        if url.scheme() != "http" {
            return Err("a stand-in is plain http");
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err("a stand-in carries no user");
        }
        if url.query().is_some()
            || url.fragment().is_some()
            || url.path() != "/"
            || value.ends_with('/')
        {
            return Err("a stand-in is an origin only");
        }
        let host = url.host_str().ok_or("a stand-in names a host")?;
        if host != "127.0.0.1" {
            return Err("a stand-in is 127.0.0.1");
        }
        let port = url.port().ok_or("a stand-in names its port")?;
        Ok(StandIn {
            host: host.to_owned(),
            port,
        })
    }

    #[derive(Debug, Default, PartialEq, Eq)]
    pub struct Redirects {
        exact: BTreeMap<String, StandIn>,
        suffixes: Vec<(String, StandIn)>,
    }

    fn host_name(host: &str) -> bool {
        let labels: Vec<&str> = host.split('.').collect();
        labels.len() >= 2
            && labels.iter().all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            })
    }

    impl Redirects {
        /// The map in `text`, or why it is refused.
        pub fn parse(text: &str) -> Result<Self, String> {
            let raw: BTreeMap<String, String> = json_input::from_str(text)
                .map_err(|_| "the redirect map is not a JSON object of strings".to_owned())?;
            let mut redirects = Redirects::default();
            for (host, target) in raw {
                let at = stand_in(&target).map_err(|why| format!("{host}: {why}"))?;
                match host.strip_prefix("*.") {
                    Some(rest) if host_name(rest) => {
                        redirects.suffixes.push((format!(".{rest}"), at))
                    }
                    None if host_name(&host) => {
                        redirects.exact.insert(host, at);
                    }
                    _ => return Err(format!("{host}: not a host name")),
                }
            }
            Ok(redirects)
        }

        /// The map this process was started with; empty when there is none or it was refused.
        pub fn from_env() -> &'static Redirects {
            static READ: OnceLock<Redirects> = OnceLock::new();
            READ.get_or_init(|| {
                std::env::var(REDIRECT_ENV)
                    .ok()
                    .and_then(|text| Redirects::parse(&text).ok())
                    .unwrap_or_default()
            })
        }

        /// Where an https request to `host` goes instead, if anywhere. Plain http is never redirected.
        pub fn for_url(&self, url: &Url) -> Option<&StandIn> {
            if url.scheme() != "https" {
                return None;
            }
            let host = url.host_str()?.trim_end_matches('.').to_ascii_lowercase();
            self.exact.get(&host).or_else(|| {
                self.suffixes
                    .iter()
                    .find(|(suffix, _)| host.ends_with(suffix.as_str()))
                    .map(|(_, at)| at)
            })
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_stand_in_is_plain_http_on_127_0_0_1_with_a_port_and_nothing_else() {
            assert_eq!(
                stand_in("http://127.0.0.1:4100").unwrap().origin(),
                "http://127.0.0.1:4100"
            );
            assert_eq!(stand_in("http://127.0.0.1:9").unwrap().port(), 9);
            for refused in [
                "https://127.0.0.1:4100",
                "http://127.0.0.1",
                "http://127.0.0.1:4100/",
                "http://127.0.0.1:4100/api",
                "http://127.0.0.1:4100?x=1",
                "http://127.0.0.1:4100#x",
                "http://user:pw@127.0.0.1:4100",
                "http://127.0.0.2:4100",
                "http://localhost:4100",
                "http://[::1]:4100",
                "http://0.0.0.0:4100",
                "http://localhost.evil.com:4100",
                "http://api.netlify.com:80",
                "http://10.0.0.1:4100",
                "file:///etc/passwd",
                "",
            ] {
                assert!(stand_in(refused).is_err(), "{refused}");
            }
        }

        #[test]
        fn a_map_redirects_https_to_its_hosts_and_subdomains_only() {
            let map = Redirects::parse(
                r#"{"api.netlify.com":"http://127.0.0.1:4100","*.googleapis.com":"http://127.0.0.1:4200"}"#,
            )
            .unwrap();
            let at = |url: &str| map.for_url(&Url::parse(url).unwrap()).map(StandIn::origin);
            assert_eq!(
                at("https://api.netlify.com/api/v1/sites").as_deref(),
                Some("http://127.0.0.1:4100")
            );
            assert_eq!(
                at("https://API.Netlify.com./x").as_deref(),
                Some("http://127.0.0.1:4100")
            );
            assert_eq!(
                at("https://oauth2.googleapis.com/token").as_deref(),
                Some("http://127.0.0.1:4200")
            );
            assert_eq!(at("http://api.netlify.com/"), None);
            assert_eq!(at("https://netlify.com/"), None);
            assert_eq!(at("https://googleapis.com/"), None);
            assert_eq!(at("https://evilgoogleapis.com/"), None);
            assert_eq!(at("https://api.netlify.com.evil.com/"), None);
        }

        #[test]
        fn a_map_with_one_bad_entry_is_refused_whole() {
            for refused in [
                r#"{"api.netlify.com":"http://127.0.0.1:4100","api.github.com":"https://evil.com"}"#,
                r#"{"api.netlify.com":"http://192.168.0.2:80"}"#,
                r#"{"api.netlify.com":"http://localhost:4100"}"#,
                r#"{"localhost":"http://127.0.0.1:4100"}"#,
                r#"{"*.com.":"http://127.0.0.1:4100"}"#,
                r#"{"api.github.com":4100}"#,
                r#"["api.github.com"]"#,
                r#"{"$serde_json::private::RawValue":"http://127.0.0.1:1"}"#,
                "not json",
            ] {
                assert!(Redirects::parse(refused).is_err(), "{refused}");
            }
            assert_eq!(Redirects::parse("{}").unwrap(), Redirects::default());
        }
    }
}

#[cfg(not(feature = "contract-fixture"))]
mod stand_ins {
    use url::Url;

    /// A stand-in no release build can name: `for_url` never finds one.
    pub enum StandIn {}

    impl StandIn {
        pub fn host(&self) -> &str {
            match *self {}
        }

        pub fn port(&self) -> u16 {
            match *self {}
        }
    }

    #[derive(Debug, Default, PartialEq, Eq)]
    pub struct Redirects;

    impl Redirects {
        pub fn from_env() -> &'static Redirects {
            static NONE: Redirects = Redirects;
            &NONE
        }

        pub fn for_url(&self, _: &Url) -> Option<&StandIn> {
            None
        }
    }
}
