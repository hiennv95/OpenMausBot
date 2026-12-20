//! Reads what an audited engine tree touched from the system log. Only operation, verdict, process name and path are
//! kept: never file contents, tokens or environment values.

use regex::Regex;
use serde::Serialize;
use std::{
    collections::{HashMap, HashSet},
    io,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::Duration,
};

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
pub struct Event {
    pub pid: u32,
    pub process: String,
    pub allowed: bool,
    pub operation: String,
    pub target: String,
}

/// `Sandbox: cat(38407) allow file-read-data /path`.
pub fn parse_line(line: &str) -> Option<Event> {
    let pattern =
        Regex::new(r"Sandbox: (.+?)\((\d+)\) (allow|deny)(?:\(\d+\))? (\S+) ?(.*)$").ok()?;
    let found = pattern.captures(line)?;
    Some(Event {
        process: found[1].to_owned(),
        pid: found[2].parse().ok()?,
        allowed: &found[3] == "allow",
        operation: found[4].to_owned(),
        target: found[5].trim().to_owned(),
    })
}

/// Follows the process tree under `root` while a turn runs, because the log names pids and short-lived children are
/// gone by the time it is read.
pub struct Tree {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<HashSet<u32>>>,
}

fn children() -> HashMap<u32, Vec<u32>> {
    let mut map: HashMap<u32, Vec<u32>> = HashMap::new();
    let Ok(out) = Command::new("/bin/ps")
        .args(["-axo", "pid=,ppid="])
        .output()
    else {
        return map;
    };
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let mut fields = line
            .split_whitespace()
            .filter_map(|f| f.parse::<u32>().ok());
        if let (Some(pid), Some(parent)) = (fields.next(), fields.next()) {
            map.entry(parent).or_default().push(pid);
        }
    }
    map
}

impl Tree {
    pub fn follow(root: u32) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let thread = std::thread::spawn(move || {
            let mut seen = HashSet::from([root]);
            while !flag.load(Ordering::Relaxed) {
                let map = children();
                let mut queue = vec![root];
                while let Some(pid) = queue.pop() {
                    for child in map.get(&pid).into_iter().flatten() {
                        if seen.insert(*child) {
                            queue.push(*child);
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(8));
            }
            seen
        });
        Self {
            stop,
            thread: Some(thread),
        }
    }

    pub fn finish(mut self) -> HashSet<u32> {
        self.stop.store(true, Ordering::Relaxed);
        self.thread
            .take()
            .and_then(|thread| thread.join().ok())
            .unwrap_or_default()
    }
}

/// Sandbox lines of the last `seconds` seconds that belong to `pids`.
pub fn collect(seconds: u32, pids: &HashSet<u32>) -> io::Result<Vec<Event>> {
    let out = Command::new("/usr/bin/log")
        .args([
            "show",
            "--style",
            "compact",
            "--last",
            &format!("{seconds}s"),
            "--predicate",
            "eventMessage BEGINSWITH \"Sandbox:\"",
        ])
        .output()?;
    let mut seen = HashSet::new();
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(parse_line)
        .filter(|event| pids.contains(&event.pid))
        .filter(|event| seen.insert(event.clone()))
        .collect())
}

#[derive(Debug, Default, Serialize)]
pub struct Draft {
    pub read_only: Vec<String>,
    pub read_write: Vec<String>,
    pub mach_services: Vec<String>,
    pub network: Vec<String>,
    pub other_operations: Vec<String>,
}

fn prefix(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    let depth = match parts.first() {
        Some(&"System" | &"usr" | &"Library" | &"private" | &"opt" | &"dev" | &"var") => 3,
        _ => parts.len().saturating_sub(1).max(1),
    };
    format!("/{}", parts[..depth.min(parts.len())].join("/"))
}

/// The paths, services and connections an audited tree used, as the starting point of a default-deny policy.
/// `granted` are prefixes the bot owns; `denied` are roots the policy keeps out, whose hits are not allowed into
/// the draft.
pub fn draft(events: &[Event], denied: &[String]) -> Draft {
    let mut draft = Draft::default();
    let (mut ro, mut rw) = (HashSet::new(), HashSet::new());
    let (mut mach, mut net, mut other) = (HashSet::new(), HashSet::new(), HashSet::new());
    for event in events {
        let operation = event.operation.as_str();
        if operation.starts_with("file-read")
            || operation.starts_with("file-write")
            || operation == "process-exec*"
            || operation == "process-exec"
        {
            if denied.iter().any(|root| event.target.starts_with(root))
                || !event.target.starts_with('/')
            {
                continue;
            }
            let target = prefix(&event.target);
            if operation.starts_with("file-write") {
                rw.insert(target);
            } else {
                ro.insert(target);
            }
        } else if operation == "mach-lookup" {
            mach.insert(event.target.clone());
        } else if operation.starts_with("network") {
            net.insert(format!("{operation} {}", event.target));
        } else {
            other.insert(operation.to_owned());
        }
    }
    let sorted = |set: HashSet<String>| {
        let mut list: Vec<String> = set.into_iter().collect();
        list.sort();
        list
    };
    draft.read_only = sorted(ro);
    draft.read_write = sorted(rw);
    draft.mach_services = sorted(mach);
    draft.network = sorted(net);
    draft.other_operations = sorted(other);
    draft
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sandbox_line_gives_the_process_the_verdict_and_the_path() {
        let line = "2026-12-19 07:43:17.752 Df kernel[0:4e5436] (Sandbox) Sandbox: cat(38407) allow file-read-data /private/tmp/x/.env";
        assert_eq!(
            parse_line(line),
            Some(Event {
                pid: 38407,
                process: "cat".into(),
                allowed: true,
                operation: "file-read-data".into(),
                target: "/private/tmp/x/.env".into()
            })
        );
        assert!(parse_line("log run noninteractively").is_none());
    }

    #[test]
    fn a_denial_with_a_count_is_a_denial() {
        let line = "(Sandbox) Sandbox: sh(7) deny(1) file-read-data /a b/c";
        let event = parse_line(line).unwrap();
        assert!(!event.allowed);
        assert_eq!(event.target, "/a b/c");
    }

    #[test]
    fn the_draft_keeps_system_prefixes_coarse_and_leaves_denied_roots_out() {
        let event = |operation: &str, target: &str| Event {
            pid: 1,
            process: "node".into(),
            allowed: true,
            operation: operation.into(),
            target: target.into(),
        };
        let draft = draft(
            &[
                event("file-read-data", "/usr/lib/system/libsystem_c.dylib"),
                event("file-read-data", "/private/fx/data/workspaces/A/.env"),
                event("file-write-data", "/private/fx/data/workspaces/B/f"),
                event("mach-lookup", "com.apple.logd"),
            ],
            &["/private/fx/data/workspaces/A".into()],
        );
        assert_eq!(draft.read_only, ["/usr/lib/system"]);
        assert_eq!(draft.read_write, ["/private/fx/data"]);
        assert_eq!(draft.mach_services, ["com.apple.logd"]);
    }
}
