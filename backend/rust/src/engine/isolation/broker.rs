use super::layout::BotLayout;
use super::network::Host;
use super::policy::{BotId, BotPolicy};
use std::fmt;
use std::fs::{self, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;
use zeroize::Zeroizing;

/// A credential value. Security invariant: it never appears in `Debug` output or an error, and has no `Display`.
#[derive(Clone)]
pub struct Secret(Zeroizing<String>);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(Zeroizing::new(value.into()))
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Secret(<redacted>)")
    }
}

/// A credential service name: lowercase ASCII letters, digits, `.`, `_` and `-`, starting with a letter or digit.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ServiceName(String);

impl ServiceName {
    pub fn new(name: &str) -> Result<Self, CredentialError> {
        let valid = (1..=64).contains(&name.len())
            && name
                .bytes()
                .next()
                .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
            && name.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"._-".contains(&byte)
            });
        if valid {
            Ok(Self(name.to_owned()))
        } else {
            Err(CredentialError::InvalidService(name.to_owned()))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ServiceName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// The environment variable a granted credential reaches the engine under.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct EnvName(String);

impl EnvName {
    /// Security invariant: names the launcher sets itself or that change how the engine loads code (`DYLD_*`,
    /// `LD_*`) or finds its files (`HOME`, `TMPDIR`, `PATH`, `XDG_*`) cannot carry a credential.
    pub fn new(name: &str) -> Result<Self, CredentialError> {
        let well_formed = (1..=128).contains(&name.len())
            && name
                .bytes()
                .next()
                .is_some_and(|byte| byte.is_ascii_uppercase() || byte == b'_')
            && name
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_');
        let reserved = [
            "HOME", "TMPDIR", "PATH", "SHELL", "USER", "LOGNAME", "PWD", "IFS", "ENV", "BASH_ENV",
        ]
        .contains(&name)
            || ["DYLD_", "LD_", "XDG_", "BASH_FUNC_"]
                .iter()
                .any(|prefix| name.starts_with(prefix));
        if well_formed && !reserved {
            Ok(Self(name.to_owned()))
        } else {
            Err(CredentialError::InvalidEnv(name.to_owned()))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// One credential a bot's policy grants: the service, and the variable its value reaches the engine under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CredentialGrant {
    pub service: ServiceName,
    pub env: EnvName,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialError {
    InvalidService(String),
    InvalidEnv(String),
}

impl fmt::Display for CredentialError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidService(name) => write!(formatter, "invalid service name {name:?}"),
            Self::InvalidEnv(name) => write!(formatter, "{name:?} cannot carry a credential"),
        }
    }
}

impl std::error::Error for CredentialError {}

/// Where the broker reads credentials from. Bots never reach the store; only the broker does.
pub trait SecretStore {
    fn secret(&self, service: &ServiceName) -> Option<Secret>;
    /// The service whose API lives at `host`, so a request by address is checked against the same grant.
    fn service_at(&self, host: &Host) -> Option<ServiceName>;
}

/// An in-memory store for fixtures.
#[derive(Debug, Default)]
pub struct MemoryStore {
    entries: Vec<(ServiceName, Option<Host>, Secret)>,
}

impl MemoryStore {
    pub fn insert(&mut self, service: ServiceName, host: Option<Host>, secret: Secret) {
        self.entries.retain(|(listed, ..)| *listed != service);
        self.entries.push((service, host, secret));
    }
}

impl SecretStore for MemoryStore {
    fn secret(&self, service: &ServiceName) -> Option<Secret> {
        self.entries
            .iter()
            .find(|(listed, ..)| listed == service)
            .map(|(.., secret)| secret.clone())
    }

    fn service_at(&self, host: &Host) -> Option<ServiceName> {
        self.entries
            .iter()
            .find(|(_, listed, _)| listed.as_ref() == Some(host))
            .map(|(service, ..)| service.clone())
    }
}

/// Hands a bot exactly the credentials its policy grants.
pub struct Broker<S> {
    store: S,
}

impl<S> fmt::Debug for Broker<S> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Broker { .. }")
    }
}

