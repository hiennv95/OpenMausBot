//! Imports a template from a GitHub link, as pinned Node `server/share-github.ts` does: a repository, a folder, a bot.md or
//! team.md, or an older single file, read from raw.githubusercontent.com and handed on as the `{"files": …}` document the
//! upload reader takes. Only the manifest and the files it names are requested.
//!
//! Security invariant: only https links to github.com and raw.githubusercontent.com are accepted, nothing is fetched but
//! from raw.githubusercontent.com over verified TLS, no redirect is followed, no token or cookie is sent, each file has 10
//! seconds and a byte cap, and the whole folder is capped at 5 MiB. A private repository would need the GitHub connection,
//! which this backend does not have: it is told so as Node tells a person with none.
mod address;
mod exchange;
mod named;
mod reply;

use address::{Refusal, Source};
use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use base64::{Engine, engine::general_purpose::STANDARD};
use exchange::{Failure, Target};
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::time::Duration;

const REQUEST_WITHIN: Duration = Duration::from_secs(10);
const MANIFEST_MAX: i64 = 1_000_000;
const FOLDER_MAX: i64 = 5 * 1024 * 1024;
const PRIVATE_HINT: &str = "If the repository is private, connect GitHub in Apps first.";

struct Reader<'a> {
    target: &'a Target,
    within: Duration,
}

enum Stored {
    Text(String),
    Picture(Vec<u8>),
}

struct Files {
    entries: Vec<(String, Stored)>,
    front: Option<Map<String, Value>>,
}

fn reach() -> Refusal {
    Refusal::new(
        502,
        "Couldn't reach GitHub. Check that you're online and try again.",
    )
}

async fn bytes(
    reader: &Reader<'_>,
    url: &str,
    max: i64,
    picture: bool,
) -> Result<Option<Vec<u8>>, Refusal> {
    let Some(path) = url.strip_prefix(address::RAW_ORIGIN) else {
        return Err(reach());
    };
    let accept = if picture {
        "image/*"
    } else {
        "text/plain, application/json"
    };
    exchange::get(reader.target, path, accept, max, reader.within)
        .await
        .map_err(|failure| match failure {
            Failure::Unreachable => reach(),
            Failure::Status(code) => Refusal {
                status: 502,
                message: format!(
                    "GitHub answered with an error ({code}). Try again in a few minutes."
                )
                .into(),
            },
            Failure::TooLarge => Refusal::new(413, "This template is larger than 4 MB."),
        })
}

fn front_matter(manifest: &str) -> Result<Map<String, Value>, Refusal> {
    use crate::botmrr::{PreviewError, frontmatter};
    if frontmatter::block(manifest).is_err() {
        return Err(Refusal::new(
            400,
            "This Markdown is missing YAML frontmatter",
        ));
    }
    frontmatter::read(manifest).map_err(|error| match error {
        PreviewError::TooLarge => Refusal::new(413, "This template is larger than 4 MB."),
        _ => Refusal::new(400, "This Markdown has invalid YAML frontmatter"),
    })
}

async fn fetch_folder(
    reader: &Reader<'_>,
    base: &str,
    names: &[&str],
) -> Result<Option<Files>, Refusal> {
    for name in names {
        let Some(manifest) = bytes(reader, &format!("{base}/{name}"), MANIFEST_MAX, false)
            .await?
            .map(|bytes| reply::text(&bytes))
        else {
            continue;
        };
        let mut total = i64::try_from(reply::utf16_len(&manifest)).unwrap_or(i64::MAX);
        let mut named_entries = Vec::new();
        let mut front = None;
        if matches!(*name, "bot.md" | "team.md") {
            let metadata = front_matter(&manifest)?;
            for path in named::named_folder_files(&metadata) {
                let url = format!("{base}/{}", reply::encode_path(&path));
                let picture = path.starts_with("avatars/");
                let Some(body) =
                    bytes(reader, &url, FOLDER_MAX.saturating_sub(total), picture).await?
                else {
                    continue;
                };
                if picture {
                    total = total.saturating_add(i64::try_from(body.len()).unwrap_or(i64::MAX));
                    named_entries.push((path, Stored::Picture(body)));
                } else {
                    let text = reply::text(&body);
                    total = total
                        .saturating_add(i64::try_from(reply::utf16_len(&text)).unwrap_or(i64::MAX));
                    named_entries.push((path, Stored::Text(text)));
                }
            }
            front = Some(metadata);
        }
        let mut entries = vec![((*name).to_owned(), Stored::Text(manifest))];
        entries.extend(named_entries);
        return Ok(Some(Files { entries, front }));
    }
    Ok(None)
}

