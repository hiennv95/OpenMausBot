//! The pages this server published (pinned Node server/pages/store.ts): pages anyone with the link can open in
//! `published-pages.json`, the one every release reads, and owner-only pages in `owner-pages.json`, which a release
//! before owner-only pages never opens. A record is kept as it was read; only the ones a change touches are rewritten.
use super::page_id;
use serde_json::{Value, json};

pub const PUBLIC_FILE: &str = "published-pages.json";
pub const OWNER_FILE: &str = "owner-pages.json";
/// Larger files are read as no pages, as Node reads a file it cannot parse.
pub const FILE_MAX: usize = 64 * 1024 * 1024;

/// One of the two files. `records` keep every field and the order they were read in.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PageFile {
    pub records: Vec<Value>,
}

impl PageFile {
    /// `PublishedPagesStore.read`: anything but `{ version: 1, pages: [...] }` is no pages, and a record without a page
    /// id, a url and a bot is dropped.
    pub fn parse(text: Option<&[u8]>) -> Self {
        let Some(parsed) =
            text.and_then(|bytes| crate::json_input::from_slice::<Value>(bytes).ok())
        else {
            return Self::default();
        };
        if parsed["version"] != json!(1) {
            return Self::default();
        }
        let Some(pages) = parsed["pages"].as_array() else {
            return Self::default();
        };
        let records = pages
            .iter()
            .filter(|page| {
                page["pageId"].as_str().is_some_and(page_id)
                    && page["url"].is_string()
                    && page["botId"].is_string()
            })
            .cloned()
            .collect();
        Self { records }
    }

    /// `JSON.stringify({ version: 1, pages })`.
    pub fn text(&self) -> String {
        serde_json::to_string(&json!({ "version": 1, "pages": self.records }))
            .expect("page records serialize")
    }

    pub fn get(&self, page: &str) -> Option<&Value> {
        self.records.iter().find(|record| record["pageId"] == page)
    }

    /// The record it removed, or None when it held none (nothing to save then).
    pub fn forget(&mut self, page: &str) -> Option<Value> {
        let at = self
            .records
            .iter()
            .position(|record| record["pageId"] == page)?;
        Some(self.records.remove(at))
    }
}

/// Both files, as `PagesStore` reads them: a public record first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pages {
    pub public: PageFile,
    pub owner: PageFile,
}

/// Which file a change rewrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Which {
    Public,
    Owner,
}

impl Which {
    pub fn file(self) -> &'static str {
        match self {
            Self::Public => PUBLIC_FILE,
            Self::Owner => OWNER_FILE,
        }
    }
}

impl Pages {
    pub fn get(&self, page: &str) -> Option<&Value> {
        self.public.get(page).or_else(|| self.owner.get(page))
    }

    /// `list()`: the public records, then the owner-only ones.
    pub fn list(&self) -> impl Iterator<Item = &Value> {
        self.public.records.iter().chain(self.owner.records.iter())
    }

    /// `forget`: from the public file, else the owner-only one; the record and the file to save.
    pub fn forget(&mut self, page: &str) -> Option<(Value, Which)> {
        if let Some(record) = self.public.forget(page) {
            return Some((record, Which::Public));
        }
        self.owner.forget(page).map(|record| (record, Which::Owner))
    }

    pub fn file(&self, which: Which) -> &PageFile {
        match which {
            Which::Public => &self.public,
            Which::Owner => &self.owner,
        }
    }

    /// True for a page this server keeps for the owner alone (`ownerOnly`).
    pub fn owner_only(&self, page: &str) -> bool {
        self.get(page)
            .is_some_and(|record| record["visibility"] == "owner")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "abcdefghij0123456789";

    #[test]
    fn a_file_that_is_not_version_1_with_pages_reads_as_no_pages() {
        for text in [
            &b"nope"[..],
            br#"{"version":2,"pages":[]}"#,
            br#"{"version":1}"#,
            br#"[1]"#,
        ] {
            assert_eq!(PageFile::parse(Some(text)), PageFile::default());
        }
        assert_eq!(PageFile::parse(None), PageFile::default());
    }

    #[test]
    fn records_without_a_page_id_url_or_bot_are_dropped_and_the_rest_kept_whole() {
        let text = format!(
            r#"{{"version":1,"pages":[null,{{"pageId":"short","url":"u","botId":"b"}},{{"pageId":"{ID}","url":"u","botId":"b","extra":[1],"title":"T"}},{{"pageId":"{ID}","botId":"b"}}]}}"#
        );
        let file = PageFile::parse(Some(text.as_bytes()));
        assert_eq!(file.records.len(), 1);
        assert_eq!(
            file.text(),
            format!(
                r#"{{"version":1,"pages":[{{"pageId":"{ID}","url":"u","botId":"b","extra":[1],"title":"T"}}]}}"#
            )
        );
    }

    #[test]
    fn a_page_is_forgotten_from_the_public_file_first() {
        let record = json!({"pageId": ID, "url": "u", "botId": "b"});
        let mut pages = Pages {
            public: PageFile {
                records: vec![record.clone()],
            },
            owner: PageFile {
                records: vec![
                    json!({"pageId": ID, "url": "o", "botId": "b", "visibility": "owner"}),
                ],
            },
        };
        assert!(!pages.owner_only(ID));
        assert_eq!(pages.forget(ID), Some((record, Which::Public)));
        assert!(pages.owner_only(ID));
        assert_eq!(pages.forget(ID).map(|(_, which)| which), Some(Which::Owner));
        assert_eq!(pages.forget(ID), None);
    }

    #[test]
    fn the_reserved_raw_value_key_is_refused() {
        let text = br#"{"$serde_json::private::RawValue":"{}"}"#;
        assert_eq!(PageFile::parse(Some(text)), PageFile::default());
    }
}
