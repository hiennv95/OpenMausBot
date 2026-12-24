//! Node's `toolStep`: what a running tool call works on, in the status line's words. Every word comes from the call's
//! already redacted summary and input, and is redacted again before it is cut; an environment assignment's value never
//! leaves.
use omb_backend::template_privacy::redact_credentials;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::sync::LazyLock;

const TARGET_MAX: usize = 60;
const DETAIL_MAX: usize = 200;
const ARG_MAX: usize = 40;

fn units(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

fn take(text: &str, limit: usize) -> String {
    let mut used = 0;
    text.chars()
        .take_while(|c| {
            used += c.len_utf16();
            used <= limit
        })
        .collect()
}

fn cut(text: &str, limit: usize) -> String {
    let spaced: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let clean = redact_credentials(
        &spaced.split_whitespace().collect::<Vec<_>>().join(" "),
        &[],
    );
    if units(&clean) > limit {
        format!("{}…", take(&clean, limit - 1).trim_end())
    } else {
        clean
    }
}

static ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(^|[\s;&|(`])([A-Za-z_][A-Za-z0-9_]*)=(?:«redacted \d+ chars»|"(?:[^"\\]|\\.)*"|'[^']*'|[^\s;&|)`]*)"#).expect("pattern")
});

fn mask_assignments(command: &str) -> String {
    ASSIGNMENT.replace_all(command, "$1$2=…").into_owned()
}

fn split_segments(command: &str) -> Vec<String> {
    let chars: Vec<char> = command.chars().collect();
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut depth = 0usize;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if let Some(open) = quote {
            current.push(c);
            if c == open {
                quote = None;
            } else if c == '\\' && open == '"' && i + 1 < chars.len() {
                i += 1;
                current.push(chars[i]);
            }
            i += 1;
            continue;
        }
        if matches!(c, '\'' | '"' | '`') {
            quote = Some(c);
            current.push(c);
            i += 1;
            continue;
        }
        if c == '\\' && i + 1 < chars.len() {
            current.push(c);
            i += 1;
            current.push(chars[i]);
            i += 1;
            continue;
        }
        if c == '(' {
            depth += 1;
        } else if c == ')' {
            depth = depth.saturating_sub(1);
        }
        let before = i.checked_sub(1).map(|at| chars[at]);
        let redirect =
            c == '&' && (matches!(before, Some('>' | '<')) || chars.get(i + 1) == Some(&'>'));
        if depth == 0 && !redirect && matches!(c, ';' | '|' | '&' | '\n') {
            out.push(std::mem::take(&mut current));
        } else {
            current.push(c);
        }
        i += 1;
    }
    out.push(current);
    out.into_iter()
        .map(|segment| segment.trim().to_owned())
        .filter(|segment| !segment.is_empty())
        .collect()
}

fn split_words(segment: &str) -> Vec<String> {
    let chars: Vec<char> = segment.chars().collect();
    let mut out = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut quote: Option<char> = None;
    let mut i = 0;
    let in_quotes = |c: char| matches!(c, '"' | '\\' | '$' | '`');
    let bare =
        |c: char| in_quotes(c) || matches!(c, '\'' | ' ' | '&' | '|' | ';' | '(' | ')' | '<' | '>');
    while i < chars.len() {
        let c = chars[i];
        if let Some(open) = quote {
            if c == open {
                quote = None;
            } else if c == '\\' && open == '"' && chars.get(i + 1).is_some_and(|n| in_quotes(*n)) {
                i += 1;
                word.push(chars[i]);
            } else {
                word.push(c);
            }
            i += 1;
            continue;
        }
        if c == '\'' || c == '"' {
            quote = Some(c);
            started = true;
        } else if c == '\\' && chars.get(i + 1).is_some_and(|n| bare(*n)) {
            i += 1;
            word.push(chars[i]);
            started = true;
        } else if c.is_whitespace() {
            if started {
                out.push(std::mem::take(&mut word));
            }
            started = false;
        } else {
            word.push(c);
            started = true;
        }
        i += 1;
    }
    if started {
        out.push(word);
    }
    out
}