fn folder_slug(slug: &str) -> bool {
    let bytes = slug.as_bytes();
    (1..=63).contains(&bytes.len())
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes[1..]
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
}

fn with_folder_id(manifest: &str, front: &Map<String, Value>, slug: &str) -> Option<String> {
    if front.get("botmrr").and_then(Value::as_f64) != Some(2.0)
        || front.contains_key("id")
        || !folder_slug(slug)
    {
        return None;
    }
    let (first, rest) = manifest.split_once('\n')?;
    let injected = format!("{first}\nid: \"{slug}\"\n{rest}");
    let read = crate::botmrr::frontmatter::read(&injected).ok()?;
    (read.get("id").and_then(Value::as_str) == Some(slug)).then_some(injected)
}

fn picture_uri(path: &str, bytes: &[u8]) -> String {
    let mime = match path.rsplit('.').next() {
        Some("png") => "png",
        Some("jpg" | "jpeg") => "jpeg",
        _ => "webp",
    };
    format!("data:image/{mime};base64,{}", STANDARD.encode(bytes))
}

fn document(files: Files, slug: Option<&str>) -> Vec<u8> {
    let Files { entries, front } = files;
    let mut map = Map::new();
    for (path, stored) in entries {
        let text = match stored {
            Stored::Picture(bytes) => picture_uri(&path, &bytes),
            Stored::Text(text) => match (&front, slug) {
                (Some(front), Some(slug)) if path == "bot.md" || path == "team.md" => {
                    with_folder_id(&text, front, slug).unwrap_or(text)
                }
                _ => text,
            },
        };
        map.insert(path, Value::String(text));
    }
    serde_json::to_vec(&json!({ "files": Value::Object(map) })).expect("strings are JSON")
}

async fn read_link(reader: &Reader<'_>, link: &str) -> Result<Vec<u8>, Refusal> {
    match address::source(link)? {
        Source::File { url, name } => {
            let Some(body) = bytes(reader, &url, MANIFEST_MAX, false)
                .await?
                .map(|bytes| reply::text(&bytes))
            else {
                return Err(Refusal::new(404, "Nothing was found at that GitHub link."));
            };
            let key = if name.ends_with(".json") {
                "team.mausteam.json"
            } else {
                "botmrr.md"
            };
            let files = Files {
                entries: vec![(key.to_owned(), Stored::Text(body))],
                front: None,
            };
            Ok(document(files, None))
        }
        Source::Folders(folders) => {
            for folder in &folders {
                if let Some(files) = fetch_folder(reader, &folder.base, folder.names).await? {
                    return Ok(document(files, Some(address::folder_name(&folder.base))));
                }
            }
            Err(Refusal::new(
                404,
                "No bot.md or team.md was found at that GitHub link.",
            ))
        }
    }
}

async fn template(reader: &Reader<'_>, link: &str, paired: bool) -> Result<Vec<u8>, Refusal> {
    read_link(reader, link).await.map_err(|refusal| {
        if refusal.status == 404 && !paired && address::repository_link(link) {
            Refusal {
                status: 404,
                message: format!("{} {PRIVATE_HINT}", refusal.message).into(),
            }
        } else {
            refusal
        }
    })
}

