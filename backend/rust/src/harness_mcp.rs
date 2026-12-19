//! OpenMausBot's own MCP servers mounted into an engine turn (`agents`, `phone`, `data`) and the Claude Code hook
//! endpoint, each reached with a turn-scoped internal capability.

mod agents;
mod capability;
mod catalog;
mod hook;
mod json;
#[cfg(unix)]
mod phone;
mod routes;
mod stdio;

pub use agents::{Profile, Unported, advertised_schema, agents_tools, available_tools};
pub use capability::{
    Capabilities, Capability, Kind, LATE_TOOL_RESULT_WINDOW, MAX_CAPABILITIES, MintError,
    ORPHAN_LIFETIME,
};
pub use json::Json;
pub use routes::{Harness, MAX_BODY_BYTES, TURN_ENDED_REFUSAL, router};
pub use stdio::{MAX_LINE_BYTES, StdioServer, serve};
