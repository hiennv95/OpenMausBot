use rusqlite::Connection;
use std::{
    fs, io,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

/// Pinned Node's `package.json` version; its data-format marker records who wrote the folder.
pub(super) const WRITTEN_BY: &str = "0.1.213";
const MESSAGES_SCHEMA: &str = include_str!("first_bot_messages.sql");
const GREETING: &str = "I'm here to be your Chief of Staff. I can manage your other bots. Task me with anything. I'll make sure it gets to the right bot. I'm taking a look around to see if there's anything I can pick up for you. I'll follow up in a moment.";

fn sql(result: rusqlite::Result<impl Sized>) -> io::Result<()> {
    result.map(drop).map_err(io::Error::other)
}

/// Writes the four files pinned Node leaves in a new place that the chat needs: its MausBot and Chief of Staff,
/// the bot's first thread with the seeded greeting, the default-bot index and the data-format marker.
pub(super) fn create(directory: &Path) -> io::Result<()> {
    let at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_millis();
    let (bot, thread, greeting) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let greeted = at + 20;
    let staging = directory.join(".first-bot");
    fs::create_dir_all(&staging)?;

    let database = staging.join("messages.db");
    {
        let db = Connection::open(&database).map_err(io::Error::other)?;
        sql(db.pragma_update(None, "journal_mode", "WAL"))?;
        sql(db.execute_batch(MESSAGES_SCHEMA))?;
        let text = format!("Hey! I'm MausBot. I'm new here. {GREETING}");
        let row = format!(
            concat!(
                r#"{{"id":"{id}","at":{at},"parentId":null,"role":"bot","kind":"options","text":"{text}","#,
                r#""helperIntro":true,"card":{{"title":"Hey! I'm MausBot. I'm new here.","subtitle":"{greeting}","#,
                r#""options":["What are my bots up to?","Set up a bot for my inbox","Make me a morning routine","#,
                r#""How do I connect my email?"],"fixedOptions":true}}}}"#
            ),
            id = greeting,
            at = greeted,
            text = text,
            greeting = GREETING,
        );
        sql(db.execute(
            "INSERT INTO messages (thread_id, id, at, role, kind, text, json) VALUES (?1, ?2, ?3, 'bot', 'options', ?4, ?5)",
            (thread.to_string(), greeting.to_string(), greeted as i64, &text, &row),
        ))?;
        sql(db.execute(
            "INSERT INTO thread_state (thread_id, active_leaf_id) VALUES (?1, ?2)",
            (thread.to_string(), greeting.to_string()),
        ))?;
    }

    fs::write(
        staging.join("default-bot.json"),
        format!(r#"{{"v":1,"places":{{"":"{bot}"}}}}"#),
    )?;
    fs::write(
        staging.join("bots.json"),
        format!(
            concat!(
                r#"[{{"id":"{bot}","threadId":"{thread}","name":"MausBot","title":"","description":"","soul":"","#,
                r#""soulHash":"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855","notifications":true,"#,
                r#""color":"chrome","unread":false,"modelSelection":{{"instanceId":"","model":""}},"resumeCursors":{{}},"#,
                r#""createdAt":{at},"tasks":[{{"threadId":"{thread}","title":"New thread","createdAt":{at},"#,
                r#""updatedAt":{greeted},"resumeCursors":{{}},"unread":false}}],"chiefOfStaff":true,"hidden":false,"defaultBot":{{}}}}]"#
            ),
            bot = bot,
            thread = thread,
            at = at,
            greeted = greeted,
        ),
    )?;
    let written = jiff_free_timestamp(at);
    fs::write(
        staging.join("data-format.json"),
        format!(
            "{{\n  \"format\": 2,\n  \"writtenBy\": \"{WRITTEN_BY}\",\n  \"writtenAt\": \"{written}\"\n}}\n"
        ),
    )?;

    for name in [
        "messages.db",
        "default-bot.json",
        "bots.json",
        "data-format.json",
    ] {
        fs::rename(staging.join(name), directory.join(name))?;
    }
    fs::remove_dir_all(&staging)
}

pub(super) fn stamp_format(directory: &Path, format: u8) -> io::Result<()> {
    use std::io::Write;
    let at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_millis();
    let mut staged = tempfile::NamedTempFile::new_in(directory)?;
    write!(
        staged,
        "{{\n  \"format\": {format},\n  \"writtenBy\": \"{WRITTEN_BY}\",\n  \"writtenAt\": \"{}\"\n}}\n",
        jiff_free_timestamp(at)
    )?;
    staged.as_file().sync_all()?;
    staged
        .persist(directory.join("data-format.json"))
        .map_err(|error| error.error)?;
    fs::File::open(directory)?.sync_all()
}

fn jiff_free_timestamp(millis: u128) -> String {
    let seconds = (millis / 1000) as i64;
    let (days, rest) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60,
        millis % 1000
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn written_by_is_the_package_version() {
        let package = include_str!("../../../../package.json");
        let version = package
            .split_once("\"version\": \"")
            .and_then(|(_, rest)| rest.split_once('"'))
            .map(|(version, _)| version);
        assert_eq!(Some(super::WRITTEN_BY), version);
    }
}
