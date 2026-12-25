use super::broker::CredentialGrant;
use super::network::{NetworkPolicy, Purpose};
use std::collections::HashSet;
use std::fmt;
use std::path::{Component, Path, PathBuf};

/// A bot id: ASCII letters, digits, `_` and `-`, starting with a letter or digit, at most 64 bytes.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BotId(String);

impl BotId {
    pub fn new(id: &str) -> Result<Self, PolicyError> {
        let valid = (1..=64).contains(&id.len())
            && id
                .bytes()
                .next()
                .is_some_and(|byte| byte.is_ascii_alphanumeric())
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-');
        if valid {
            Ok(Self(id.to_owned()))
        } else {
            Err(PolicyError::InvalidId(id.to_owned()))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for BotId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// A folder outside the bot's workspace that its policy grants.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharedFolder {
    pub path: PathBuf,
    pub writable: bool,
}

/// What a caller asks for one bot. It becomes a [`BotPolicy`] only through [`Fleet::new`].
#[derive(Clone, Debug)]
pub struct PolicySpec {
    pub bot: String,
    /// The project folder the engine works in, read-write. It must exist.
    pub workspace: PathBuf,
    /// The private folder holding the bot's HOME, temp, config and session. Its parent must exist.
    pub state_root: PathBuf,
    pub shares: Vec<SharedFolder>,
    pub credentials: Vec<CredentialGrant>,
    pub network: NetworkPolicy,
    pub may_run: bool,
}

/// One bot's validated isolation policy. It does not depend on the enforcement mechanism.
#[derive(Clone, Debug)]
pub struct BotPolicy {
    id: BotId,
    workspace: PathBuf,
    state_root: PathBuf,
    shares: Vec<SharedFolder>,
    credentials: Vec<CredentialGrant>,
    network: NetworkPolicy,
    may_run: bool,
}

impl BotPolicy {
    pub fn id(&self) -> &BotId {
        &self.id
    }

    pub fn workspace(&self) -> &Path {
        &self.workspace
    }

    pub fn state_root(&self) -> &Path {
        &self.state_root
    }

    pub fn shares(&self) -> &[SharedFolder] {
        &self.shares
    }

    pub fn credentials(&self) -> &[CredentialGrant] {
        &self.credentials
    }

    pub fn network(&self) -> &NetworkPolicy {
        &self.network
    }

    pub fn may_run(&self) -> bool {
        self.may_run
    }

    /// Checks again, just before launch, that the workspace and shares are still real, unlinked directories.
    pub fn recheck(&self) -> Result<(), PolicyError> {
        canonical_dir(&self.workspace)?;
        for share in &self.shares {
            canonical_dir(&share.path)?;
        }
        Ok(())
    }

    fn accessible(&self) -> impl Iterator<Item = (&Path, bool)> {
        std::iter::once((self.workspace.as_path(), true)).chain(
            self.shares
                .iter()
                .map(|share| (share.path.as_path(), share.writable)),
        )
    }

    fn same_rights(&self, other: &Self) -> bool {
        same_set(&self.shares, &other.shares)
            && same_set(&self.credentials, &other.credentials)
            && same_set(self.network.endpoints(), other.network.endpoints())
            && same_set(self.network.unix_sockets(), other.network.unix_sockets())
    }
}

fn same_set<T: PartialEq>(left: &[T], right: &[T]) -> bool {
    left.len() == right.len()
        && left.iter().all(|item| right.contains(item))
        && right.iter().all(|item| left.contains(item))
}

/// Paths no bot may be given. `home` itself and its ancestors are refused, as is anything overlapping the
/// shared engine and credential folders under it or an `extra` path (OpenMausBot's database and config).
#[derive(Clone, Debug)]
pub struct Protected {
    home: PathBuf,
    overlapping: Vec<PathBuf>,
}

impl Protected {
    pub fn new(home: &Path, extra: &[PathBuf]) -> Self {
        let resolve = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let home = resolve(home);
        let overlapping = [
            ".claude",
            ".ssh",
            ".aws",
            ".config",
            ".gnupg",
            "Library/Keychains",
        ]
        .iter()
        .map(|name| resolve(home.join(name).as_path()))
        .chain(extra.iter().map(|path| resolve(path.as_path())))
        .collect();
        Self { home, overlapping }
    }

    /// The protected set for the user running the backend. `None` when HOME is unset or relative.
    pub fn for_current_user(extra: &[PathBuf]) -> Option<Self> {
        let home = PathBuf::from(std::env::var_os("HOME")?);
        home.is_absolute().then(|| Self::new(&home, extra))
    }

    fn refuses(&self, path: &Path) -> bool {
        self.home.starts_with(path)
            || self
                .overlapping
                .iter()
                .any(|protected| overlap(protected, path))
    }
}

fn overlap(left: &Path, right: &Path) -> bool {
    left.starts_with(right) || right.starts_with(left)
}

/// Every bot's policy, checked together so no two bots with different rights share a path.
#[derive(Clone, Debug)]
pub struct Fleet {
    bots: Vec<BotPolicy>,
}

impl Fleet {
    pub fn new(specs: Vec<PolicySpec>, protected: &Protected) -> Result<Self, PolicyError> {
        let bots = specs
            .into_iter()
            .map(|spec| validate(spec, protected))
            .collect::<Result<Vec<_>, _>>()?;
        let mut ids = HashSet::new();
        for bot in &bots {
            if !ids.insert(bot.id.clone()) {
                return Err(PolicyError::DuplicateId(bot.id.clone()));
            }
        }
        for (index, bot) in bots.iter().enumerate() {
            for other in &bots[index + 1..] {
                check_pair(bot, other)?;
                check_pair(other, bot)?;
            }
        }
        Ok(Self { bots })
    }

    pub fn policy(&self, id: &BotId) -> Option<&BotPolicy> {
        self.bots.iter().find(|bot| bot.id == *id)
    }

    pub fn policies(&self) -> &[BotPolicy] {
        &self.bots
    }
}

fn check_pair(bot: &BotPolicy, other: &BotPolicy) -> Result<(), PolicyError> {
    let shared = |path: &Path| PolicyError::SharedPath {
        bot: bot.id.clone(),
        other: other.id.clone(),
        path: path.to_path_buf(),
    };
    if overlap(&bot.state_root, &other.state_root)
        || other
            .accessible()
            .any(|(path, _)| overlap(&bot.state_root, path))
    {
        return Err(shared(bot.state_root.as_path()));
    }
    // Security invariant: a sandbox cannot protect a secret inside an allowed path, so two bots may overlap only when
    // both merely read the overlap or they hold the same rights.
    for (path, writable) in bot.accessible() {
        for (other_path, other_writable) in other.accessible() {
            if overlap(path, other_path) && (writable || other_writable) && !bot.same_rights(other)
            {
                return Err(shared(path));
            }
        }
    }
    Ok(())
}

fn validate(spec: PolicySpec, protected: &Protected) -> Result<BotPolicy, PolicyError> {
    let id = BotId::new(&spec.bot)?;
    let workspace = canonical_dir(&spec.workspace)?;
    let state_root = state_root(&spec.state_root)?;
    let mut shares = Vec::with_capacity(spec.shares.len());
    for share in spec.shares {
        shares.push(SharedFolder {
            path: canonical_dir(&share.path)?,
            writable: share.writable,
        });
    }
    for path in std::iter::once(&workspace)
        .chain(std::iter::once(&state_root))
        .chain(shares.iter().map(|share| &share.path))
    {
        if protected.refuses(path) {
            return Err(PolicyError::Protected(path.clone()));
        }
    }
    let own = std::iter::once(&workspace).chain(shares.iter().map(|share| &share.path));
    for (index, path) in own.clone().enumerate() {
        if overlap(&state_root, path)
            || own
                .clone()
                .skip(index + 1)
                .any(|later| overlap(path, later))
        {
            return Err(PolicyError::OverlappingOwnPaths(path.clone()));
        }
    }
    let mut services = HashSet::new();
    let mut envs = HashSet::new();
    for grant in &spec.credentials {
        if !services.insert(grant.service.clone()) || !envs.insert(grant.env.clone()) {
            return Err(PolicyError::DuplicateGrant(grant.service.to_string()));
        }
    }
    for endpoint in spec.network.endpoints() {
        if let Purpose::Business(service) = endpoint.purpose()
            && !services.contains(service)
        {
            return Err(PolicyError::EndpointWithoutGrant(service.to_string()));
        }
    }
    Ok(BotPolicy {
        id,
        workspace,
        state_root,
        shares,
        credentials: spec.credentials,
        network: spec.network,
        may_run: spec.may_run,
    })
}

fn lexically_clean(path: &Path) -> Result<(), PolicyError> {
    if !path.is_absolute()
        || path
            .components()
            .any(|component| matches!(component, Component::ParentDir | Component::CurDir))
    {
        return Err(PolicyError::NotCanonical(path.to_path_buf()));
    }
    Ok(())
}

/// An existing directory that is not a symlink and has no symlinked ancestor.
pub(super) fn canonical_dir(path: &Path) -> Result<PathBuf, PolicyError> {
    lexically_clean(path)?;
    let metadata = path
        .symlink_metadata()
        .map_err(|_| PolicyError::Missing(path.to_path_buf()))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(PolicyError::NotCanonical(path.to_path_buf()));
    }
    match path.canonicalize() {
        Ok(resolved) if resolved == path => Ok(resolved),
        _ => Err(PolicyError::NotCanonical(path.to_path_buf())),
    }
}

fn state_root(path: &Path) -> Result<PathBuf, PolicyError> {
    lexically_clean(path)?;
    match path.symlink_metadata() {
        Ok(_) => canonical_dir(path),
        Err(_) => {
            let (Some(parent), Some(Component::Normal(_))) =
                (path.parent(), path.components().next_back())
            else {
                return Err(PolicyError::NotCanonical(path.to_path_buf()));
            };
            canonical_dir(parent)?;
            Ok(path.to_path_buf())
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyError {
    InvalidId(String),
    DuplicateId(BotId),
    Missing(PathBuf),
    NotCanonical(PathBuf),
    Protected(PathBuf),
    OverlappingOwnPaths(PathBuf),
    SharedPath {
        bot: BotId,
        other: BotId,
        path: PathBuf,
    },
    DuplicateGrant(String),
    EndpointWithoutGrant(String),
}

impl fmt::Display for PolicyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidId(id) => write!(formatter, "invalid bot id {id:?}"),
            Self::DuplicateId(id) => write!(formatter, "bot {id} is listed twice"),
            Self::Missing(path) => write!(formatter, "{} does not exist", path.display()),
            Self::NotCanonical(path) => {
                write!(
                    formatter,
                    "{} is not an absolute, unlinked directory path",
                    path.display()
                )
            }
            Self::Protected(path) => {
                write!(formatter, "{} overlaps a protected path", path.display())
            }
            Self::OverlappingOwnPaths(path) => write!(
                formatter,
                "{} overlaps another path of the same bot",
                path.display()
            ),
            Self::SharedPath { bot, other, path } => write!(
                formatter,
                "{} of bot {bot} overlaps bot {other}, which has different rights",
                path.display()
            ),
            Self::DuplicateGrant(service) => write!(
                formatter,
                "credential {service} or its variable is granted twice"
            ),
            Self::EndpointWithoutGrant(service) => {
                write!(
                    formatter,
                    "business endpoint for {service} has no credential grant"
                )
            }
        }
    }
}

impl std::error::Error for PolicyError {}
