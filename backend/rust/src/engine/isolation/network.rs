use super::broker::ServiceName;
use crate::engine::egress::{EgressRules, Reach, is_internal_address};
use std::fmt;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

/// A host name or IP literal, lowercased, without a trailing dot or IPv6 brackets. IPv4-mapped IPv6 becomes IPv4.
/// Names are never resolved, so a listed name does not admit the addresses it resolves to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Host(String);

impl Host {
    pub fn parse(raw: &str) -> Result<Self, NetworkError> {
        let trimmed = raw.strip_suffix('.').unwrap_or(raw);
        let unbracketed = trimmed
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
            .unwrap_or(trimmed);
        if let Ok(ip) = unbracketed.parse::<IpAddr>() {
            return Ok(Self(ip.to_canonical().to_string()));
        }
        let name = trimmed.to_ascii_lowercase();
        let labels: Vec<&str> = name.split('.').collect();
        let label_ok = |label: &&str| {
            (1..=63).contains(&label.len())
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
                && !label.starts_with('-')
                && !label.ends_with('-')
        };
        // Security invariant: a numeric last label ("127.1", "2130706433", "0x7f.1") is an address form some
        // resolvers accept; it is refused rather than treated as a name.
        let numeric_tail = labels.last().is_some_and(|label| {
            label.bytes().all(|byte| byte.is_ascii_digit()) || label.starts_with("0x")
        });
        if name.is_empty() || name.len() > 253 || !labels.iter().all(label_ok) || numeric_tail {
            return Err(NetworkError::InvalidHost(raw.to_owned()));
        }
        Ok(Self(name))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Loopback, private, link-local, shared, reserved and multicast addresses, `localhost`, single-label names and
    /// the local-only suffixes.
    pub fn is_internal(&self) -> bool {
        match self.0.parse::<IpAddr>() {
            Ok(ip) => is_internal_address(ip),
            Err(_) => {
                !self.0.contains('.')
                    || [".localhost", ".local", ".internal", ".lan", ".home.arpa"]
                        .iter()
                        .any(|suffix| self.0.ends_with(suffix))
            }
        }
    }
}

impl fmt::Display for Host {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Why an endpoint may be reached. Model-provider access and business-API access are separate rights.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Purpose {
    ModelProvider,
    Business(ServiceName),
}

/// One allowed host and port.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    host: Host,
    port: u16,
    purpose: Purpose,
    internal: bool,
}

impl Endpoint {
    pub fn model_provider(host: &str, port: u16) -> Result<Self, NetworkError> {
        Self::new(host, port, Purpose::ModelProvider)
    }

    pub fn business(service: ServiceName, host: &str, port: u16) -> Result<Self, NetworkError> {
        Self::new(host, port, Purpose::Business(service))
    }

    fn new(host: &str, port: u16, purpose: Purpose) -> Result<Self, NetworkError> {
        if port == 0 {
            return Err(NetworkError::InvalidPort);
        }
        Ok(Self {
            host: Host::parse(host)?,
            port,
            purpose,
            internal: false,
        })
    }

    /// Explicit consent to list an internal address; without it [`NetworkPolicy::new`] refuses one.
    pub fn internal(mut self) -> Self {
        self.internal = true;
        self
    }

    pub fn host(&self) -> &Host {
        &self.host
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn purpose(&self) -> &Purpose {
        &self.purpose
    }
}

/// The endpoints and Unix sockets one bot may reach. Anything not listed exactly is denied.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetworkPolicy {
    endpoints: Vec<Endpoint>,
    unix_sockets: Vec<PathBuf>,
}

impl NetworkPolicy {
    pub fn none() -> Self {
        Self::default()
    }

