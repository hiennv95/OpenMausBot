//! The assignment records pinned Node keeps in `runtime.db` (server/runtime/store.ts, runtime.ts): what a request, a
//! hand-off and its result leave there, and nothing that runs a turn. A row travels whole in its `json` column and is
//! validated on every read; a row Rust does not know is refused, never half-read.
//!
//! Security invariant: briefs and results are private, so the file is owner-only from its first byte.
pub mod envelope;
mod runtime;
mod schema;
mod store;

pub use runtime::{
    Address, BeginTurn, Enqueue, EnqueueError, Handoff, Limits, Opener, Runtime, Status, Turn,
    TurnEnd, unattended,
};
pub use schema::{Rec, read as read_row};
pub use store::{Event, EventRow, Filter, InboxRow, Owner, Store};

pub const STOPPED_BY_USER: &str = "Stopped by user";
pub const STOPPED_WITH_REQUEST: &str = "Stopped with the request it was for";
