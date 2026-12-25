//! OpenMausBot's own MCP servers mounted into an engine turn (`agents`, `phone`, `data`) and the Claude Code hook
//! endpoint, each reached with a turn-scoped internal capability.

mod agents;
#[cfg(unix)]
mod agents_call;
mod bounds;
mod capability;
mod catalog;
pub mod coordinate;
pub mod files;
mod handoff;
mod hook;
mod json;
#[cfg(unix)]
mod phone;
#[cfg(unix)]
mod proxy;
mod reach;
mod reading;
mod room_posts;
mod room_tools;
mod roster;
mod routes;
mod session;
mod stdio;
#[cfg(unix)]
mod thread_tools;
mod threads;
mod tool_results;

pub use agents::{Profile, Unported, advertised_schema, agents_tools, available_tools};
pub use capability::{
    Capabilities, Capability, Kind, LATE_TOOL_RESULT_WINDOW, MAX_CAPABILITIES, MintError,
    ORPHAN_LIFETIME,
};
pub use handoff::{Answered, AttachSource, Calling, HandoffSource, StagedAnswer};
pub use json::Json;
pub use reach::{
    Resolved, chief_manages, handoff_problem, is_chief, reachable_ids, resolve, supported,
};
pub use room_posts::{
    Attempt as RoomPostAttempt, Budget as RoomPostBudget, ESCALATE_WINDOW, mention_refusal,
};

/// The Data tools pinned Node advertises, in its order.
pub fn data_tools() -> Vec<serde_json::Value> {
    catalog::catalog()
        .data
        .tools
        .iter()
        .filter_map(|tool| serde_json::to_value(tool).ok())
        .collect()
}
pub use roster::{Roster, RosterSource, TalkRoom, Talks, Unsupported, live_block};
pub use routes::{
    AboutMeWork, BurgerSource, Harness, MAX_BODY_BYTES, MemorySource, OUTSIDE_STAYS_HERE,
    SkillToolSource, TURN_ENDED_REFUSAL, router,
};
pub use session::{
    HistorySource, Hit, Message, Range, Refusal, Room, RoomList, Scope, fts_query, peer_author,
    tidy_snippet,
};
pub use stdio::{MAX_LINE_BYTES, StdioServer, serve};
pub use threads::{PAGE as THREADS_PAGE, ThreadCall, ThreadSource, folded_title, is_project_emoji};
