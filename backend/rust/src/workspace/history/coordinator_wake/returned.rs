use super::Coordinator;
use crate::workspace::bot_files::ledger::Node;
use omb_backend::runtime_record::Rec;
use serde_json::Value;

impl Coordinator {
    /// What a finished row's turn attached, as the chips of a result line.
    pub(in crate::workspace) fn returned_chips(
        &self,
        directory: &std::path::Path,
        child: &Rec,
    ) -> Vec<Value> {
        self.files.returned_with(directory, &Node::of(child), false)
    }
}