static ASSIGN_WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*=").expect("pattern"));
static SINGLE_FLAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^-[A-Za-z]$").expect("pattern"));
static NUMBERISH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d[\w.]*$").expect("pattern"));
static DURATION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\d+(?:\.\d+)?[smhd]?$").expect("pattern"));
static SCRIPT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\.(?:py|js|mjs|cjs|ts|mts|tsx|sh|bash|zsh|rb|pl|php|lua|r|jl|ps1|jar)$")
        .expect("pattern")
});
static INTERPRETER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:python[0-9.]*|pypy[0-9.]*|node|nodejs|deno|bun|ruby|perl|php|Rscript|tsx|ts-node|osascript|pwsh|powershell|cmd|lua|julia|java|sh|bash|zsh|dash|ksh|fish)$").expect("pattern")
});

fn is_assignment(word: &str) -> bool {
    ASSIGN_WORD.is_match(word)
}

fn is_flag(word: &str) -> bool {
    word.starts_with('-') && word.chars().count() > 1
}

fn base_name(word: &str) -> String {
    word.trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(word)
        .to_owned()
}

fn program_name(word: &str) -> String {
    let name = base_name(word);
    match name.len().checked_sub(4) {
        Some(at) if name.is_char_boundary(at) && name[at..].eq_ignore_ascii_case(".exe") => {
            name[..at].to_owned()
        }
        _ => name,
    }
}

const SHELLS: [&str; 6] = ["sh", "bash", "zsh", "dash", "ksh", "fish"];
const PREPARING: [&str; 22] = [
    "cd",
    "pushd",
    "popd",
    "export",
    "set",
    "unset",
    "source",
    ".",
    "alias",
    "true",
    ":",
    "shopt",
    "ulimit",
    "umask",
    "trap",
    "mkdir",
    "touch",
    "clear",
    "nvm",
    "pyenv",
    "conda",
    "deactivate",
];
const PREPARING_MORE: [&str; 2] = ["chmod", "eval"];
const PLUMBING: [&str; 27] = [
    "echo", "printf", "cat", "tee", "head", "tail", "grep", "egrep", "rg", "sort", "uniq", "wc",
    "sed", "awk", "cut", "tr", "jq", "xargs", "less", "more", "column", "sleep", "date", "wait",
    "test", "[", "ls",
];
const PLUMBING_MORE: [&str; 2] = ["pwd", "which"];
const RUNNERS: [&str; 8] = ["npm", "pnpm", "yarn", "bun", "uv", "poetry", "pdm", "hatch"];
const RUNNERS_MORE: [&str; 3] = ["deno", "pipenv", "rye"];
const RUNNER_VERBS: [&str; 5] = ["run", "exec", "x", "dlx", "run-script"];

fn wrapper_value_flags(name: &str) -> Option<&'static str> {
    Some(match name {
        "sudo" => "ugCDhprtUT",
        "doas" => "uC",
        "env" => "uSC",
        "nice" => "n",
        "ionice" => "cnp",
        "timeout" => "sk",
        "stdbuf" => "ioe",
        _ => return None,
    })
}

fn is_wrapper(name: &str) -> bool {
    wrapper_value_flags(name).is_some()
        || matches!(
            name,
            "nohup"
                | "time"
                | "exec"
                | "command"
                | "builtin"
                | "caffeinate"
                | "xvfb-run"
                | "chronic"
                | "unbuffer"
        )
}

fn program_of(words: &[String]) -> Option<(String, Vec<String>)> {
    let mut i = 0;
    loop {
        while i < words.len() && is_assignment(&words[i]) {
            i += 1;
        }
        let word = words.get(i)?;
        let name = program_name(word);
        if !is_wrapper(&name) {
            return Some((name, words[i + 1..].to_vec()));
        }
        i += 1;
        while i < words.len() && (is_flag(&words[i]) || is_assignment(&words[i])) {
            let flag = &words[i];
            i += 1;
            if SINGLE_FLAG.is_match(flag)
                && (wrapper_value_flags(&name).is_some_and(|flags| flags.contains(&flag[1..]))
                    || words.get(i).is_some_and(|next| NUMBERISH.is_match(next)))
            {
                i += 1;
            }
        }
        if name == "timeout" && words.get(i).is_some_and(|next| DURATION.is_match(next)) {
            i += 1;
        }
    }
}

