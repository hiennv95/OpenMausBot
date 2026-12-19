use super::*;

/// Save a validated profile patch through the same recoverable transaction as a turn edit.
pub fn patch_bot_profile(
    lease: &WorkspaceLease,
    bot: &str,
    thread: &str,
    patch: &serde_json::Map<String, Value>,
) -> io::Result<()> {
    update_bot_turn_record(
        lease,
        bot,
        thread,
        |_| {},
        |_, record| {
            let record = record
                .as_object_mut()
                .ok_or_else(|| invalid("invalid bot"))?;
            for (key, value) in patch {
                if matches!(key.as_str(), "avatarUrl" | "voicePlaybackRate") && value.is_null() {
                    record.shift_remove(key);
                } else {
                    record.insert(key.clone(), value.clone());
                }
            }
            Ok(true)
        },
    )
}