fn answer(refusal: Refusal) -> Response {
    let status = StatusCode::from_u16(refusal.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, Json(json!({ "error": refusal.message }))).into_response()
}

/// The link an import request names, trimmed and cut as Node cuts it; `None` for a blank one.
pub(super) fn prepare(raw: &str) -> Option<String> {
    address::prepare(raw)
}

/// The `{"files": …}` document the template at `link` (from `prepare`) is, or the refusal Node gives. `paired` is a
/// request from a paired phone, which Node never offers the GitHub connection.
pub(super) async fn fetch(link: &str, paired: bool) -> Result<Vec<u8>, Box<Response>> {
    let target = Target::current();
    let reader = Reader {
        target: &target,
        within: REQUEST_WITHIN,
    };
    template(&reader, link, paired)
        .await
        .map_err(|refusal| Box::new(answer(refusal)))
}

/// `fetch` for a thread that is not running async code (a blocking-pool thread of the server's runtime).
pub(super) fn fetch_blocking(link: &str, paired: bool) -> Result<Vec<u8>, Box<Response>> {
    tokio::runtime::Handle::current().block_on(fetch(link, paired))
}

/// For a request body whose one source is a link: the `{"files": …}` document its template is. `None` for any other body,
/// which the source reader answers itself.
pub(super) async fn inline(body: &[u8], paired: bool) -> Result<Option<Vec<u8>>, Box<Response>> {
    let Ok(fields) = omb_backend::json_input::from_slice::<BTreeMap<String, Box<RawValue>>>(body)
    else {
        return Ok(None);
    };
    let given: Vec<&str> = ["url", "path", "files", "library"]
        .into_iter()
        .filter(|key| fields.contains_key(*key))
        .collect();
    let ["url"] = given.as_slice() else {
        return Ok(None);
    };
    let Some(link) = fields
        .get("url")
        .and_then(|raw| serde_json::from_str::<String>(raw.get()).ok())
        .and_then(|text| address::prepare(&text))
    else {
        return Ok(None);
    };
    fetch(&link, paired).await.map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    const TEAM: &str = "---\nbotmrr: 2\nid: night-desk\nname: Night desk\nskills:\n  - triage\nagents:\n  - key: lead\n    skills: [triage]\n    appearance:\n      color: purple\n      avatar: avatars/lead.png\nskillFiles:\n  triage:\n    - notes.md\n    - references/C# notes.md\n---\n\nBody\n";
    const NO_ID: &str = "---\nbotmrr: 2\nname: Night desk\n---\n\nBody\n";

    struct Answer {
        status: u16,
        headers: Vec<(&'static str, String)>,
        body: Vec<u8>,
        length: Option<usize>,
        hold: Option<Duration>,
    }

    fn ok(body: impl Into<Vec<u8>>) -> Answer {
        let body = body.into();
        Answer {
            status: 200,
            headers: Vec::new(),
            length: Some(body.len()),
            body,
            hold: None,
        }
    }

    fn status(code: u16) -> Answer {
        Answer {
            status: code,
            ..ok("")
        }
    }

    struct Fake {
        port: u16,
        seen: Arc<Mutex<Vec<String>>>,
    }

    impl Fake {
        fn paths(&self) -> Vec<String> {
            self.seen
                .lock()
                .unwrap()
                .iter()
                .map(|head| head.split(' ').nth(1).unwrap_or_default().to_owned())
                .collect()
        }
    }

    async fn fake(route: impl Fn(&str) -> Option<Answer> + Send + Sync + 'static) -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let route = Arc::new(route);
        let (kept, answers) = (seen.clone(), route);
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let (kept, answers) = (kept.clone(), answers.clone());
                tokio::spawn(async move {
                    let mut head = Vec::new();
                    let mut chunk = [0u8; 4096];
                    while !head.windows(4).any(|window| window == b"\r\n\r\n")
                        && head.len() < 16_384
                    {
                        match socket.read(&mut chunk).await {
                            Ok(0) | Err(_) => break,
                            Ok(read) => head.extend_from_slice(&chunk[..read]),
                        }
                    }
                    let head = String::from_utf8_lossy(&head).into_owned();
                    let path = head.split(' ').nth(1).unwrap_or_default().to_owned();
                    kept.lock().unwrap().push(head);
                    let answer = answers(&path).unwrap_or_else(|| status(404));
                    if let Some(hold) = answer.hold {
                        tokio::time::sleep(hold).await;
                    }
                    let mut reply =
                        format!("HTTP/1.1 {} X\r\nconnection: close\r\n", answer.status);
                    if let Some(length) = answer.length {
                        reply.push_str(&format!("content-length: {length}\r\n"));
                    }
                    for (name, value) in &answer.headers {
                        reply.push_str(&format!("{name}: {value}\r\n"));
                    }
                    reply.push_str("\r\n");
                    let _ = socket.write_all(reply.as_bytes()).await;
                    let _ = socket.write_all(&answer.body).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        Fake { port, seen }
    }

    fn reader(fake: &Fake) -> (Target, Duration) {
        (Target::Local(fake.port), Duration::from_secs(5))
    }

    async fn import(fake: &Fake, link: &str, paired: bool) -> Result<serde_json::Value, Refusal> {
        let (target, within) = reader(fake);
        let reader = Reader {
            target: &target,
            within,
        };
        template(&reader, link, paired)
            .await
            .map(|document| serde_json::from_slice(&document).unwrap())
    }

    fn crew(path: &str) -> Option<Answer> {
        match path {
            "/acme/crew/main/night-desk/team.md" => Some(ok(TEAM)),
            "/acme/crew/main/night-desk/skills/triage/SKILL.md" => Some(ok("skill")),
            "/acme/crew/main/night-desk/skills/triage/notes.md" => Some(ok("\u{feff}notes")),
            "/acme/crew/main/night-desk/skills/triage/references/C%23%20notes.md" => {
                Some(ok("more"))
            }
            "/acme/crew/main/night-desk/avatars/lead.png" => Some(ok(vec![0x89, b'P', b'N', b'G'])),
            _ => None,
        }
    }

    #[tokio::test]
    async fn a_folder_link_fetches_the_manifest_then_only_the_files_it_names() {
        let fake = fake(crew).await;
        let document = import(
            &fake,
            "https://github.com/acme/crew/tree/main/night-desk",
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            fake.paths(),
            [
                "/acme/crew/main/night-desk/bot.md",
                "/acme/crew/main/night-desk/team.md",
                "/acme/crew/main/night-desk/skills/triage/SKILL.md",
                "/acme/crew/main/night-desk/avatars/lead.png",
                "/acme/crew/main/night-desk/skills/triage/notes.md",
                "/acme/crew/main/night-desk/skills/triage/references/C%23%20notes.md",
            ]
        );
        let files = document["files"].as_object().unwrap();
        assert_eq!(
            files.keys().map(String::as_str).collect::<Vec<_>>(),
            [
                "team.md",
                "skills/triage/SKILL.md",
                "avatars/lead.png",
                "skills/triage/notes.md",
                "skills/triage/references/C# notes.md",
            ]
        );
        assert_eq!(files["team.md"], TEAM);
        assert_eq!(files["skills/triage/notes.md"], "notes");
        assert_eq!(files["avatars/lead.png"], "data:image/png;base64,iVBORw==");
    }

    #[tokio::test]
    async fn requests_carry_the_accept_header_of_text_or_pictures_and_no_credential() {
        let fake = fake(crew).await;
        import(
            &fake,
            "https://github.com/acme/crew/tree/main/night-desk",
            false,
        )
        .await
        .unwrap();
        for head in fake.seen.lock().unwrap().iter() {
            let head = head.to_ascii_lowercase();
            let wants = if head.contains("/avatars/") {
                "accept: image/*\r\n"
            } else {
                "accept: text/plain, application/json\r\n"
            };
            assert!(head.contains(wants), "{head}");
            for name in ["authorization", "cookie", "proxy-authorization"] {
                assert!(!head.contains(name), "{head}");
            }
        }
    }

    #[tokio::test]
    async fn a_repository_link_falls_back_from_main_to_master() {
        let fake = fake(|path| match path {
            "/acme/solo/master/bot.md" => Some(ok("---\nbotmrr: 2\nname: Solo\n---\n")),
            _ => None,
        })
        .await;
        import(&fake, "https://github.com/acme/solo", false)
            .await
            .unwrap();
        assert_eq!(
            fake.paths(),
            [
                "/acme/solo/main/bot.md",
                "/acme/solo/main/team.md",
                "/acme/solo/main/botmrr.md",
                "/acme/solo/main/team.mausteam.json",
                "/acme/solo/master/bot.md",
            ]
        );
    }

    #[tokio::test]
    async fn a_missing_named_file_is_skipped_and_an_older_single_file_is_one_entry() {
        let fake = fake(|path| match path {
            "/acme/crew/main/night-desk/team.md" => Some(ok(TEAM)),
            "/acme/crew/main/packs/old.md" => Some(ok("old")),
            "/acme/crew/main/packs/crew.openmaus.json" => Some(ok("{}")),
            _ => None,
        })
        .await;
        let document = import(
            &fake,
            "https://github.com/acme/crew/tree/main/night-desk",
            false,
        )
        .await
        .unwrap();
        assert_eq!(document["files"].as_object().unwrap().len(), 1);
        let old = import(
            &fake,
            "https://github.com/acme/crew/blob/main/packs/old.md",
            false,
        )
        .await
        .unwrap();
        assert_eq!(old, json!({ "files": { "botmrr.md": "old" } }));
        let json_file = import(
            &fake,
            "https://raw.githubusercontent.com/acme/crew/main/packs/crew.openmaus.json",
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            json_file,
            json!({ "files": { "team.mausteam.json": "{}" } })
        );
    }

    #[tokio::test]
    async fn a_manifest_without_an_id_is_known_by_its_folder_name() {
        let served = fake(|path| match path {
            "/acme/crew/main/night-desk/bot.md" => Some(ok(NO_ID)),
            "/acme/crew/main/bot.md" => Some(ok("---\r\nbotmrr: 2\r\nname: X\r\n---\r\n")),
            _ => None,
        })
        .await;
        let named = import(
            &served,
            "https://github.com/acme/crew/tree/main/night-desk",
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            named["files"]["bot.md"],
            "---\nid: \"night-desk\"\nbotmrr: 2\nname: Night desk\n---\n\nBody\n"
        );
        let root = import(&served, "https://github.com/acme/crew/tree/main", false)
            .await
            .unwrap();
        assert_eq!(
            root["files"]["bot.md"],
            "---\r\nid: \"main\"\nbotmrr: 2\r\nname: X\r\n---\r\n"
        );
        let own =
            fake(|path| (path == "/acme/crew/main/night-desk/bot.md").then(|| ok(TEAM))).await;
        let kept = import(
            &own,
            "https://github.com/acme/crew/tree/main/night-desk",
            false,
        )
        .await
        .unwrap();
        assert_eq!(kept["files"]["bot.md"], TEAM);
    }

    #[tokio::test]
    async fn nothing_found_is_404_and_a_repository_link_says_a_private_one_needs_the_connection() {
        let fake = fake(|_| None).await;
        let hint = "If the repository is private, connect GitHub in Apps first.";
        let refused = |result: Result<serde_json::Value, Refusal>| {
            let refusal = result.unwrap_err();
            (refusal.status, refusal.message.into_owned())
        };
        assert_eq!(
            refused(import(&fake, "https://github.com/acme/crew", false).await),
            (
                404,
                format!("No bot.md or team.md was found at that GitHub link. {hint}")
            )
        );
        assert_eq!(
            refused(import(&fake, "https://github.com/acme/crew/tree/main/a", false).await),
            (
                404,
                format!("No bot.md or team.md was found at that GitHub link. {hint}")
            )
        );
        assert_eq!(
            refused(import(&fake, "https://github.com/acme/crew/tree/main/a", true).await),
            (
                404,
                "No bot.md or team.md was found at that GitHub link.".into()
            )
        );
        assert_eq!(
            refused(
                import(
                    &fake,
                    "https://github.com/acme/crew/blob/main/a/notes.md",
                    false
                )
                .await
            ),
            (404, "Nothing was found at that GitHub link.".into())
        );
    }

    #[tokio::test]
    async fn a_single_file_that_is_not_there_is_404_in_words() {
        let fake = fake(|_| None).await;
        let refusal = import(
            &fake,
            "https://raw.githubusercontent.com/acme/crew/main/x/old.md",
            false,
        )
        .await
        .unwrap_err();
        assert_eq!(
            (refusal.status, refusal.message.as_ref()),
            (404, "Nothing was found at that GitHub link.")
        );
    }

    #[tokio::test]
    async fn a_redirect_a_server_error_and_a_late_answer_are_refused_in_node_words_and_no_redirect_is_followed()
     {
        let moved = fake(|path| {
            (path == "/acme/crew/main/night-desk/bot.md").then(|| Answer {
                status: 302,
                headers: vec![("location", "/elsewhere".into())],
                ..ok("")
            })
        })
        .await;
        let link = "https://github.com/acme/crew/tree/main/night-desk";
        let refusal = import(&moved, link, false).await.unwrap_err();
        assert_eq!(
            (refusal.status, refusal.message.as_ref()),
            (
                502,
                "Couldn't reach GitHub. Check that you're online and try again."
            )
        );
        assert_eq!(moved.paths(), ["/acme/crew/main/night-desk/bot.md"]);

        let broken = fake(|_| Some(status(503))).await;
        let refusal = import(&broken, link, false).await.unwrap_err();
        assert_eq!(
            (refusal.status, refusal.message.as_ref()),
            (
                502,
                "GitHub answered with an error (503). Try again in a few minutes."
            )
        );

        let slow = fake(|_| {
            Some(Answer {
                hold: Some(Duration::from_secs(3)),
                ..ok("")
            })
        })
        .await;
        let target = Target::Local(slow.port);
        let reader = Reader {
            target: &target,
            within: Duration::from_millis(200),
        };
        let refusal = template(&reader, link, false).await.unwrap_err();
        assert_eq!(refusal.status, 502);
    }

    #[tokio::test]
    async fn a_file_over_the_cap_is_413_declared_or_not_and_a_name_that_is_not_text_is_400() {
        let big = vec![b'x'; 1_000_001];
        let declared = fake({
            let big = big.clone();
            move |_| Some(ok(big.clone()))
        })
        .await;
        let link = "https://github.com/acme/crew/blob/main/team.md";
        let refusal = import(&declared, link, false).await.unwrap_err();
        assert_eq!(
            (refusal.status, refusal.message.as_ref()),
            (413, "This template is larger than 4 MB.")
        );
        let undeclared = fake(move |_| {
            Some(Answer {
                length: None,
                ..ok(big.clone())
            })
        })
        .await;
        assert_eq!(
            import(&undeclared, link, false).await.unwrap_err().status,
            413
        );
        let edge = fake(|_| Some(ok(vec![b'x'; 1_000_000]))).await;
        let refusal = import(&edge, link, false).await.unwrap_err();
        assert_eq!(refusal.status, 400);
    }

    #[tokio::test]
    async fn a_link_that_is_refused_makes_no_request() {
        let fake = fake(crew).await;
        for link in [
            "http://github.com/acme/crew",
            "https://gitlab.com/acme/crew",
            "https://user@github.com/acme/crew",
            "https://github.com:8443/acme/crew",
            "https://github.com/acme/crew/tree/main/%2e%2e%2f",
            "https://github.com/acme/crew/blob/main/run.sh",
            "not a link",
        ] {
            assert!(import(&fake, link, false).await.is_err(), "{link}");
        }
        assert!(fake.paths().is_empty());
    }

    #[tokio::test]
    async fn a_manifest_with_bad_front_matter_is_refused_before_any_file_is_asked_for() {
        let fake = fake(|path| match path {
            "/acme/crew/main/a/bot.md" => Some(ok("no front matter")),
            "/acme/crew/main/b/bot.md" => Some(ok("---\n: : [\n---\n")),
            _ => None,
        })
        .await;
        let refusal = import(&fake, "https://github.com/acme/crew/tree/main/a", false)
            .await
            .unwrap_err();
        assert_eq!(
            (refusal.status, refusal.message.as_ref()),
            (400, "This Markdown is missing YAML frontmatter")
        );
        let refusal = import(&fake, "https://github.com/acme/crew/tree/main/b", false)
            .await
            .unwrap_err();
        assert_eq!(
            (refusal.status, refusal.message.as_ref()),
            (400, "This Markdown has invalid YAML frontmatter")
        );
        assert_eq!(fake.paths().len(), 2);
    }

    #[tokio::test]
    async fn the_folder_is_capped_at_5_mib_in_utf16_units_and_bytes() {
        let skills: String = (0..6).map(|n| format!("  - s{n}\n")).collect();
        let manifest = format!("---\nbotmrr: 2\nid: big\nname: Big\nskills:\n{skills}---\n");
        let big = "x".repeat(1_000_000);
        let fake = fake(move |path| {
            if path == "/acme/crew/main/big/team.md" {
                return Some(ok(manifest.clone()));
            }
            path.ends_with("/SKILL.md").then(|| ok(big.clone()))
        })
        .await;
        let refusal = import(&fake, "https://github.com/acme/crew/tree/main/big", false)
            .await
            .unwrap_err();
        assert_eq!(refusal.status, 413);
        let asked = fake.paths();
        assert_eq!(
            asked.last().unwrap(),
            "/acme/crew/main/big/skills/s5/SKILL.md"
        );
    }

    #[test]
    fn a_picture_travels_as_a_data_uri_of_its_type() {
        assert_eq!(
            picture_uri("avatars/a.png", b"\x89"),
            "data:image/png;base64,iQ=="
        );
        assert_eq!(
            picture_uri("avatars/a.jpg", b"\x89"),
            "data:image/jpeg;base64,iQ=="
        );
        assert_eq!(
            picture_uri("avatars/a.jpeg", b"\x89"),
            "data:image/jpeg;base64,iQ=="
        );
        assert_eq!(
            picture_uri("avatars/a.webp", b"\x89"),
            "data:image/webp;base64,iQ=="
        );
    }

    #[test]
    fn a_folder_name_is_an_id_only_when_it_is_a_slug() {
        for good in ["a", "night-desk", "0a", "a".repeat(63).as_str()] {
            assert!(folder_slug(good), "{good}");
        }
        for bad in ["", "A", "-a", "a_b", "a.b", "a".repeat(64).as_str()] {
            assert!(!folder_slug(bad), "{bad}");
        }
    }

    #[tokio::test]
    async fn the_request_body_decides_whether_it_is_a_link() {
        for body in [
            "",
            "[]",
            "{}",
            "{not json",
            "{\"url\":7}",
            "{\"url\":\"  \"}",
            "{\"url\":\"a\",\"path\":\"/a\"}",
            "{\"path\":\"/a\"}",
            "{\"files\":{}}",
            "{\"library\":\"x\"}",
            "{\"$serde_json::private::RawValue\":\"{}\"}",
        ] {
            assert!(
                matches!(inline(body.as_bytes(), false).await, Ok(None)),
                "{body}"
            );
        }
    }
}
