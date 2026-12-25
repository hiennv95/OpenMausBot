//! Where a GitHub link's template lives, by the rules of pinned Node `server/share-github.ts` (`githubTemplateSource`) and,
//! for whether a refused link might name a private repository, `server/share-github-repo.ts` (`repoFolderOf`).
//!
//! Security invariant: only an https link to github.com or raw.githubusercontent.com is read, with no user, password or
//! port, and every part of its path is a plain name (letters, digits, `.`, `_`, `-`, never `.` or `..`). Every address
//! this module hands out is the raw.githubusercontent.com origin followed by such names, so the link's own text never
//! becomes a host, a scheme or a port.
use std::borrow::Cow;
use url::Url;

pub const RAW_ORIGIN: &str = "https://raw.githubusercontent.com";

const BOT_ONLY: &[&str] = &["bot.md"];
const TEAM_ONLY: &[&str] = &["team.md"];
const FOLDER_MANIFESTS: &[&str] = &["bot.md", "team.md"];
const REPOSITORY_FILES: &[&str] = &["bot.md", "team.md", "botmrr.md", "team.mausteam.json"];
const UNREADABLE: &str = "That GitHub link isn't one MausBot can read.";
const NOT_A_TEMPLATE: &str =
    "Paste a GitHub link to a repository, a template folder, a bot.md or a team.md.";

/// A refusal in the words and status Node answers with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub status: u16,
    pub message: Cow<'static, str>,
}

impl Refusal {
    pub const fn new(status: u16, message: &'static str) -> Self {
        Refusal {
            status,
            message: Cow::Borrowed(message),
        }
    }
}

/// One place to look for a manifest: the address of a folder on raw.githubusercontent.com and the file names to try there,
/// in order.
#[derive(Debug, PartialEq, Eq)]
pub struct Folder {
    pub base: String,
    pub names: &'static [&'static str],
}

#[derive(Debug, PartialEq, Eq)]
pub enum Source {
    Folders(Vec<Folder>),
    /// An older single file: a BotMRR Markdown playbook or a package JSON.
    File {
        url: String,
        name: String,
    },
}

fn js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// `text` without the whitespace JavaScript's `String.prototype.trim` removes.
pub fn js_trim(text: &str) -> &str {
    text.trim_matches(js_space)
}

fn first_units(text: &str, units: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        let width = c.len_utf16();
        if used + width > units {
            if used < units {
                out.push('\u{fffd}');
            }
            break;
        }
        out.push(c);
        used += width;
    }
    out
}

/// The link an import request names: trimmed as JavaScript trims, at most 2000 UTF-16 units; `None` when nothing is left.
pub fn prepare(raw: &str) -> Option<String> {
    let link = js_trim(raw);
    (!link.is_empty()).then(|| first_units(link, 2_000))
}

