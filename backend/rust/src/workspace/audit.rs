mod activity;
mod csv;
mod retention;

#[cfg(feature = "contract-fixture")]
use super::timestamp;
use super::{ReadGrant, folder, now_ms, workspace_grant};
use crate::desktop::{Desktop, Refusal};
use axum::{
    Extension, Json, Router,
    body::{Body, Bytes},
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::get,
};
use omb_backend::workspace_lease::WorkspaceLease;
use rustix::fs::{Dir, Mode, OFlags, openat};
use serde_json::Value;
use std::{
    convert::Infallible,
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    os::unix::fs::MetadataExt,
    sync::Arc,
};
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore, watch};

const DECISIONS: &str = "decisions";
const SCAN_BYTES: usize = 4 * 1024 * 1024;
const PAGE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy)]
pub(super) enum Journal {
    Decisions,
    Settings,
}

impl Journal {
    fn name(self) -> &'static str {
        match self {
            Self::Decisions => DECISIONS,
            Self::Settings => "admin-activity",
        }
    }

    fn valid(self, row: &Value) -> bool {
        match self {
            Self::Decisions => ["at", "threadId", "decision", "source"]
                .iter()
                .all(|key| row[key].is_string()),
            Self::Settings => {
                row["at"].is_string()
                    && row["category"].is_string()
                    && row["action"].is_string()
                    && row["actor"].is_object()
            }
        }
    }
}

pub(super) struct Audit {
    workspace: File,
    #[cfg(feature = "contract-fixture")]
    retention: retention::Schedule,
}

impl Audit {
    pub(super) fn open(lease: &WorkspaceLease) -> io::Result<Self> {
        lease.ensure_current()?;
        let audit = Self {
            workspace: lease.open_root()?,
            #[cfg(feature = "contract-fixture")]
            retention: retention::Schedule::default(),
        };
        audit.prune_all();
        Ok(audit)
    }

    #[cfg(feature = "contract-fixture")]
    pub(super) fn append<I: Iterator<Item = Value>>(
        &self,
        kind: Journal,
        rows: impl FnOnce(String) -> I,
    ) -> io::Result<()> {
        use std::io::Write;
        let now = now_ms()?;
        let at = timestamp(
            &rusqlite::Connection::open_in_memory().map_err(io::Error::other)?,
            now,
        )?;
        let month = format!("{}.ndjson", &at[..7]);
        let journal = folder::ensure_private_dir(&self.workspace, kind.name())?;
        let mut file = File::from(openat(
            &journal,
            month.as_str(),
            OFlags::WRONLY
                | OFlags::CREATE
                | OFlags::APPEND
                | OFlags::NOFOLLOW
                | OFlags::NONBLOCK
                | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?);
        let info = file.metadata()?;
        if !info.is_file() || info.nlink() != 1 || info.mode() & 0o077 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid audit file",
            ));
        }
        let mut lines = Vec::new();
        for row in rows(at) {
            serde_json::to_writer(&mut lines, &row)?;
            lines.push(b'\n');
        }
        file.write_all(&lines)?;
        if self.retention.after_write(kind, std::time::Instant::now()) {
            match retention::days(&self.workspace) {
                Ok(days) => self.prune(kind, now, days),
                Err(_) => eprintln!("journal retention skipped: configuration could not be read"),
            }
        }
        Ok(())
    }
}

#[derive(Clone)]
struct DecisionReads {
    desktop: Arc<Desktop>,
    audit: Arc<Audit>,
    slots: Arc<Semaphore>,
}

pub(crate) async fn owned_router(
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
    stopping: watch::Receiver<()>,
) -> io::Result<Router> {
    let held = lease.clone().lock_owned().await;
    let audit = Arc::new(tokio::task::spawn_blocking(move || Audit::open(&held)).await??);
    audit.start_retention(&lease, stopping);
    Ok(decision_router(desktop, audit))
}

pub(super) fn decision_router(desktop: Arc<Desktop>, audit: Arc<Audit>) -> Router {
    Router::new()
        .route("/api/decisions", get(decisions))
        .route("/api/decisions.csv", get(decisions))
        .route("/api/admin-activity", get(activity::activity))
        .route("/api/admin-activity.csv", get(activity::activity))
        .with_state(DecisionReads {
            desktop,
            audit,
            slots: Arc::new(Semaphore::new(1)),
        })
}