    pub fn new(endpoints: Vec<Endpoint>, unix_sockets: Vec<PathBuf>) -> Result<Self, NetworkError> {
        for endpoint in &endpoints {
            if endpoint.host.is_internal() && !endpoint.internal {
                return Err(NetworkError::InternalNotConsented(endpoint.host.clone()));
            }
        }
        for socket in &unix_sockets {
            if !socket.is_absolute() {
                return Err(NetworkError::RelativeSocket(socket.clone()));
            }
        }
        Ok(Self {
            endpoints,
            unix_sockets,
        })
    }

    pub fn is_empty(&self) -> bool {
        self.endpoints.is_empty() && self.unix_sockets.is_empty()
    }

    pub fn endpoints(&self) -> &[Endpoint] {
        &self.endpoints
    }

    pub fn unix_sockets(&self) -> &[PathBuf] {
        &self.unix_sockets
    }

    pub fn allows(&self, host: &str, port: u16) -> bool {
        self.purpose_of(host, port).is_some()
    }

    pub fn allows_model_provider(&self, host: &str, port: u16) -> bool {
        self.purpose_of(host, port) == Some(&Purpose::ModelProvider)
    }

    pub fn allows_business(&self, service: &ServiceName, host: &str, port: u16) -> bool {
        matches!(self.purpose_of(host, port), Some(Purpose::Business(listed)) if listed == service)
    }

    pub fn allows_unix_socket(&self, path: &Path) -> bool {
        self.unix_sockets.iter().any(|socket| socket == path)
    }

    fn purpose_of(&self, host: &str, port: u16) -> Option<&Purpose> {
        let host = Host::parse(host).ok()?;
        self.endpoints
            .iter()
            .find(|endpoint| endpoint.host == host && endpoint.port == port)
            .map(|endpoint| &endpoint.purpose)
    }
}

/// The egress proxy's view: a listed endpoint reaches public addresses only, unless it was listed as internal.
impl EgressRules for NetworkPolicy {
    fn reach(&self, host: &str, port: u16) -> Option<Reach> {
        let host = Host::parse(host).ok()?;
        self.endpoints
            .iter()
            .find(|endpoint| endpoint.host == host && endpoint.port == port)
            .map(|endpoint| {
                if endpoint.internal {
                    Reach::Internal
                } else {
                    Reach::Public
                }
            })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetworkError {
    InvalidHost(String),
    InvalidPort,
    InternalNotConsented(Host),
    RelativeSocket(PathBuf),
}

impl fmt::Display for NetworkError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidHost(host) => write!(formatter, "invalid host {host:?}"),
            Self::InvalidPort => formatter.write_str("port 0 is not an endpoint"),
            Self::InternalNotConsented(host) => {
                write!(
                    formatter,
                    "internal host {host} needs an explicit internal endpoint"
                )
            }
            Self::RelativeSocket(path) => {
                write!(formatter, "socket path {} is not absolute", path.display())
            }
        }
    }
}

