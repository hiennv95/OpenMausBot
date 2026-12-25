//! Reading what iCloud's CalDAV server answers (RFC 4918 multistatus; pinned Node server/icloud-calendar/xml.ts and
//! caldav.ts): which account this is, where its calendars are, and their names.
use regex::Regex;
use std::sync::LazyLock;
use url::Url;

pub const ORIGIN: &str = "https://caldav.icloud.com/";
/// Deeper than any CalDAV answer; without a bound a hostile one could nest until dropping the tree overflows the stack.
const MAX_DEPTH: usize = 64;

pub const PRINCIPAL: &str = "<d:current-user-principal/>";
pub const HOME: &str = "<c:calendar-home-set/>";
pub const CALENDARS: &str = "<d:displayname/><d:resourcetype/><c:supported-calendar-component-set/><c:calendar-description/><a:calendar-color/>";

/// Whether the Apple ID and password may be sent there.
pub fn trusted(url: &Url) -> bool {
    url.scheme() == "https"
        && url
            .host_str()
            .is_some_and(|host| host == "icloud.com" || host.ends_with(".icloud.com"))
}

pub fn propfind(props: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?><d:propfind xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav" xmlns:a="http://apple.com/ns/ical/"><d:prop>{props}</d:prop></d:propfind>"#
    )
}

#[derive(Clone, Debug, Default)]
struct Node {
    name: String,
    attributes: Vec<(String, String)>,
    children: Vec<Node>,
    text: String,
}

impl Node {
    fn children<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Node> {
        self.children.iter().filter(move |child| child.name == name)
    }

    fn child(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|child| child.name == name)
    }

    fn trimmed(&self) -> Option<&str> {
        Some(crate::js_data::trim(&self.text)).filter(|text| !text.is_empty())
    }
}

/// Text with XML's five entities and character references read; any other entity stays as it is written, so a document
/// type can define none.
fn decode(text: &str) -> String {
    static ENTITY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"&(#x[0-9a-fA-F]+|#[0-9]+|amp|lt|gt|quot|apos);").expect("entity pattern")
    });
    ENTITY
        .replace_all(text, |found: &regex::Captures<'_>| {
            let name = &found[1];
            let character = match name {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ => match name.strip_prefix("#x") {
                    Some(hex) => u32::from_str_radix(hex, 16).ok(),
                    None => name[1..].parse().ok(),
                }
                .and_then(char::from_u32),
            };
            character.map_or_else(|| found[0].to_owned(), String::from)
        })
        .into_owned()
}

fn local(name: &str) -> &str {
    name.split_once(':').map_or(name, |(_, local)| local)
}

fn attributes(source: &str) -> Vec<(String, String)> {
    static ATTRIBUTE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"([^\s=]+)\s*=\s*(?:"([^"]*)"|'([^']*)')"#).expect("attribute pattern")
    });
    ATTRIBUTE
        .captures_iter(source)
        .map(|found| {
            let value = found.get(2).or_else(|| found.get(3));
            (
                local(&found[1]).to_owned(),
                decode(value.map_or("", |value| value.as_str())),
            )
        })
        .collect()
}

fn parse(source: &str) -> Option<Node> {
    static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(?s)<!\[CDATA\[(.*?)\]\]>|<!--.*?-->|<[?!][^>]*>|</\s*([^\s>]+)\s*>|<([^\s/>]+)((?:[^>"']|"[^"]*"|'[^']*')*?)(/?)>|([^<]+)"#,
        )
        .expect("token pattern")
    });
    let mut open = vec![Node::default()];
    for token in TOKEN.captures_iter(source) {
        let depth = open.len();
        let parent = open.last_mut()?;
        if let Some(text) = token.get(1) {
            parent.text.push_str(text.as_str());
        } else if let Some(text) = token.get(6) {
            parent.text.push_str(&decode(text.as_str()));
        } else if let Some(name) = token.get(3) {
            let node = Node {
                name: local(name.as_str()).to_owned(),
                attributes: attributes(&token[4]),
                ..Node::default()
            };
            if token[5].is_empty() {
                if depth == MAX_DEPTH {
                    return None;
                }
                open.push(node);
            } else {
                parent.children.push(node);
            }
        } else if let Some(name) = token.get(2) {
            if depth == 1 || parent.name != local(name.as_str()) {
                return None;
            }
            let closed = open.pop()?;
            open.last_mut()?.children.push(closed);
        }
    }
    let root = open.pop()?;
    open.is_empty().then_some(root)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unreadable {
    NotXml,
    NoResults,
}

impl Unreadable {
    pub fn text(self) -> &'static str {
        match self {
            Self::NotXml => "The iCloud calendar server sent an answer that isn't readable XML.",
            Self::NoResults => "The iCloud calendar server's answer has no list of results.",
        }
    }
}

/// Each result of a 207 answer: its address and the properties it found.
#[derive(Debug)]
pub struct Results(Vec<(String, Node)>);

