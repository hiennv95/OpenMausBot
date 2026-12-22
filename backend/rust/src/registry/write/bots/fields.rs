use super::*;

/// Save a change to the roster record itself, through the same recoverable transaction as a profile edit.
/// A `None` value removes the key.
pub fn patch_bot_fields(
    lease: &WorkspaceLease,
    bot: &str,
    thread: &str,
    patch: &[(&str, Option<Value>)],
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
                match value {
                    Some(value) => {
                        record.insert((*key).to_owned(), value.clone());
                    }
                    None => {
                        record.shift_remove(*key);
                    }
                }
            }
            Ok(true)
        },
    )
}