impl std::error::Error for NetworkError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn crm() -> ServiceName {
        ServiceName::new("crm").unwrap()
    }

    fn policy() -> NetworkPolicy {
        NetworkPolicy::new(
            vec![
                Endpoint::model_provider("models.example.com", 443).unwrap(),
                Endpoint::business(crm(), "crm.example.com", 443).unwrap(),
            ],
            vec![],
        )
        .unwrap()
    }

    #[test]
    fn only_a_listed_host_and_port_is_allowed() {
        let policy = policy();
        assert!(policy.allows("models.example.com", 443));
        assert!(policy.allows("MODELS.example.com.", 443));
        assert!(!policy.allows("models.example.com", 80));
        assert!(!policy.allows("other.example.com", 443));
        assert!(!policy.allows("sub.models.example.com", 443));
        assert!(NetworkPolicy::none().is_empty());
        assert!(!NetworkPolicy::none().allows("models.example.com", 443));
    }

    #[test]
    fn model_provider_and_business_access_are_separate() {
        let policy = policy();
        assert!(policy.allows_model_provider("models.example.com", 443));
        assert!(!policy.allows_model_provider("crm.example.com", 443));
        assert!(policy.allows_business(&crm(), "crm.example.com", 443));
        assert!(!policy.allows_business(&crm(), "models.example.com", 443));
        let erp = ServiceName::new("erp").unwrap();
        assert!(!policy.allows_business(&erp, "crm.example.com", 443));
    }

    #[test]
    fn loopback_private_and_internal_addresses_are_denied() {
        let policy = policy();
        for host in [
            "localhost",
            "127.0.0.1",
            "::1",
            "[::1]",
            "::ffff:127.0.0.1",
            "10.0.0.8",
            "172.16.4.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "fd00::1",
            "fe80::1",
            "printer.local",
            "db.internal",
            "intranet",
        ] {
            assert!(Host::parse(host).unwrap().is_internal(), "{host}");
            assert!(!policy.allows(host, 443), "{host}");
        }
        assert!(!Host::parse("93.184.215.14").unwrap().is_internal());
        assert!(!Host::parse("models.example.com").unwrap().is_internal());
    }

    #[test]
    fn address_forms_that_hide_loopback_are_refused() {
        for host in [
            "127.1",
            "2130706433",
            "0x7f.0.0.1",
            "fe80::1%en0",
            "",
            "a..b",
            "-a.com",
            "a b.com",
        ] {
            assert!(Host::parse(host).is_err(), "{host:?}");
            assert!(!policy().allows(host, 443));
        }
        assert_eq!(
            Host::parse("::ffff:127.0.0.1").unwrap(),
            Host::parse("127.0.0.1").unwrap()
        );
    }

    #[test]
    fn an_internal_endpoint_needs_explicit_consent() {
        let local = Endpoint::model_provider("127.0.0.1", 11434).unwrap();
        assert_eq!(
            NetworkPolicy::new(vec![local.clone()], vec![]),
            Err(NetworkError::InternalNotConsented(
                Host::parse("127.0.0.1").unwrap()
            ))
        );
        let policy = NetworkPolicy::new(vec![local.internal()], vec![]).unwrap();
        assert!(policy.allows("127.0.0.1", 11434));
        assert!(!policy.allows("localhost", 11434));
        assert!(!policy.allows("127.0.0.1", 11435));
        assert!(Endpoint::model_provider("models.example.com", 0).is_err());
    }

    #[test]
    fn the_egress_proxy_reaches_internal_addresses_only_for_an_internal_endpoint() {
        let local = Endpoint::model_provider("127.0.0.1", 11434)
            .unwrap()
            .internal();
        let policy = NetworkPolicy::new(
            vec![
                local,
                Endpoint::model_provider("models.example.com", 443).unwrap(),
            ],
            vec![],
        )
        .unwrap();
        assert_eq!(policy.reach("127.0.0.1", 11434), Some(Reach::Internal));
        assert_eq!(
            policy.reach("::ffff:127.0.0.1", 11434),
            Some(Reach::Internal)
        );
        assert_eq!(
            policy.reach("MODELS.example.com.", 443),
            Some(Reach::Public)
        );
        assert_eq!(policy.reach("models.example.com", 80), None);
        assert_eq!(policy.reach("localhost", 11434), None);
        assert_eq!(policy.reach("127.1", 11434), None);
        assert_eq!(NetworkPolicy::none().reach("models.example.com", 443), None);
    }

    #[test]
    fn unix_sockets_are_denied_unless_listed() {
        assert!(!policy().allows_unix_socket(Path::new("/var/run/docker.sock")));
        let listed = NetworkPolicy::new(vec![], vec!["/tmp/fake-mcp.sock".into()]).unwrap();
        assert!(listed.allows_unix_socket(Path::new("/tmp/fake-mcp.sock")));
        assert!(!listed.allows_unix_socket(Path::new("/tmp/other.sock")));
        assert!(NetworkPolicy::new(vec![], vec!["relative.sock".into()]).is_err());
    }
}