fn plain_args(args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let word = &args[i];
        if word == "--" {
            i += 1;
            continue;
        }
        if is_flag(word) {
            if SINGLE_FLAG.is_match(word)
                && args.get(i + 1).is_some_and(|next| NUMBERISH.is_match(next))
            {
                i += 1;
            }
            i += 1;
            continue;
        }
        if !is_assignment(word) && !word.trim().is_empty() {
            out.push(word.clone());
        }
        i += 1;
    }
    out
}

fn site_of(raw: &str) -> Option<String> {
    let lower = raw.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return None;
    }
    let host = url::Url::parse(raw).ok()?.host_str()?.to_owned();
    let host = host.strip_prefix("www.").unwrap_or(&host).to_owned();
    (!host.is_empty()).then_some(host)
}

fn short_arg(word: &str) -> String {
    if let Some(site) = site_of(word) {
        return site;
    }
    let name = if word.contains(['/', '\\']) {
        base_name(word)
    } else {
        word.to_owned()
    };
    if units(&name) > ARG_MAX {
        format!("{}…", take(&name, ARG_MAX - 1))
    } else {
        name
    }
}

fn interpreter_target(name: &str, args: &[String]) -> String {
    let inline = if SHELLS.contains(&name) {
        args.iter().position(|word| {
            word.len() > 1
                && word.starts_with('-')
                && word[1..].chars().all(|c| c.is_ascii_lowercase())
                && word.contains('c')
        })
    } else if matches!(name.to_lowercase().as_str(), "pwsh" | "powershell") {
        args.iter()
            .position(|word| matches!(word.to_lowercase().as_str(), "-c" | "-command"))
    } else if name.eq_ignore_ascii_case("cmd") {
        args.iter().position(|word| word.eq_ignore_ascii_case("/c"))
    } else {
        None
    };
    if let Some(at) = inline
        && let Some(rest) = args.get(at + 1)
    {
        let script = args[at + 1..].join(" ");
        let _ = rest;
        return command_target(&script).unwrap_or_else(|| name.to_owned());
    }
    let mut i = 0;
    while i < args.len() {
        let word = &args[i];
        if word == "-m"
            && let Some(module) = args.get(i + 1)
        {
            return module.clone();
        }
        if matches!(word.as_str(), "-c" | "-e" | "--eval" | "-p" | "--print") {
            return name.to_owned();
        }
        if word == "-jar"
            && let Some(jar) = args.get(i + 1)
        {
            return base_name(jar);
        }
        if matches!(word.as_str(), "-W" | "-X" | "-I") {
            i += 2;
            continue;
        }
        if is_flag(word) {
            i += 1;
            continue;
        }
        if (name == "deno" || name == "bun") && matches!(word.as_str(), "run" | "test" | "task") {
            let rest = plain_args(&args[i + 1..]);
            return match rest.first() {
                Some(first) if SCRIPT.is_match(first) => base_name(first),
                Some(first) => format!("{name} {word} {}", short_arg(first)),
                None => format!("{name} {word}"),
            };
        }
        return if SCRIPT.is_match(word) || word.contains(['/', '\\']) {
            base_name(word)
        } else if name == "bun" {
            format!("bun {}", short_arg(word))
        } else {
            base_name(word)
        };
    }
    name.to_owned()
}

