use std::path::Path;

use serde_json::{Value, json};

use super::*;

fn clock(unix_ms: i64, zone: &str, utc_offset_minutes: i32, generic: Option<&str>) -> TurnClock {
    TurnClock {
        unix_ms,
        zone: zone.to_owned(),
        utc_offset_minutes,
        generic_name: generic.map(str::to_owned),
    }
}

#[test]
fn turn_clock_matches_pinned_node() {
    let cases = [
        (
            clock(1_797_236_146_772, "UTC", 0, None),
            "Current time when this message was sent: Monday, 2026-12-14 08:15 UTC (UTC+00:00).",
        ),
        (
            clock(
                1_797_236_146_772,
                "Asia/Ho_Chi_Minh",
                420,
                Some("Vietnam time"),
            ),
            "Current time when this message was sent: Monday, 2026-12-14 15:15 Asia/Ho_Chi_Minh (Vietnam time, UTC+07:00).",
        ),
        (
            clock(
                1_797_236_146_772,
                "America/Los_Angeles",
                -480,
                Some("Pacific time"),
            ),
            "Current time when this message was sent: Monday, 2026-12-14 00:15 America/Los_Angeles (Pacific time, UTC-08:00).",
        ),
        (
            clock(
                1_783_000_000_000,
                "Europe/London",
                60,
                Some("United Kingdom time"),
            ),
            "Current time when this message was sent: Thursday, 2026-07-02 14:46 Europe/London (UK time, UTC+01:00).",
        ),
        (
            clock(1_783_000_000_000, "Asia/Kolkata", 330, Some("India time")),
            "Current time when this message was sent: Thursday, 2026-07-02 19:16 Asia/Kolkata (India time, UTC+05:30).",
        ),
        (
            clock(1_797_236_146_772, "Etc/GMT+5", -300, None),
            "Current time when this message was sent: Monday, 2026-12-14 03:15 Etc/GMT+5 (UTC-5, UTC-05:00).",
        ),
    ];
    for (clock, expected) in cases {
        assert_eq!(clock::turn_clock_line(&clock), expected);
    }
}

#[test]
fn clip_counts_utf16_like_node() {
    assert_eq!(
        js::clip(&"🐭".repeat(50), 80),
        format!("{}…", "🐭".repeat(39) + "\u{FFFD}")
    );
    assert_eq!(js::peer_name(" a\u{200B}[b]\n c "), "a b c");
}

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn string(&mut self) -> String {
        const PIECES: [&str; 12] = [
            "", "a", "Research", " ", "\n", "🐭", "\u{200B}", "[", "é", "/", "\u{2028}", "General",
        ];
        (0..self.below(6))
            .map(|_| PIECES[self.below(PIECES.len() as u64) as usize])
            .collect()
    }

    fn value(&mut self, depth: u32) -> Value {
        match self.below(if depth > 2 { 5 } else { 7 }) {
            0 => Value::Null,
            1 => json!(self.below(3) == 0),
            2 => json!(self.below(1000)),
            3 | 4 => Value::String(self.string()),
            5 => Value::Array((0..self.below(4)).map(|_| self.value(depth + 1)).collect()),
            _ => {
                const KEYS: [&str; 10] = [
                    "id", "name", "section", "title", "person", "text", "enabled", "members",
                    "lead", "role",
                ];
                Value::Object(
                    (0..self.below(4))
                        .map(|_| {
                            (
                                KEYS[self.below(KEYS.len() as u64) as usize].to_owned(),
                                self.value(depth + 1),
                            )
                        })
                        .collect(),
                )
            }
        }
    }
}

#[test]
fn arbitrary_records_never_panic() {
    const FIELDS: [&str; 16] = [
        "id",
        "threadId",
        "name",
        "title",
        "description",
        "soul",
        "section",
        "defaultBot",
        "chiefOfStaff",
        "managedSections",
        "hidden",
        "replyStyle",
        "cwd",
        "memoryEnabled",
        "toolsOff",
        "approvalMode",
    ];
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    let (mut built, mut refused) = (0, 0);
    for round in 0..5_000 {
        let bots: Vec<PromptBot> = (0..1 + random.below(4))
            .map(|index| {
                let mut record = serde_json::Map::new();
                for field in FIELDS {
                    if random.below(2) == 0 {
                        record.insert(field.to_owned(), random.value(0));
                    }
                }
                if index == 0 {
                    record.insert("id".into(), json!("bot-under-test"));
                }
                PromptBot::from_record(&Value::Object(record))
            })
            .collect();
        let mut config = serde_json::Map::new();
        for field in ["everyBotRules", "profile", "features"] {
            if random.below(2) == 0 {
                config.insert(field.to_owned(), random.value(0));
            }
        }
        let mut sections = serde_json::Map::new();
        for field in ["sections", "contexts", "members", "coordination"] {
            if random.below(2) == 0 {
                sections.insert(field.to_owned(), random.value(0));
            }
        }
        let ws = PromptWorkspace {
            data_dir: Path::new("/nonexistent/omb-prompt-property").to_owned(),
            bots,
            config: PromptConfig::from_record(&Value::Object(config)),
            departments: Departments::from_record(&Value::Object(sections)),
            team_memory: false,
        };
        let text = random.string();
        let input = TurnInput {
            bot_id: if round % 17 == 0 {
                "missing"
            } else {
                "bot-under-test"
            },
            thread_id: "thread",
            cwd: (round % 5 != 0).then_some(Path::new("/nonexistent/omb-prompt-property/task")),
            platform: HostPlatform::MacOs,
            clock: Some(clock(random.next() as i64 >> 20, "UTC", 0, None)),
            text: &text,
            history: TurnHistory {
                transcript: vec![TranscriptLine {
                    role: Role::User,
                    text: random.string(),
                }],
                fresh: random.below(2) == 0,
                ..TurnHistory::default()
            },
            busy_teammates: Vec::new(),
            data_guide: false,
            engine_images: false,
        };
        match build(&ws, &input) {
            Ok(_) => built += 1,
            Err(_) => refused += 1,
        }
    }
    assert!(
        built > 1_000 && refused > 100,
        "built {built}, refused {refused}"
    );
}