async fn decisions(
    State(reads): State<DecisionReads>,
    headers: HeaderMap,
    companion: Option<Extension<super::CompanionRead>>,
    uri: Uri,
) -> Response {
    let grant = match reads.authorize(&headers, companion) {
        Ok(grant) => grant,
        Err(refusal) => return *refusal,
    };
    let query = uri.query().unwrap_or_default().as_bytes();
    let report = if uri.path() == "/api/decisions.csv" {
        let param = |parameter: &str| {
            url::form_urlencoded::parse(query)
                .find(|(name, _)| name == parameter)
                .map(|(_, value)| value.into_owned())
        };
        Report::Csv {
            from: param("from"),
            to: param("to"),
        }
    } else {
        let limit = url::form_urlencoded::parse(query)
            .find(|(name, _)| name == "limit")
            .map_or(Some(200), |(_, value)| positive_limit(&value));
        let Some(limit) = limit else {
            return error(
                StatusCode::BAD_REQUEST,
                "limit must be a positive whole number",
            );
        };
        Report::Json(limit)
    };
    let Ok(permit) = reads.slots.try_acquire_owned() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "decision history is busy");
    };
    let response = match tokio::task::spawn_blocking(move || {
        let mut scan = SCAN_BYTES;
        match report {
            Report::Json(limit) => {
                let rows = journal_rows(
                    &reads.audit.workspace,
                    Journal::Decisions,
                    Selection::Latest(limit),
                    &mut scan,
                )?;
                Ok::<_, io::Error>((json_page(rows), None, permit))
            }
            Report::Csv { from, to } => {
                let range = csv::Range::parse(from.as_deref(), to.as_deref())?
                    .ok_or(io::ErrorKind::InvalidInput)?;
                let rows = journal_rows(
                    &reads.audit.workspace,
                    Journal::Decisions,
                    Selection::Range(&range),
                    &mut scan,
                )?;
                Ok((
                    csv::encode(rows)?,
                    Some(range.disposition("decisions")),
                    permit,
                ))
            }
        }
    })
    .await
    {
        Ok(Ok((page, disposition, permit))) => decision_response(page, disposition, permit),
        Ok(Err(reason)) if reason.kind() == io::ErrorKind::InvalidInput => error(
            StatusCode::BAD_REQUEST,
            "from and to must be YYYY-MM-DD, from no later than to, at most a year apart",
        ),
        _ => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "decision history could not be read within its limits",
        ),
    };
    grant.response(response)
}

impl DecisionReads {
    fn authorize(
        &self,
        headers: &HeaderMap,
        companion: Option<Extension<super::CompanionRead>>,
    ) -> Result<ReadGrant, Box<Response>> {
        let grant = workspace_grant(&self.desktop, headers, true, companion)?;
        if grant.companion() {
            return Err(Box::new(crate::protocol::refusal_response(
                Refusal::InvalidCompanion,
            )));
        }
        Ok(grant)
    }
}

fn error(status: StatusCode, message: &'static str) -> Response {
    (status, Json(serde_json::json!({ "error": message }))).into_response()
}

fn decision_response(
    page: Vec<u8>,
    disposition: Option<HeaderValue>,
    permit: OwnedSemaphorePermit,
) -> Response {
    let mut headers = HeaderMap::new();
    let mime = if let Some(disposition) = disposition {
        headers.insert(header::CONTENT_DISPOSITION, disposition);
        "text/csv; charset=utf-8"
    } else {
        "application/json"
    };
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(page.len()));
    let body = futures_util::stream::unfold(
        (Bytes::from(page), permit),
        |(mut remaining, permit)| async move {
            (!remaining.is_empty()).then(|| {
                let chunk = remaining.split_to(remaining.len().min(64 * 1024));
                (Ok::<_, Infallible>(chunk), (remaining, permit))
            })
        },
    );
    (headers, Body::from_stream(body)).into_response()
}