fn segment_target(segment: &str) -> Option<String> {
    let trimmed = segment.trim();
    if trimmed.starts_with('(') && trimmed.ends_with(')') && trimmed.len() >= 2 {
        return command_target(&trimmed[1..trimmed.len() - 1]);
    }
    let (name, args) = program_of(&split_words(segment))?;
    if name.is_empty() {
        return None;
    }
    if SCRIPT.is_match(&name) {
        return Some(name);
    }
    if INTERPRETER.is_match(&name) {
        return Some(interpreter_target(&name, &args));
    }
    let filtered: Vec<String> = if name == "git" {
        args.iter()
            .enumerate()
            .filter(|(i, _)| {
                !i.checked_sub(1)
                    .is_some_and(|before| matches!(args[before].as_str(), "-C" | "-c"))
            })
            .map(|(_, word)| word.clone())
            .collect()
    } else {
        args
    };
    let plain = plain_args(&filtered);
    if let Some(site) = plain.iter().find_map(|word| site_of(word)) {
        return Some(format!("{name} {site}"));
    }
    let Some(first) = plain.first() else {
        return Some(name);
    };
    let runner = RUNNERS.contains(&name.as_str()) || RUNNERS_MORE.contains(&name.as_str());
    if runner
        && (RUNNER_VERBS.contains(&first.as_str()) || first == "task")
        && let Some(second) = plain.get(1)
    {
        return Some(format!("{name} {first} {}", short_arg(second)));
    }
    Some(format!("{name} {}", short_arg(first)))
}

fn segment_program(segment: &str) -> String {
    let words = split_words(segment.strip_prefix('(').unwrap_or(segment));
    program_of(&words).map(|(name, _)| name).unwrap_or_default()
}

static REDACTED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"«redacted \d+ chars»").expect("pattern"));

fn command_target(command: &str) -> Option<String> {
    let segments = split_segments(&REDACTED.replace_all(command, "«redacted»"));
    if segments.is_empty() {
        return None;
    }
    let names: Vec<String> = segments
        .iter()
        .map(|segment| segment_program(segment))
        .collect();
    let preparing = |name: &str| PREPARING.contains(&name) || PREPARING_MORE.contains(&name);
    let plumbing = |name: &str| PLUMBING.contains(&name) || PLUMBING_MORE.contains(&name);
    let main = names
        .iter()
        .position(|name| !name.is_empty() && !preparing(name) && !plumbing(name));
    let fallback = names
        .iter()
        .position(|name| !name.is_empty() && !preparing(name));
    let target = segment_target(&segments[main.or(fallback).unwrap_or(0)])?;
    Some(cut(&target, TARGET_MAX))
}

fn parsed_input(input: Option<&str>) -> Option<Value> {
    let input = input.filter(|input| !input.trim().is_empty())?;
    match omb_backend::json_input::from_str::<Value>(input) {
        Ok(Value::String(text)) => Some(Value::String(text)),
        Ok(value @ Value::Object(_)) => Some(value),
        _ => Some(Value::String(input.to_owned())),
    }
}

fn input_field(parsed: &Option<Value>, names: &[&str]) -> Option<String> {
    for name in names {
        match parsed {
            Some(Value::Object(map)) => {
                if let Some(Value::String(value)) = map.get(*name)
                    && !value.trim().is_empty()
                {
                    return Some(value.clone());
                }
            }
            Some(Value::String(text)) => {
                let pattern = format!(r#""{}"\s*:\s*"((?:[^"\\]|\\.)*)""#, regex::escape(name));
                if let Some(found) = Regex::new(&pattern).ok().and_then(|re| re.captures(text))
                    && let Ok(Value::String(value)) =
                        omb_backend::json_input::from_str::<Value>(&format!("\"{}\"", &found[1]))
                    && !value.trim().is_empty()
                {
                    return Some(value);
                }
            }
            _ => {}
        }
    }
    None
}

fn progress_file(path: &str) -> Option<String> {
    let trimmed = path.trim_end_matches(['/', '\\']);
    let name: String = trimmed
        .rsplit(['/', '\\'])
        .next()?
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    Some(if name.chars().count() > 60 {
        format!("{}…", name.chars().take(57).collect::<String>())
    } else {
        name.to_owned()
    })
}

fn with_detail(mut step: Map<String, Value>, detail: Option<&str>) -> Value {
    let shown = detail
        .map(|detail| cut(detail, DETAIL_MAX))
        .unwrap_or_default();
    if !shown.is_empty() && step["target"] != json!(shown) {
        step.insert("detail".into(), json!(shown));
    }
    Value::Object(step)
}

fn step_of(activity: &str, target: String) -> Map<String, Value> {
    Map::from_iter([
        ("activity".to_owned(), json!(activity)),
        ("target".to_owned(), json!(target)),
    ])
}

static WEB_SEARCH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)web.?search|search.?(?:the.?)?web|google.?search|brave.?search|bing.?search|tavily|exa.?search|duckduckgo|perplexity|internet.?search").expect("pattern")
});
static FETCH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)fetch|read.?page|read.?url|get.?page|scrape|crawl").expect("pattern")
});
static WRITE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(?:write|write.?file|create.?file)$").expect("pattern"));
static EDIT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:edit|multi.?edit|notebook.?edit|str.?replace|replace|apply.?patch)$")
        .expect("pattern")
});
static READ: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(?:read|read.?file|view|open.?file)$").expect("pattern"));