impl Results {
    pub fn parse(body: &str) -> Result<Self, Unreadable> {
        let root = parse(body).ok_or(Unreadable::NotXml)?;
        let status = root.child("multistatus").ok_or(Unreadable::NoResults)?;
        Ok(Self(
            status
                .children("response")
                .filter_map(|response| {
                    let href = response.child("href")?.trimmed()?.to_owned();
                    let found = response.children("propstat").find(|propstat| {
                        propstat
                            .child("status")
                            .is_some_and(|status| format!("{} ", status.text).contains(" 200 "))
                    })?;
                    let props = found.child("prop")?;
                    Some((href, props.clone()))
                })
                .collect(),
        ))
    }

    fn first_href(&self, property: &str) -> Option<&str> {
        self.0.first()?.1.child(property)?.child("href")?.trimmed()
    }

    pub fn principal(&self) -> Option<&str> {
        self.first_href("current-user-principal")
    }

    pub fn home(&self) -> Option<&str> {
        self.first_href("calendar-home-set")
    }

    /// The names of the calendars that hold events; one without a name goes by its path under `home`.
    pub fn calendar_names(&self, home: &Url) -> Option<Vec<String>> {
        let mut names = Vec::new();
        for (href, props) in &self.0 {
            if props
                .child("resourcetype")
                .and_then(|kind| kind.child("calendar"))
                .is_none()
            {
                continue;
            }
            let kinds: Vec<&Node> = props
                .child("supported-calendar-component-set")
                .into_iter()
                .flat_map(|set| set.children("comp"))
                .collect();
            let holds_events = kinds.iter().any(|kind| {
                kind.attributes
                    .iter()
                    .any(|(name, value)| name == "name" && value.eq_ignore_ascii_case("VEVENT"))
            });
            if !kinds.is_empty() && !holds_events {
                continue;
            }
            let path = home.join(href).ok()?.path().to_owned();
            names.push(
                props
                    .child("displayname")
                    .and_then(Node::trimmed)
                    .map_or(path, str::to_owned),
            );
        }
        Some(names)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = r#"<?xml version="1.0"?>
<multistatus xmlns="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav">
 <response><href>/1/calendars/</href><propstat><prop><resourcetype><collection/></resourcetype></prop><status>HTTP/1.1 200 OK</status></propstat></response>
 <response><href>/1/calendars/home/</href>
  <propstat><prop><calendar-color/></prop><status>HTTP/1.1 404 Not Found</status></propstat>
  <propstat><prop><displayname>Home &amp; <![CDATA[<kids>]]></displayname><resourcetype><collection/><C:calendar/></resourcetype>
   <C:supported-calendar-component-set><C:comp name='VEVENT'/></C:supported-calendar-component-set></prop><status>HTTP/1.1 200 OK</status></propstat></response>
 <response><href>/1/calendars/tasks/</href><propstat><prop><displayname>Reminders</displayname><resourcetype><C:calendar/></resourcetype>
   <C:supported-calendar-component-set><C:comp name="VTODO"/></C:supported-calendar-component-set></prop><status>HTTP/1.1 200 OK</status></propstat></response>
 <response><href>/1/calendars/x/</href><propstat><prop><displayname/><resourcetype><C:calendar/></resourcetype></prop><status>HTTP/1.1 200 OK</status></propstat></response>
</multistatus>"#;

    #[test]
    fn only_event_calendars_are_named() {
        let home = Url::parse("https://p1-caldav.icloud.com/1/calendars/").unwrap();
        assert_eq!(
            Results::parse(LIST).unwrap().calendar_names(&home).unwrap(),
            ["Home & <kids>", "/1/calendars/x/"]
        );
    }

    #[test]
    fn the_account_and_its_home_are_found() {
        let answer = |property: &str| {
            format!(
                "<d:multistatus xmlns:d='DAV:'><d:response><d:href>/</d:href><d:propstat><d:prop><d:{property}><d:href> /1/principal/ </d:href></d:{property}></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"
            )
        };
        let principal = Results::parse(&answer("current-user-principal")).unwrap();
        assert_eq!(principal.principal(), Some("/1/principal/"));
        assert_eq!(principal.home(), None);
        assert_eq!(
            Results::parse(&answer("calendar-home-set")).unwrap().home(),
            Some("/1/principal/")
        );
    }

    #[test]
    fn an_unclosed_or_endlessly_nested_answer_is_refused() {
        for bad in ["<a><b></a>", "<a>", "</a>", &"<a>".repeat(100_000)] {
            assert_eq!(Results::parse(bad).unwrap_err(), Unreadable::NotXml);
        }
        assert_eq!(Results::parse("<a/>").unwrap_err(), Unreadable::NoResults);
        assert_eq!(decode("&#65;&#x42;&#xD800;&evil;"), "AB&#xD800;&evil;");
    }

    #[test]
    fn the_sign_in_goes_to_icloud_over_https_only() {
        let at = |text: &str| trusted(&Url::parse(text).unwrap());
        assert!(at(ORIGIN) && at("https://p12-caldav.icloud.com:443/1/"));
        for elsewhere in [
            "http://caldav.icloud.com/",
            "https://icloud.com.example.com/",
            "https://evilicloud.com/",
            "https://127.0.0.1/",
        ] {
            assert!(!at(elsewhere), "{elsewhere}");
        }
    }
}