fn positive_limit(raw: &str) -> Option<usize> {
    let raw = raw.trim_matches(|c: char| c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}'));
    for (lower, upper, radix) in [("0x", "0X", 16), ("0o", "0O", 8), ("0b", "0B", 2)] {
        if let Some(digits) = raw.strip_prefix(lower).or_else(|| raw.strip_prefix(upper)) {
            let limit = digits.chars().try_fold(0usize, |value, digit| {
                Some(
                    value
                        .saturating_mul(radix)
                        .saturating_add(digit.to_digit(radix as u32)? as usize),
                )
            })?;
            return (limit > 0).then_some(limit);
        }
    }
    let value: f64 = raw.parse().ok()?;
    (value.is_finite() && value > 0.0 && value.fract() == 0.0).then_some(value as usize)
}

fn month_name(name: &str) -> bool {
    let Some(date) = name.strip_suffix(".ndjson") else {
        return false;
    };
    date.len() == 7
        && date.bytes().enumerate().all(|(i, value)| {
            if i == 4 {
                value == b'-'
            } else {
                value.is_ascii_digit()
            }
        })
}

fn journal_sources(folder: Option<&File>, kind: Journal) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    if let Some(folder) = folder {
        for (i, entry) in Dir::read_from(folder)?.enumerate() {
            if i == 4096 {
                return Err(io::ErrorKind::FileTooLarge.into());
            }
            if let Ok(name) = entry?.file_name().to_str()
                && month_name(name)
            {
                names.push(name.to_owned());
            }
        }
    }
    names.sort_unstable_by(|a, b| b.cmp(a));
    if matches!(kind, Journal::Decisions) {
        names.extend(["decisions.ndjson", "decisions.ndjson.1"].map(str::to_owned));
    }
    Ok(names)
}

enum Report {
    Json(usize),
    Csv {
        from: Option<String>,
        to: Option<String>,
    },
}

#[derive(Clone, Copy)]
enum Selection<'a> {
    Latest(usize),
    Range(&'a csv::Range),
}

fn journal_rows(
    workspace: &File,
    kind: Journal,
    selection: Selection<'_>,
    scan: &mut usize,
) -> io::Result<Vec<Vec<u8>>> {
    let journal = openat(workspace, kind.name(), folder::DIR, Mode::empty())
        .ok()
        .map(File::from);
    let mut bytes = 0;
    let mut rows = Vec::new();
    for name in journal_sources(journal.as_ref(), kind)? {
        let dir = if month_name(&name) {
            if let Selection::Range(range) = selection
                && !range.includes_month(&name[..7])
            {
                continue;
            }
            journal
                .as_ref()
                .expect("monthly file exists in decisions directory")
        } else {
            workspace
        };
        let Ok(fd) = openat(
            dir,
            name.as_str(),
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        ) else {
            continue;
        };
        let mut file = File::from(fd);
        let stat = file.metadata()?;
        if !stat.is_file() || stat.nlink() != 1 {
            continue;
        }
        let size = stat.len().min(*scan as u64) as usize;
        let offset = stat.len() - size as u64;
        file.seek(SeekFrom::Start(offset.saturating_sub(1)))?;
        let mut data = vec![0; size + usize::from(offset > 0)];
        file.read_exact(&mut data)?;
        *scan -= size;
        let suffix = if offset > 0 {
            data.iter()
                .position(|byte| *byte == b'\n')
                .map_or(&[][..], |at| &data[at + 1..])
        } else {
            &data
        };
        for line in suffix.rsplit(|byte| *byte == b'\n') {
            let Ok(value) = serde_json::from_slice::<Value>(line) else {
                continue;
            };
            if kind.valid(&value) {
                if let Selection::Range(range) = selection
                    && !range.includes_time(value["at"].as_str().expect("validated timestamp"))?
                {
                    continue;
                }
                bytes += line.len() + 1;
                if bytes > PAGE_BYTES {
                    return Err(io::ErrorKind::FileTooLarge.into());
                }
                rows.push(line.to_vec());
                if matches!(selection, Selection::Latest(limit) if rows.len() == limit) {
                    return Ok(rows);
                }
            }
        }
        if offset != 0 {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
    }
    Ok(rows)
}

fn json_page(rows: Vec<Vec<u8>>) -> Vec<u8> {
    let mut page = Vec::with_capacity(16 + rows.iter().map(|line| line.len() + 1).sum::<usize>());
    page.extend_from_slice(br#"{"decisions":["#);
    for (i, line) in rows.into_iter().rev().enumerate() {
        if i != 0 {
            page.push(b',');
        }
        page.extend(line);
    }
    page.extend_from_slice(b"]}");
    page
}