/// The step of a tool call that just started, or none when nothing about it reads as a step.
pub(super) fn tool_step(title: &str, summary: Option<&str>, input: Option<&str>) -> Option<Value> {
    let title = match title.strip_prefix("mcp__") {
        Some(rest) => rest.split_once("__").map_or(title, |(_, tool)| tool),
        None => title,
    }
    .trim();
    let parsed = parsed_input(input);
    if let Some(summary) = summary.filter(|summary| !summary.trim().is_empty()) {
        let target = command_target(summary)?;
        return Some(with_detail(
            step_of("command", target),
            Some(&mask_assignments(summary)),
        ));
    }
    if WEB_SEARCH.is_match(title) {
        let query = match &parsed {
            Some(Value::String(text)) if !text.trim_start().starts_with('{') => Some(text.clone()),
            _ => input_field(&parsed, &["query", "q", "search_query", "searchQuery"]),
        }?;
        let target = cut(&query, TARGET_MAX);
        return (!target.is_empty()).then(|| with_detail(step_of("web", target), Some(&query)));
    }
    let url = input_field(&parsed, &["url", "uri", "href", "link"]);
    if let Some(url) = url.filter(|_| FETCH.is_match(title)) {
        let site = site_of(url.trim())?;
        let parsed_url = url::Url::parse(url.trim()).ok()?;
        let host = parsed_url
            .host_str()?
            .strip_prefix("www.")
            .unwrap_or(parsed_url.host_str()?)
            .to_owned();
        let path = if parsed_url.path() == "/" {
            ""
        } else {
            parsed_url.path()
        };
        return Some(with_detail(
            step_of("fetch", cut(&site, TARGET_MAX)),
            Some(&format!("{host}{path}")),
        ));
    }
    let activity = if WRITE.is_match(title) {
        "write"
    } else if EDIT.is_match(title) {
        "edit"
    } else if READ.is_match(title) {
        "read"
    } else {
        return None;
    };
    let file = progress_file(&input_field(
        &parsed,
        &["file_path", "notebook_path", "path", "filePath", "file"],
    )?)?;
    Some(Value::Object(step_of(activity, cut(&file, TARGET_MAX))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_read_like_nodes() {
        let step = |title, summary, input| tool_step(title, summary, input);
        assert_eq!(
            step(
                "ls -la",
                Some("ls -la"),
                Some("{\n  \"command\": \"ls -la\"\n}")
            ),
            Some(json!({"activity": "command", "target": "ls", "detail": "ls -la"}))
        );
        assert_eq!(
            step("web_search", None, Some("OpenMausBot")),
            Some(json!({"activity": "web", "target": "OpenMausBot"}))
        );
        assert_eq!(
            step("t", Some("cd x && FOO=bar pnpm run build"), None),
            Some(
                json!({"activity": "command", "target": "pnpm run build", "detail": "cd x && FOO=… pnpm run build"})
            )
        );
        assert_eq!(
            step("Read", None, Some(r#"{"file_path":"/a/b/c.rs"}"#)),
            Some(json!({"activity": "read", "target": "c.rs"}))
        );
        assert_eq!(step("other", None, None), None);
    }
}
