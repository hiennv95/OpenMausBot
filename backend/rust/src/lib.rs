#[cfg(unix)]
pub mod acp;
pub mod bot_api_door;
pub mod bot_link;
#[cfg(unix)]
pub mod bot_move_files;
pub mod brand;
#[cfg(unix)]
pub mod calendar_calls;
#[cfg(unix)]
pub mod chat_api;
pub mod cloud_send;
#[cfg(unix)]
pub mod codex;
pub mod companion;
pub mod data;
#[cfg(unix)]
pub mod devices;
pub mod email;
pub mod engine;
pub mod events;
pub mod harness_mcp;
#[cfg(unix)]
pub mod icloud_calendar;
pub mod js_data;
pub mod json_input;
#[cfg(unix)]
pub mod launch_timings;
pub mod limit_takeover;
pub mod login_site;
pub mod markdown_links;
#[cfg(unix)]
pub mod mcp_oauth;
#[cfg(unix)]
pub mod media_http;
pub mod memory;
#[cfg(unix)]
pub mod pages;
#[cfg(unix)]
pub mod phone_push;
#[cfg(unix)]
pub mod phone_relay;
#[cfg(unix)]
pub mod phones;
#[cfg(unix)]
pub mod postiz;
pub mod registry;
pub mod routines;
pub mod runtime_record;
#[cfg(unix)]
pub mod sentinel;
#[cfg(unix)]
pub mod settings_credentials;
#[cfg(unix)]
pub mod settings_status;
pub mod skill_burger;
pub mod skills;
#[cfg(unix)]
pub mod speech;
pub mod speech_text;
pub mod template_privacy;
pub mod themes;
#[cfg(unix)]
pub mod thread_link;
pub mod usage;
#[cfg(unix)]
pub mod vault;
#[cfg(unix)]
pub mod webhooks;
#[cfg(unix)]
pub mod workspace_backup;
#[cfg(unix)]
pub mod workspace_lease;
#[cfg(feature = "companion-direct")]
pub mod write_deadline;
#[cfg(unix)]
pub mod x_connector;

#[cfg(test)]
mod test_upstream;

pub mod announcements;
pub mod caches;
pub mod perf_diagnostics;
