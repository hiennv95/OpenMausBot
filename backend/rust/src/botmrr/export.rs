use super::{Assets, Manifest, PreviewError, install::parse_personal_manifest, key};
use omb_backend::{registry::RequiredApp, template_privacy::TemplatePrivacy};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

const TAGLINE: &str = "A bot shared from MausBot.";
const SUMMARY: &str = "Shared from MausBot. The bot arrives as a new copy with its skills and routines; routines start paused and chat history never travels.";
const OUTCOME: &str = "Recreate this team without copying chat history or private settings.";
pub(crate) const MAX_MARKDOWN: usize = 128 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Bot {
    name: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    soul: String,
    color: String,
    installed_package: Package,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Package {
    id: String,
    agent_key: String,
    required_apps: Vec<RequiredApp>,
}

pub(crate) struct Draft {
    pub id: String,
    pub slug: String,
    pub card: Value,
    pub details: Value,
    pub markdown: String,
}

fn cut(text: &str, maximum: usize) -> &str {
    let mut size = 0;
    for (offset, ch) in text.char_indices() {
        size += ch.len_utf16();
        if size > maximum {
            return &text[..offset];
        }
    }
    text
}

impl Bot {
    pub(crate) fn export(
        mut self,
        id: String,
        mut privacy: TemplatePrivacy<'_>,
    ) -> Result<Draft, PreviewError> {
        let package = &mut self.installed_package;
        let source_bytes = self.name.len()
            + self.title.len()
            + self.description.len()
            + self.soul.len()
            + self.color.len()
            + package.id.len()
            + package.agent_key.len()
            + package
                .required_apps
                .iter()
                .map(|app| app.slug.len() + app.label.len() + app.reason.len())
                .sum::<usize>();
        if source_bytes > MAX_MARKDOWN {
            return Err(PreviewError::TooLarge);
        }
        if !key(&package.id, false)
            || !key(&package.agent_key, true)
            || package.id != privacy.field(&package.id)
            || package.agent_key != privacy.field(&package.agent_key)
            || package.required_apps.len() > 30
        {
            return Err(PreviewError::Invalid);
        }
        let line = if self.title.is_empty() {
            &self.description
        } else {
            &self.title
        };
        let line = line
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or(TAGLINE);
        let mut tagline = if line.encode_utf16().count() > 160 {
            format!("{}…", cut(line, 159).trim_end())
        } else {
            line.to_owned()
        };
        tagline = privacy.field(&tagline);
        let description = self.description.trim();
        let summary = privacy.field(if description.is_empty() {
            SUMMARY
        } else {
            cut(description, 2_000)
        });
        let team_name = privacy.field(cut(self.name.trim(), 60).trim_end());
        let name = privacy.field(self.name.trim());
        let name = name.trim();
        let title = privacy.field(self.title.trim());
        let description = privacy.field(description);
        let soul = privacy.field(self.soul.trim());
        let mut apps: Vec<RequiredApp> = Vec::new();
        for app in std::mem::take(&mut package.required_apps) {
            if app.slug != privacy.field(&app.slug) {
                return Err(PreviewError::Invalid);
            }
            let app = RequiredApp {
                slug: app.slug,
                label: privacy.field(&app.label),
                reason: privacy.field(&app.reason),
                optional: app.optional,
            };
            match apps.iter_mut().find(|existing| existing.slug == app.slug) {
                Some(existing) if existing.optional == Some(true) && app.optional != Some(true) => {
                    *existing = app
                }
                Some(_) => {}
                None => apps.push(app),
            }
        }
        let mut agent = json!({
            "key": package.agent_key, "name": name, "appearance": { "color": self.color },
        });
        for (field, value) in [
            ("title", &title),
            ("description", &description),
            ("soul", &soul),
        ] {
            if !value.is_empty() {
                agent[field] = json!(value);
            }
        }
        let manifest = json!({
            "botmrr": 2, "id": package.id, "release": "1.0.0", "name": name,
            "tagline": tagline, "summary": summary, "category": "Community",
            "author": { "name": "Community" }, "license": "Unspecified",
            "outcomes": [OUTCOME], "setupMinutes": (1 + apps.len() * 2).max(2),
            "requirements": { "apps": apps, "capabilities": [] },
            "team": { "name": team_name }, "agents": [agent],
        });
        let heading = if title.is_empty() {
            format!("### {name}")
        } else {
            format!("### {name} ({title})")
        };
        let bot = [heading.as_str(), description.as_str(), soul.as_str()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        let connections = if apps.is_empty() {
            "None. Each person connects their own accounts.".to_owned()
        } else {
            apps.iter()
                .map(|app| format!("- {}: {}", app.label, app.reason))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let markdown = format!(
            "---\n{manifest}\n---\n\n# {name}\n\n{tagline}\n\n## Activation\n\nAdd this bot in MausBot with + → Import… and this folder's link, or give this file and its skills folder to any AI agent and ask it to work as this bot.\n\n## Mission\n\n{summary}\n\n## Outcomes\n\n- {OUTCOME}\n\n## Connections\n\n{connections}\n\n## Team\n\n{bot}\n\n## Chief of Staff\n\nNone.\n\n## Routines\n\nNone.\n\n## Completion rule\n\nNothing here holds chats, memory, keys or passwords. Routines arrive paused, and each app is connected with the person's own account.\n"
        );
        if markdown.len() > MAX_MARKDOWN {
            return Err(PreviewError::TooLarge);
        }
        let counts = privacy.counts();
        let mut stamp = json!({ "redacted": privacy.redacted_fields() });
        if counts.paths + counts.emails + counts.phones + counts.names > 0 {
            stamp["scrubbed"] = json!({ "paths": counts.paths, "emails": counts.emails, "phones": counts.phones, "names": counts.names });
        }
        if privacy.contains_credential() {
            stamp["secret"] = json!(true);
        }
        Draft::reopen(id, std::mem::take(&mut package.id), markdown, stamp)
    }
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

impl Draft {
    pub(crate) fn new_id() -> String {
        Uuid::new_v4().simple().to_string()[..16].to_owned()
    }

    pub(crate) fn zip(&self) -> Vec<u8> {
        let filename = format!("{}/bot.md", self.slug);
        let name_length = u16::try_from(filename.len()).expect("validated package id");
        let bytes = self.markdown.as_bytes();
        let size = u32::try_from(bytes.len()).expect("bounded template");
        let checksum = crc32(bytes);
        let offset = 30 + u32::from(name_length) + size;
        let mut zip = Vec::with_capacity(bytes.len() + filename.len() * 2 + 98);

        let mut local = [0; 30];
        local[..4].copy_from_slice(b"PK\x03\x04");
        local[4..6].copy_from_slice(&20u16.to_le_bytes());
        local[6..8].copy_from_slice(&0x0800u16.to_le_bytes());
        local[14..18].copy_from_slice(&checksum.to_le_bytes());
        local[18..22].copy_from_slice(&size.to_le_bytes());
        local[22..26].copy_from_slice(&size.to_le_bytes());
        local[26..28].copy_from_slice(&name_length.to_le_bytes());

        let mut central = [0; 46];
        central[..4].copy_from_slice(b"PK\x01\x02");
        central[4..6].copy_from_slice(&20u16.to_le_bytes());
        central[6..32].copy_from_slice(&local[4..]);

        let mut end = [0; 22];
        end[..4].copy_from_slice(b"PK\x05\x06");
        end[8..10].copy_from_slice(&1u16.to_le_bytes());
        end[10..12].copy_from_slice(&1u16.to_le_bytes());
        end[12..16].copy_from_slice(&(46 + u32::from(name_length)).to_le_bytes());
        end[16..20].copy_from_slice(&offset.to_le_bytes());

        for part in [
            &local[..],
            filename.as_bytes(),
            bytes,
            &central,
            filename.as_bytes(),
            &end,
        ] {
            zip.extend_from_slice(part);
        }
        zip
    }

    pub(crate) fn reopen(
        id: String,
        slug: String,
        markdown: String,
        stamp: Value,
    ) -> Result<Self, PreviewError> {
        parse_personal_manifest(&markdown, &mut |_, _| Err(PreviewError::Invalid))?;
        let manifest = super::frontmatter::read(&markdown)?;
        if manifest.get("id").and_then(Value::as_str) != Some(slug.as_str()) {
            return Err(PreviewError::Invalid);
        }
        let details = serde_json::from_value::<Manifest>(Value::Object(manifest))
            .map_err(|_| PreviewError::Invalid)?
            .details(
                "bot",
                &mut Assets {
                    read: |_: &str, _: usize| Err(PreviewError::Invalid),
                    used: Default::default(),
                    bytes: markdown.len(),
                    expanded_pictures: 0,
                },
            )?["details"]
            .take();
        let mut card = json!({
            "id": id, "scope": "bot", "name": details["name"],
            "tagline": if details["tagline"] == TAGLINE { json!("") } else { details["tagline"].clone() },
            "avatars": [{ "key": details["bots"][0]["key"], "name": details["bots"][0]["name"], "color": details["bots"][0]["color"] }],
            "counts": { "bots": 1, "skills": 0, "routines": 0, "apps": details["apps"].as_array().expect("projected apps").len() },
            "redacted": stamp["redacted"], "skipped": [], "status": "draft", "fallback": "unavailable",
        });
        for key in ["scrubbed", "secret"] {
            if let Some(value) = stamp.get(key) {
                card[key] = value.clone();
            }
        }
        Ok(Self {
            id,
            slug,
            card,
            details,
            markdown,
        })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn crc32_matches_the_ieee_check_value() {
        assert_eq!(super::crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(super::crc32(b""), 0);
        assert_eq!(super::crc32(b"bot.md"), crc32fast_reference(b"bot.md"));
    }

    fn crc32fast_reference(bytes: &[u8]) -> u32 {
        let mut table = [0u32; 256];
        for (n, slot) in table.iter_mut().enumerate() {
            let mut c = n as u32;
            for _ in 0..8 {
                c = if c & 1 == 1 {
                    0xEDB8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
            *slot = c;
        }
        !bytes.iter().fold(!0u32, |c, &b| {
            table[((c ^ u32::from(b)) & 0xFF) as usize] ^ (c >> 8)
        })
    }

    use super::*;

    fn bot(apps: Vec<RequiredApp>) -> Bot {
        Bot {
            name: "Helper".to_owned(),
            title: "Lead".to_owned(),
            description: "Does things".to_owned(),
            soul: "Be kind".to_owned(),
            color: "blue".to_owned(),
            installed_package: Package {
                id: "helper".to_owned(),
                agent_key: "helper".to_owned(),
                required_apps: apps,
            },
        }
    }

    fn app(slug: &str, optional: Option<bool>) -> RequiredApp {
        RequiredApp {
            slug: slug.to_owned(),
            label: format!("{slug} app"),
            reason: "Needed".to_owned(),
            optional,
        }
    }

    fn privacy() -> TemplatePrivacy<'static> {
        TemplatePrivacy::new([], "helper", &[])
    }

    #[test]
    fn export_builds_a_reopenable_draft_and_zip() {
        let draft = bot(vec![app("mail", None)])
            .export("draft-1".to_owned(), privacy())
            .unwrap();
        assert_eq!(draft.slug, "helper");
        assert_eq!(draft.card["scope"], json!("bot"));
        assert_eq!(draft.card["counts"]["apps"], json!(1));
        assert!(draft.markdown.contains("## Activation"));
        assert!(draft.markdown.contains("- mail app: Needed"));

        let zip = draft.zip();
        assert!(zip.starts_with(b"PK\x03\x04"));
        let name = format!("{}/bot.md", draft.slug);
        assert!(
            zip.windows(name.len())
                .any(|window| window == name.as_bytes())
        );
        assert!(zip[zip.len() - 22..].starts_with(b"PK\x05\x06"));
        assert_eq!(Draft::new_id().len(), 16);
    }

    #[test]
    fn duplicate_apps_prefer_the_required_copy() {
        let draft = bot(vec![
            app("mail", Some(true)),
            app("mail", Some(false)),
            app("chat", None),
        ])
        .export("draft-1".to_owned(), privacy())
        .unwrap();
        let apps = draft.details["apps"].as_array().unwrap();
        assert_eq!(apps.len(), 2);
        assert!(draft.markdown.contains("- mail app: Needed"));
    }

    #[test]
    fn long_titles_truncate_and_empty_ones_fall_back() {
        let mut long = bot(vec![]);
        long.title = format!("{} tail", "x".repeat(170));
        let draft = long.export("draft-1".to_owned(), privacy()).unwrap();
        let tagline = draft.card["tagline"].as_str().unwrap();
        assert!(tagline.ends_with('…'));
        assert!(tagline.encode_utf16().count() <= 160);

        let mut bare = bot(vec![]);
        bare.title = String::new();
        bare.description = String::new();
        let draft = bare.export("draft-1".to_owned(), privacy()).unwrap();
        assert!(draft.markdown.contains("Shared from MausBot."));
        assert!(draft.markdown.contains("None. Each person connects"));
    }

    #[test]
    fn invalid_packages_and_oversized_sources_fail() {
        let mut bad = bot(vec![]);
        bad.installed_package.id = "Bad Id".to_owned();
        assert!(matches!(
            bad.export("draft-1".to_owned(), privacy()),
            Err(PreviewError::Invalid)
        ));

        let mut huge = bot(vec![]);
        huge.soul = "x".repeat(MAX_MARKDOWN + 1);
        assert!(matches!(
            huge.export("draft-1".to_owned(), privacy()),
            Err(PreviewError::TooLarge)
        ));

        let many = bot((0..31)
            .map(|index| app(&format!("app{index}"), None))
            .collect());
        assert!(matches!(
            many.export("draft-1".to_owned(), privacy()),
            Err(PreviewError::Invalid)
        ));

        assert!(
            Draft::reopen(
                "draft-1".to_owned(),
                "other".to_owned(),
                "# nope".to_owned(),
                json!({})
            )
            .is_err()
        );
    }
}
