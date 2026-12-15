pub mod claude_invocation;
#[cfg(unix)]
pub mod codex_catalog;
#[cfg(unix)]
pub mod engine_status;
pub mod prompt;
#[cfg(unix)]
pub mod provider_fleet;
pub mod provider_view;
#[cfg(unix)]
pub mod startup_catalog;

#[cfg(unix)]
pub(crate) const EFFORT_LEVELS: [&str; 7] =
    ["none", "low", "medium", "high", "xhigh", "max", "ultra"];