impl<S: SecretStore> Broker<S> {
    pub fn new(store: S) -> Self {
        Self { store }
    }

    pub fn issue(&self, policy: &BotPolicy, service: &ServiceName) -> Result<Issued, Denied> {
        let bot = policy.id().clone();
        if !policy.may_run() {
            return Err(Denied::NotRunnable { bot });
        }
        let Some(grant) = policy
            .credentials()
            .iter()
            .find(|grant| grant.service == *service)
        else {
            return Err(Denied::NotGranted {
                bot,
                service: service.clone(),
            });
        };
        let Some(secret) = self.store.secret(service) else {
            return Err(Denied::Missing {
                bot,
                service: service.clone(),
            });
        };
        Ok(Issued {
            bot,
            service: service.clone(),
            env: grant.env.clone(),
            secret,
        })
    }

    /// Knowing a service's API address grants nothing: the request resolves to the service and needs its grant.
    pub fn issue_for_host(&self, policy: &BotPolicy, host: &str) -> Result<Issued, Denied> {
        let unknown = || Denied::UnknownHost {
            bot: policy.id().clone(),
        };
        let host = Host::parse(host).map_err(|_| unknown())?;
        let service = self.store.service_at(&host).ok_or_else(unknown)?;
        self.issue(policy, &service)
    }

    /// Every credential the policy grants, or the first refusal; never a partial set.
    pub fn issue_all(&self, policy: &BotPolicy) -> Result<Vec<Issued>, Denied> {
        if !policy.may_run() {
            return Err(Denied::NotRunnable {
                bot: policy.id().clone(),
            });
        }
        policy
            .credentials()
            .iter()
            .map(|grant| self.issue(policy, &grant.service))
            .collect()
    }
}

/// A credential issued to one bot.
#[derive(Debug)]
pub struct Issued {
    bot: BotId,
    service: ServiceName,
    env: EnvName,
    secret: Secret,
}

impl Issued {
    pub fn bot(&self) -> &BotId {
        &self.bot
    }

    pub fn service(&self) -> &ServiceName {
        &self.service
    }

    pub fn env(&self) -> &EnvName {
        &self.env
    }

    pub fn secret(&self) -> &Secret {
        &self.secret
    }

    /// Writes the value to `name` in the bot's config directory, mode 0600. A file or symlink already at `name` is
    /// replaced, never followed.
    pub fn write_file(&self, layout: &BotLayout, name: &str) -> io::Result<PathBuf> {
        if layout.bot() != &self.bot {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "credential belongs to another bot",
            ));
        }
        if name.is_empty() || name.starts_with('.') || name.contains('/') || name.contains('\0') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid credential file name",
            ));
        }
        layout.verify()?;
        let target = layout.config().join(name);
        let staging = layout
            .config()
            .join(format!(".{name}.{}.tmp", std::process::id()));
        let written = (|| {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&staging)?;
            file.set_permissions(Permissions::from_mode(0o600))?;
            file.write_all(self.secret.expose().as_bytes())?;
            file.sync_all()?;
            fs::rename(&staging, &target)
        })();
        if written.is_err() {
            let _ = fs::remove_file(&staging);
        }
        written.map(|()| target)
    }
}

/// Why the broker refused. Security invariant: it names the bot and service, never a credential value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Denied {
    NotRunnable { bot: BotId },
    NotGranted { bot: BotId, service: ServiceName },
    UnknownHost { bot: BotId },
    Missing { bot: BotId, service: ServiceName },
}

impl fmt::Display for Denied {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRunnable { bot } => write!(formatter, "bot {bot} may not run"),
            Self::NotGranted { bot, service } => {
                write!(formatter, "bot {bot} has no grant for {service}")
            }
            Self::UnknownHost { bot } => {
                write!(formatter, "bot {bot} asked for a host no service owns")
            }
            Self::Missing { bot, service } => {
                write!(formatter, "no credential stored for {service} (bot {bot})")
            }
        }
    }
}

impl std::error::Error for Denied {}