fn decode(part: &str) -> Option<String> {
    let bytes = part.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%' {
            let hex = bytes.get(at + 1..at + 3)?;
            let high = char::from(hex[0]).to_digit(16)?;
            let low = char::from(hex[1]).to_digit(16)?;
            out.push(u8::try_from(high * 16 + low).ok()?);
            at += 3;
        } else {
            out.push(bytes[at]);
            at += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn parts_of(url: &Url) -> Option<Vec<String>> {
    url.path()
        .split('/')
        .filter(|part| !part.is_empty())
        .map(decode)
        .collect()
}

fn safe_segment(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn join(owner: &str, repo: &str, reference: &str, path: &[&str]) -> String {
    let mut url = format!("{RAW_ORIGIN}/{owner}/{repo}/{reference}");
    for part in path {
        url.push('/');
        url.push_str(part);
    }
    url
}

fn file_source(owner: &str, repo: &str, reference: &str, path: &[&str]) -> Result<Source, Refusal> {
    let Some((&name, folder)) = path.split_last() else {
        return Err(Refusal::new(400, NOT_A_TEMPLATE));
    };
    let manifest = match name {
        "bot.md" => Some(BOT_ONLY),
        "team.md" => Some(TEAM_ONLY),
        _ => None,
    };
    if let Some(names) = manifest {
        return Ok(Source::Folders(vec![Folder {
            base: join(owner, repo, reference, folder),
            names,
        }]));
    }
    if !name.ends_with(".md") && !name.ends_with(".json") {
        return Err(Refusal::new(
            400,
            "The link must point to a template folder, a bot.md or a team.md.",
        ));
    }
    Ok(Source::File {
        url: join(owner, repo, reference, path),
        name: name.to_owned(),
    })
}

/// Where the template a link names lives.
pub fn source(input: &str) -> Result<Source, Refusal> {
    let Ok(url) = Url::parse(js_trim(input)) else {
        return Err(Refusal::new(
            400,
            "Paste a GitHub link to a template folder.",
        ));
    };
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
    {
        return Err(Refusal::new(
            400,
            "Only public https GitHub links can be imported.",
        ));
    }
    let Some(parts) = parts_of(&url).filter(|parts| parts.iter().all(|part| safe_segment(part)))
    else {
        return Err(Refusal::new(400, UNREADABLE));
    };
    let part = |index: usize| parts.get(index).map(String::as_str);
    match url.host_str() {
        Some("github.com" | "www.github.com") => {
            if let (Some(owner), Some(repo)) = (part(0), part(1)) {
                let rest: Vec<&str> = parts.iter().skip(4).map(String::as_str).collect();
                match (part(2), part(3)) {
                    (None, _) => {
                        return Ok(Source::Folders(
                            ["main", "master"]
                                .into_iter()
                                .map(|branch| Folder {
                                    base: join(owner, repo, branch, &[]),
                                    names: REPOSITORY_FILES,
                                })
                                .collect(),
                        ));
                    }
                    (Some("tree"), Some(reference)) => {
                        return Ok(Source::Folders(vec![Folder {
                            base: join(owner, repo, reference, &rest),
                            names: if rest.is_empty() {
                                REPOSITORY_FILES
                            } else {
                                FOLDER_MANIFESTS
                            },
                        }]));
                    }
                    (Some("blob" | "raw"), Some(reference)) if !rest.is_empty() => {
                        return file_source(owner, repo, reference, &rest);
                    }
                    _ => (),
                }
            }
        }
        Some("raw.githubusercontent.com") if parts.len() >= 4 => {
            let path: Vec<&str> = parts.iter().skip(3).map(String::as_str).collect();
            return file_source(&parts[0], &parts[1], &parts[2], &path);
        }
        _ => (),
    }
    Err(Refusal::new(400, NOT_A_TEMPLATE))
}

/// The name a template folder is known by when its manifest has no id: the last part of its address.
pub fn folder_name(base: &str) -> &str {
    base.rsplit('/').next().unwrap_or(base)
}

fn owner_name(value: &str) -> bool {
    let bytes = value.as_bytes();
    (1..=39).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
}

fn repo_name(value: &str) -> bool {
    (1..=100).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn plain_name(value: &str) -> bool {
    let bytes = value.as_bytes();
    (1..=100).contains(&bytes.len())
        && (bytes[0].is_ascii_alphanumeric() || matches!(bytes[0], b'_' | b'-'))
        && bytes[1..]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

/// Whether `link` names a repository, a folder or a bot.md or team.md on github.com that a GitHub connection could read
/// when it is private.
pub fn repository_link(link: &str) -> bool {
    let Ok(url) = Url::parse(js_trim(link)) else {
        return false;
    };
    if url.scheme() != "https"
        || !matches!(url.host_str(), Some("github.com" | "www.github.com"))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
    {
        return false;
    }
    let Some(parts) = parts_of(&url) else {
        return false;
    };
    let [owner, repo, rest @ ..] = parts.as_slice() else {
        return false;
    };
    if !owner_name(owner) || !repo_name(repo) {
        return false;
    }
    let path = rest.get(2..).unwrap_or(&[]);
    if !path.iter().all(|part| plain_name(part)) {
        return false;
    }
    let Some(kind) = rest.first() else {
        return true;
    };
    if !rest.get(1).is_some_and(|reference| plain_name(reference)) {
        return false;
    }
    match kind.as_str() {
        "tree" => true,
        "blob" => path
            .last()
            .is_some_and(|last| last.as_str() == "bot.md" || last.as_str() == "team.md"),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RAW: &str = "https://raw.githubusercontent.com";

    fn folders(link: &str) -> Vec<(String, Vec<&'static str>)> {
        match source(link).unwrap() {
            Source::Folders(folders) => folders
                .into_iter()
                .map(|folder| (folder.base, folder.names.to_vec()))
                .collect(),
            other => panic!("{other:?}"),
        }
    }

    fn refused(link: &str) -> (u16, String) {
        let refusal = source(link).unwrap_err();
        (refusal.status, refusal.message.into_owned())
    }

    #[test]
    fn the_origin_is_the_raw_host() {
        assert_eq!(RAW_ORIGIN, RAW);
    }

    #[test]
    fn a_folder_link_looks_for_bot_md_or_team_md_in_it() {
        assert_eq!(
            folders("https://github.com/acme/teams/tree/3f81576/teams/sales-desk"),
            [(
                format!("{RAW}/acme/teams/3f81576/teams/sales-desk"),
                vec!["bot.md", "team.md"]
            )]
        );
        assert_eq!(
            folders("https://www.github.com/acme/teams/tree/main"),
            [(
                format!("{RAW}/acme/teams/main"),
                vec!["bot.md", "team.md", "botmrr.md", "team.mausteam.json"]
            )]
        );
    }

    #[test]
    fn a_repository_link_tries_main_then_master_with_the_older_files_too() {
        let names = vec!["bot.md", "team.md", "botmrr.md", "team.mausteam.json"];
        assert_eq!(
            folders("https://github.com/acme/teams"),
            [
                (format!("{RAW}/acme/teams/main"), names.clone()),
                (format!("{RAW}/acme/teams/master"), names.clone())
            ]
        );
        assert_eq!(folders("https://github.com/acme/teams/?x=1#top").len(), 2);
        assert_eq!(folders("https://github.com/acme/teams.git/").len(), 2);
    }

    #[test]
    fn a_link_to_a_manifest_looks_for_that_manifest_only() {
        assert_eq!(
            folders("https://github.com/acme/teams/blob/main/teams/helper/bot.md"),
            [(
                format!("{RAW}/acme/teams/main/teams/helper"),
                vec!["bot.md"]
            )]
        );
        assert_eq!(
            folders("https://github.com/acme/teams/raw/main/team.md"),
            [(format!("{RAW}/acme/teams/main"), vec!["team.md"])]
        );
        assert_eq!(
            folders(&format!("{RAW}/acme/teams/main/a/b/team.md")),
            [(format!("{RAW}/acme/teams/main/a/b"), vec!["team.md"])]
        );
    }

    #[test]
    fn an_older_single_file_is_read_whole() {
        assert_eq!(
            source(&format!("{RAW}/acme/teams/main/packages/sales.md")).unwrap(),
            Source::File {
                url: format!("{RAW}/acme/teams/main/packages/sales.md"),
                name: "sales.md".into()
            }
        );
        assert_eq!(
            source("https://github.com/acme/teams/blob/v1.2/x/crew.openmaus.json").unwrap(),
            Source::File {
                url: format!("{RAW}/acme/teams/v1.2/x/crew.openmaus.json"),
                name: "crew.openmaus.json".into()
            }
        );
    }

    #[test]
    fn a_link_is_trimmed_as_javascript_trims_it() {
        assert_eq!(
            folders("\u{feff} https://github.com/acme/teams\u{a0}\n").len(),
            2
        );
        assert_eq!(
            refused("\u{85}https://github.com/acme/teams"),
            (400, "Paste a GitHub link to a template folder.".into())
        );
        assert_eq!(prepare("  \u{feff}\u{2028} "), None);
        assert_eq!(prepare(" x \u{85}").as_deref(), Some("x \u{85}"));
    }

    #[test]
    fn a_link_is_cut_at_2000_utf16_units_and_a_split_pair_becomes_a_replacement_character() {
        let long = format!("https://github.com/{}", "a".repeat(3000));
        assert_eq!(prepare(&long).unwrap().len(), 2000);
        let cut = format!("{}\u{1F600}", "a".repeat(1999));
        assert_eq!(
            prepare(&cut).unwrap(),
            format!("{}\u{fffd}", "a".repeat(1999))
        );
        let whole = format!("{}\u{1F600}", "a".repeat(1998));
        assert_eq!(prepare(&whole).unwrap(), whole);
    }

    #[test]
    fn links_that_are_not_public_https_github_are_refused_in_node_words() {
        let public = "Only public https GitHub links can be imported.";
        let unreadable = "That GitHub link isn't one MausBot can read.";
        let none = "Paste a GitHub link to a repository, a template folder, a bot.md or a team.md.";
        for (link, expected) in [
            (
                "not a link",
                (400, "Paste a GitHub link to a template folder."),
            ),
            ("", (400, "Paste a GitHub link to a template folder.")),
            (
                "github.com/acme/teams",
                (400, "Paste a GitHub link to a template folder."),
            ),
            ("http://github.com/acme/teams", (400, public)),
            ("ftp://github.com/acme/teams", (400, public)),
            ("https://user@github.com/acme/teams", (400, public)),
            ("https://user:pw@github.com/acme/teams", (400, public)),
            ("https://github.com:8443/acme/teams", (400, public)),
            (
                "https://github.com/acme/teams/tree/main/a%2F..%2Fb",
                (400, unreadable),
            ),
            (
                "https://github.com/acme/teams/tree/main/%E0%A4%A",
                (400, unreadable),
            ),
            (
                "https://github.com/acme/teams/tree/main/%FF",
                (400, unreadable),
            ),
            (
                "https://github.com/acme/teams/tree/main/a%20b",
                (400, unreadable),
            ),
            ("https://github.com/acme/te%00ams", (400, unreadable)),
            (
                "https://github.com/acme/teams/tree/main/a%252e%252e",
                (400, unreadable),
            ),
            ("https://gitlab.com/acme/teams", (400, none)),
            ("https://github.com.evil.example/acme/teams", (400, none)),
            ("https://github.com./acme/teams", (400, none)),
            ("https://api.github.com/acme/teams", (400, none)),
            ("https://github.com/", (400, none)),
            ("https://github.com/acme", (400, none)),
            ("https://github.com/acme/teams/tree", (400, none)),
            ("https://github.com/acme/teams/blob/main", (400, none)),
            ("https://github.com/acme/teams/issues/3", (400, none)),
            (
                "https://raw.githubusercontent.com/acme/teams/main",
                (400, none),
            ),
            (
                "https://github.com/acme/teams/blob/main/run.sh",
                (
                    400,
                    "The link must point to a template folder, a bot.md or a team.md.",
                ),
            ),
            (
                "https://github.com/acme/teams/blob/main/notes.txt",
                (
                    400,
                    "The link must point to a template folder, a bot.md or a team.md.",
                ),
            ),
        ] {
            assert_eq!(refused(link), (expected.0, expected.1.to_owned()), "{link}");
        }
    }

    #[test]
    fn dot_segments_are_resolved_before_any_name_is_read() {
        assert_eq!(
            folders("https://github.com/acme/teams/tree/main/a/../b"),
            [(
                format!("{RAW}/acme/teams/main/b"),
                vec!["bot.md", "team.md"]
            )]
        );
        assert_eq!(
            folders("https://github.com/acme/teams/tree/main/%2e%2e/b").len(),
            1
        );
    }

    #[test]
    fn a_percent_escape_decodes_once_to_a_plain_name() {
        assert_eq!(
            folders("https://github.com/acme/te%61ms/tree/ma%69n/s%2Dd"),
            [(
                format!("{RAW}/acme/teams/main/s-d"),
                vec!["bot.md", "team.md"]
            )]
        );
    }

    #[test]
    fn the_folder_name_stands_in_for_a_missing_id() {
        assert_eq!(
            folder_name(&format!("{RAW}/acme/teams/main/night-desk")),
            "night-desk"
        );
        assert_eq!(folder_name(&format!("{RAW}/acme/teams/main")), "main");
    }

    #[test]
    fn a_refused_link_that_may_name_a_private_repository_is_told_so() {
        for link in [
            "https://github.com/acme/crew",
            "https://www.github.com/acme/crew/",
            "https://github.com/acme/crew/tree/main",
            "https://github.com/acme/crew/tree/main/a/b",
            "https://github.com/acme/crew/blob/main/a/bot.md",
            "https://github.com/acme/crew/blob/v1.2/team.md",
            "https://github.com/acme/crew.git",
        ] {
            assert!(repository_link(link), "{link}");
        }
        for link in [
            "https://raw.githubusercontent.com/acme/crew/main/bot.md",
            "https://github.com/acme/crew/blob/main/a/notes.md",
            "https://github.com/acme/crew/blob/main",
            "https://github.com/acme/crew/issues/1",
            "https://github.com/acme/crew/tree",
            "https://github.com/-acme/crew",
            "https://github.com/ac_me/crew",
            format!("https://github.com/{}/crew", "a".repeat(40)).as_str(),
            format!("https://github.com/acme/{}", "r".repeat(101)).as_str(),
            "https://github.com/acme/crew/tree/.hidden",
            "https://github.com/acme/crew/tree/main/a.b/.c",
            "http://github.com/acme/crew",
            "https://u@github.com/acme/crew",
            "https://github.com:444/acme/crew",
            "https://gitlab.com/acme/crew",
            "https://github.com/acme",
            "nonsense",
        ] {
            assert!(!repository_link(link), "{link}");
        }
    }
}
