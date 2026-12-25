//! Per-bot isolation (#9726): a policy model independent of the enforcement mechanism, a private HOME, temp, config
//! and session per bot, a credential broker, a network allowlist, and a launcher that enforces the policy through
//! [`super::seatbelt`]. Security invariant: there is no path that runs an engine outside the sandbox; any failure to
//! set it up means the bot does not run.

pub mod broker;
pub mod layout;
pub mod network;
pub mod policy;

#[cfg(test)]
mod tests;

use super::seatbelt::{self, Confinement, Share};
use broker::{Broker, Denied, SecretStore};
use layout::BotLayout;
use policy::{BotId, BotPolicy, PolicyError};
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::process::Command;

/// The engine executable and the read-only folder it runs from.
#[derive(Clone, Debug)]
pub struct Engine {
    pub program: PathBuf,
    pub runtime: PathBuf,
}

/// A sandboxed engine command ready to spawn.
///
/// Security invariant: the inner [`Command`] carries the granted credentials in its environment, and `Command`'s own
/// `Debug` prints the environment, so it must never be logged; this type's `Debug` shows only the bot.
pub struct Launch {
    bot: BotId,
    command: Command,
}

impl Launch {
    pub fn bot(&self) -> &BotId {
        &self.bot
    }

    pub fn command(&mut self) -> &mut Command {
        &mut self.command
    }

    pub fn into_command(self) -> Command {
        self.command
    }
}

impl fmt::Debug for Launch {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Launch")
            .field("bot", &self.bot)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub enum LaunchError {
    NotPermitted(BotId),
    LayoutOfAnotherBot { policy: BotId, layout: BotId },
    SandboxUnavailable,
    Policy(PolicyError),
    Layout(io::Error),
    Credentials(Denied),
    Sandbox(io::Error),
}

impl fmt::Display for LaunchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotPermitted(bot) => write!(formatter, "bot {bot} may not run"),
            Self::LayoutOfAnotherBot { policy, layout } => {
                write!(formatter, "layout of bot {layout} given for bot {policy}")
            }
            Self::SandboxUnavailable => formatter.write_str("the sandbox launcher is missing"),
            Self::Policy(error) => write!(formatter, "policy no longer holds: {error}"),
            Self::Layout(error) => write!(formatter, "bot directories refused: {error}"),
            Self::Credentials(error) => write!(formatter, "credentials refused: {error}"),
            Self::Sandbox(error) => write!(formatter, "sandbox could not be set up: {error}"),
        }
    }
}

impl std::error::Error for LaunchError {}

/// Builds the engine command for one bot under the sandbox.
///
/// The environment is built from scratch: HOME, TMPDIR, `XDG_CONFIG_HOME` and `XDG_STATE_HOME` pointing at the bot's
/// own directories, and one variable per granted credential. Nothing comes from the backend's environment.
///
/// Known open risk: Seatbelt cannot filter by host name, so the sandbox denies all network and the policy's
/// endpoints stay unreachable. [`crate::engine::egress`] enforces [`network::NetworkPolicy`] per bot, but the launch
/// does not start it or let the engine reach it yet.
pub fn launch<S: SecretStore>(
    policy: &BotPolicy,
    layout: &BotLayout,
    broker: &Broker<S>,
    engine: &Engine,
) -> Result<Launch, LaunchError> {
    if !policy.may_run() {
        return Err(LaunchError::NotPermitted(policy.id().clone()));
    }
    if layout.bot() != policy.id() || layout.root() != policy.state_root() {
        return Err(LaunchError::LayoutOfAnotherBot {
            policy: policy.id().clone(),
            layout: layout.bot().clone(),
        });
    }
    if !seatbelt::available() {
        return Err(LaunchError::SandboxUnavailable);
    }
    layout.verify().map_err(LaunchError::Layout)?;
    policy.recheck().map_err(LaunchError::Policy)?;
    let issued = broker.issue_all(policy).map_err(LaunchError::Credentials)?;
    let confinement = Confinement {
        engine: engine.program.clone(),
        runtime: engine.runtime.clone(),
        workspace: policy.workspace().to_path_buf(),
        home: layout.home().to_path_buf(),
        temp: layout.temp().to_path_buf(),
    };
    let shares: Vec<Share> = policy
        .shares()
        .iter()
        .map(|share| Share {
            path: share.path.clone(),
            writable: share.writable,
        })
        .chain([layout.config(), layout.session()].map(|dir| Share {
            path: dir.to_path_buf(),
            writable: true,
        }))
        .collect();
    let mut command =
        seatbelt::command_sharing(&confinement, &shares).map_err(LaunchError::Sandbox)?;
    command
        .env("XDG_CONFIG_HOME", layout.config())
        .env("XDG_STATE_HOME", layout.session());
    for credential in &issued {
        command.env(credential.env().as_str(), credential.secret().expose());
    }
    Ok(Launch {
        bot: policy.id().clone(),
        command,
    })
}
