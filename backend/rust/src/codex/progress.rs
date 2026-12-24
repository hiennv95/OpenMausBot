//! Codex's `item/fileChange/patchUpdated`: the patch so far, file by file. Pinned Node: `codexPatchProgress` in `tool-progress.ts`.
use super::text::{slice_utf16, trim, utf16_len};
use serde_json::{Value, json};

/// A path's last part, without control characters and at most 60 characters: never a whole path on the wire.
fn progress_file(path: &Value) -> Option<String> {
    let path = path.as_str()?.trim_end_matches(['\\', '/']);
    let name: String = path
        .rsplit(['\\', '/'])
        .next()?
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    let name = trim(&name);
    if name.is_empty() {
        return None;
    }
    Some(if utf16_len(name) > 60 {
        format!("{}…", slice_utf16(name, 57))
    } else {
        name.to_owned()
    })
}

/// The `turn.progress` fields for the patch so far; every file new is a write, anything else an edit.
pub(super) fn patch(params: &Value) -> Option<Value> {
    let changes = params["changes"]
        .as_array()
        .filter(|changes| !changes.is_empty())?;
    let bytes: usize = changes
        .iter()
        .map(|change| change["diff"].as_str().map_or(0, str::len))
        .sum();
    let activity = if changes.iter().all(|change| change["kind"]["type"] == "add") {
        "write"
    } else {
        "edit"
    };
    let mut report = json!({"type": "turn.progress", "activity": activity, "bytes": bytes});
    if let Some(file) = progress_file(&changes[0]["path"]) {
        report["file"] = json!(file);
    }
    if let Some(id) = params["itemId"].as_str() {
        report["itemId"] = json!(id);
    }
    Some(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_patch_reports_its_size_its_file_and_whether_it_is_new() {
        let all_new = json!({"itemId": "p1", "changes": [{"path": "/w/web/index.html", "kind": {"type": "add"}, "diff": "+++"}, {"path": "/w/b", "kind": {"type": "add"}, "diff": "é"}]});
        assert_eq!(
            patch(&all_new),
            Some(
                json!({"type": "turn.progress", "activity": "write", "bytes": 5, "file": "index.html", "itemId": "p1"})
            )
        );
        let mixed = json!({"changes": [{"path": "dir/", "kind": {"type": "update"}}, {"path": "x", "kind": {"type": "add"}}]});
        assert_eq!(
            patch(&mixed),
            Some(json!({"type": "turn.progress", "activity": "edit", "bytes": 0, "file": "dir"}))
        );
        assert_eq!(patch(&json!({"changes": []})), None);
        assert_eq!(patch(&json!({})), None);
        let long = format!("/w/{}", "a".repeat(70));
        let file = patch(&json!({"changes": [{"path": long, "kind": {"type": "add"}}]}))
            .expect("report")["file"]
            .as_str()
            .expect("file")
            .to_owned();
        assert_eq!(utf16_len(&file), 58);
        assert!(file.ends_with('…'));
    }
}
