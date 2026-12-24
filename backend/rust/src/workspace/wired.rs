//! What the workspace serves of a bot's memory, skills and Data, behind its own gate.

mod gate;
mod memory;

pub(crate) use memory::{MemoryIndexing, SharedMemory, WorkspaceMemory, memory_router};
