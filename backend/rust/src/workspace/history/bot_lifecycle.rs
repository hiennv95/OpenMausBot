use super::*;

impl MessageWriter {
    pub(in crate::workspace) fn delete_bot_data(
        &self,
        held: &WorkspaceLease,
        bot: &str,
        threads: &[String],
    ) -> io::Result<()> {
        self.write(held, |db| {
            for thread in threads {
                for table in [
                    "chat_followups",
                    "messages",
                    "thread_state",
                    "notification_log",
                ] {
                    sql(db.execute(
                        &format!("DELETE FROM {table} WHERE thread_id = ?1"),
                        [thread],
                    ))?;
                }
            }
            sql(db.execute("DELETE FROM memory_files WHERE bot_id = ?1", [bot]))?;
            Ok(())
        })
    }
}
