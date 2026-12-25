pub mod claude_invocation;
pub mod claude_stream;
#[cfg(unix)]
pub mod codex_catalog;
#[cfg(unix)]
pub mod codex_login;
pub mod default_selection;
#[cfg(unix)]
pub mod droid_catalog;
#[cfg(unix)]
pub mod egress;
#[cfg(unix)]
pub mod engine_status;
#[cfg(unix)]
pub mod grok_catalog;
#[cfg(unix)]
pub mod hermes_catalog;
#[cfg(target_os = "macos")]
pub mod isolation;
#[cfg(unix)]
pub mod kimi_catalog;
#[cfg(unix)]
pub mod local_hosts;
#[cfg(unix)]
pub mod pi_catalog;
#[cfg(unix)]
pub mod probe_process;
pub mod prompt;
#[cfg(unix)]
pub mod provider_fleet;
pub mod provider_view;
#[cfg(unix)]
pub mod qwen_catalog;
#[cfg(target_os = "macos")]
pub mod seatbelt;
#[cfg(unix)]
pub mod startup_catalog;

#[cfg(unix)]
pub(crate) const EFFORT_LEVELS: [&str; 7] =
    ["none", "low", "medium", "high", "xhigh", "max", "ultra"];
