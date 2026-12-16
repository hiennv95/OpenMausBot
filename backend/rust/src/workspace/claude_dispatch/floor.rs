//! The never-list of shell commands that nothing approves automatically, read the way pinned Node reads it on a
//! Unix server. Security invariant: a line not read to its end is unreadable, never clear.

use regex::Regex;
use std::sync::LazyLock;

/// Stands for the home directory in a lexed word.
const HOME: char = '\u{E000}';
/// Stands for anything else substituted at run time.
const DYNAMIC: char = '\u{E001}';
const MAX_NESTING: usize = 40;
const MAX_DEPTH: usize = 4;
/// In UTF-16 units.
const MAX_COMMAND_LENGTH: usize = 32 * 1024;

#[derive(Debug, PartialEq)]
pub(super) struct Block {
    pub rule: &'static str,
    pub label: String,
}

#[derive(Debug, PartialEq)]
pub(super) enum Reading {
    Clear,
    Blocked(Block),
    Unreadable,
}

pub(super) struct Host<'a> {
    /// macOS finds `/ETC` where Linux does not, and keeps `/etc` under `/private`.
    pub mac: bool,
    pub home: Option<&'a str>,
}

macro_rules! regex {
    ($pattern:expr) => {{
        static PATTERN: LazyLock<Regex> = LazyLock::new(|| Regex::new($pattern).expect("pattern"));
        &*PATTERN
    }};
}

pub(super) fn read(command: &str, host: &Host) -> Reading {
    if command.chars().all(js_space) {
        return Reading::Clear;
    }
    if command.encode_utf16().count() > MAX_COMMAND_LENGTH {
        return Reading::Unreadable;
    }
    let scratch = regex!(
        r"(?i)^(?:/private)?/(?:tmp|var/tmp|var/folders)(?:/|$)|^/dev/shm(?:/|$)|^[A-Za-z]:[\\/](?:te?mp|windows[\\/]temp)(?:[\\/]|$)|[\\/]appdata[\\/]local[\\/]temp(?:[\\/]|$)"
    );
    let host = Host {
        mac: host.mac,
        home: host.home.filter(|home| {
            !home.is_empty() && !scratch.is_match(home.trim_end_matches(['/', '\\']))
        }),
    };
    // A command cannot forge the lexer's markers.
    let line = command.replace([HOME, DYNAMIC], "\u{FFFD}");
    let mut pass = Pass { host, synced: true };
    match scan(&line, &mut pass, Mode::Posix, 0) {
        Some(block) => Reading::Blocked(block),
        None if pass.synced => Reading::Clear,
        None => Reading::Unreadable,
    }
}

fn js_space(ch: char) -> bool {
    (ch.is_whitespace() && ch != '\u{85}') || ch == '\u{feff}'
}

#[derive(Default)]
struct Command {
    words: Vec<String>,
    /// Redirection targets.
    writes: Vec<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum Next {
    Argument,
    Write,
    Read,
    Heredoc { tabs: bool },
}

struct Script {
    command: Command,
    word: Option<String>,
    next: Next,
}

struct Lexer {
    source: Vec<char>,
    /// PowerShell escapes with a backtick, so a backslash there is an ordinary character.
    windows: bool,
    commands: Vec<Command>,
    heredocs: Vec<(String, bool)>,
    bare: String,
    at: usize,
    nesting: usize,
    synced: bool,
}

impl Lexer {
    fn peek(&self, offset: usize) -> Option<char> {
        self.source.get(self.at + offset).copied()
    }

    fn slice(&self, from: usize, to: usize) -> String {
        let to = to.min(self.source.len());
        self.source[from.min(to)..to].iter().collect()
    }

    fn end_of(&self, mark: char, from: usize) -> usize {
        self.source
            .iter()
            .skip(from)
            .position(|ch| *ch == mark)
            .map_or(self.source.len(), |found| from + found)
    }

    fn variable(&self, name: &str) -> String {
        if !self.windows {
            // ${HOME:?} and ${HOME?message} are $HOME, or an error when it is unset.
            let home = regex!(r"^HOME(?::?\?[^}]*)?$").is_match(name);
            return (if home { HOME } else { DYNAMIC }).to_string();
        }
        let key = name.to_lowercase();
        if key == "home" {
            return HOME.to_string();
        }
        let windows = key.strip_prefix("env:").and_then(|key| match key {
            "userprofile" | "home" => Some(HOME.to_string()),
            "systemdrive" | "homedrive" => Some("C:".to_owned()),
            "systemroot" | "windir" => Some("C:\\Windows".to_owned()),
            "programfiles" => Some("C:\\Program Files".to_owned()),
            "programfiles(x86)" => Some("C:\\Program Files (x86)".to_owned()),
            "programdata" | "allusersprofile" => Some("C:\\ProgramData".to_owned()),
            _ => None,
        });
        windows.unwrap_or_else(|| DYNAMIC.to_string())
    }

    fn nested(&mut self, shut: char) {
        // Bash reads a pending heredoc body after the line, not at a newline inside a substitution on it.
        let outer = std::mem::take(&mut self.heredocs);
        self.nesting += 1;
        if self.nesting > MAX_NESTING {
            self.at = self.source.len();
            self.synced = false;
        } else if !self.script(Some(shut)) {
            self.synced = false;
        }
        self.nesting -= 1;
        if !self.heredocs.is_empty() {
            self.synced = false;
        }
        self.heredocs = outer;
    }

    /// Reads a `$(…)` or backtick substitution as commands, leaving `at` on its last character.
    fn substitution(&mut self) -> bool {
        let tick = self.peek(0) == Some('`');
        if self.windows || !(tick || (self.peek(0) == Some('$') && self.peek(1) == Some('('))) {
            return false;
        }
        self.at += if tick { 1 } else { 2 };
        self.nested(if tick { '`' } else { ')' });
        self.at -= 1;
        true
    }

    fn balanced(&mut self, open: char, shut: char, in_double_quotes: bool) -> String {
        let from = self.at;
        let mut depth = 1;
        while self.at < self.source.len() {
            let c = self.source[self.at];
            if c == '\\' && !self.windows {
                self.at += 1;
            } else if c == '\'' && !in_double_quotes {
                self.at = self.end_of('\'', self.at + 1);
            } else if c == '"' {
                self.at += 1;
                while self.peek(0).is_some_and(|c| c != '"') {
                    if self.peek(0) == Some('\\') && !self.windows {
                        self.at += 1;
                    } else {
                        self.substitution();
                    }
                    self.at += 1;
                }
            } else if self.substitution() {
            } else if c == open {
                depth += 1;
            } else if c == shut {
                depth -= 1;
                if depth == 0 {
                    let text = self.slice(from, self.at);
                    self.at += 1;
                    return text;
                }
            }
            self.at += 1;
        }
        self.synced = false;
        self.slice(from, self.source.len())
    }

    fn variable_at(&mut self, in_double_quotes: bool) -> String {
        let next = self.peek(1);
        if next == Some('{') {
            self.at += 2;
            let name = self.balanced('{', '}', in_double_quotes);
            return self.variable(&name);
        }
        if next == Some('\'') && !self.windows && !in_double_quotes {
            // $'…' decodes escapes such as \x2f, so its text is not read here.
            self.at += 2;
            while self.peek(0).is_some_and(|c| c != '\'') {
                if self.peek(0) == Some('\\') {
                    self.at += 1;
                }
                self.at += 1;
            }
            if self.at >= self.source.len() {
                self.synced = false;
            }
            self.at += 1;
            return DYNAMIC.to_string();
        }
        let tail = self.slice(self.at + 1, self.at + 130);
        if let Some(found) = regex!(r"^[A-Za-z_][A-Za-z0-9_]*").find(&tail) {
            let mut name = found.as_str().to_owned();
            self.at += 1 + name.len();
            if self.windows && name.eq_ignore_ascii_case("env") {
                let tail = self.slice(self.at, self.at + 130);
                if let Some(scoped) = regex!(r"^:[A-Za-z0-9_]+").find(&tail) {
                    self.at += scoped.as_str().len();
                    name.push_str(scoped.as_str());
                }
            }
            return self.variable(&name);
        }
        if next.is_some_and(|c| c.is_ascii_digit() || "@*#?$!_-".contains(c)) {
            self.at += 2;
            return DYNAMIC.to_string();
        }
        self.at += 1;
        "$".to_owned()
    }

    fn dollar(&mut self, in_double_quotes: bool) -> String {
        if self.peek(1) != Some('(') {
            return self.variable_at(in_double_quotes);
        }
        self.at += 2;
        self.nested(')');
        DYNAMIC.to_string()
    }

    fn end_word(&mut self, script: &mut Script) {
        let Some(word) = script.word.take() else {
            return;
        };
        match script.next {
            Next::Argument => script.command.words.push(word),
            Next::Write => script.command.writes.push(word),
            Next::Read => {}
            Next::Heredoc { tabs } => self.heredocs.push((word, tabs)),
        }
        script.next = Next::Argument;
    }

    fn cut(&mut self, script: &mut Script, skip: usize) {
        self.end_word(script);
        script.next = Next::Argument;
        let command = std::mem::take(&mut script.command);
        if !command.words.is_empty() || !command.writes.is_empty() {
            self.commands.push(command);
        }
        self.at += skip;
    }

    fn quoted(&mut self, script: &mut Script) {
        while let Some(c) = self.peek(0) {
            let after = self.peek(1);
            if c == '"' {
                self.at += 1;
                return;
            }
            if !self.windows && c == '\\' && after.is_some_and(|a| "$`\"\\\n".contains(a)) {
                if after != Some('\n') {
                    script.add(after.expect("matched escape"));
                }
                self.at += 2;
            } else if let (true, '`', Some(after)) = (self.windows, c, after) {
                script.add(after);
                self.at += 2;
            } else if c == '$' {
                let text = self.dollar(true);
                script.push(&text);
            } else if c == '`' && !self.windows {
                self.at += 1;
                self.nested('`');
                script.add(DYNAMIC);
            } else {
                script.add(c);
                self.at += 1;
            }
        }
        self.synced = false;
    }

    /// Whether `&2` or `&-` follows a redirection.
    fn duplicate(&mut self) -> bool {
        let tail = self.slice(self.at, self.at + 12);
        if let Some(found) = regex!(r"^&[0-9-]+").find(&tail) {
            self.at += found.as_str().len();
            return true;
        }
        if self.peek(0) == Some('&') {
            self.at += 1;
        }
        false
    }

    /// Reads commands until `close`; false when it ended anywhere else.
    fn script(&mut self, close: Option<char>) -> bool {
        let mut script = Script {
            command: Command::default(),
            word: None,
            next: Next::Argument,
        };
        let mut depth = 0_usize;
        while self.at < self.source.len() {
            let c = self.source[self.at];
            let after = self.peek(1);
            if Some(c) == close && depth == 0 {
                self.cut(&mut script, 1);
                return true;
            }
            let escape = if self.windows {
                c == '^' || c == '`'
            } else {
                c == '\\'
            };
            if escape {
                // An escaped newline continues the line; anything else is itself.
                if let Some(after) = after.filter(|a| *a != '\n') {
                    script.add(after);
                }
                self.at += 2;
            } else if c == '\'' {
                let end = self.end_of('\'', self.at + 1);
                if end == self.source.len() {
                    self.synced = false;
                }
                let text = self.slice(self.at + 1, end);
                script.push(&text);
                self.at = end + 1;
            } else if c == '"' {
                script.push("");
                self.at += 1;
                self.quoted(&mut script);
            } else if c == '$' {
                let text = self.dollar(false);
                script.push(&text);
            } else if c == '`' {
                self.at += 1;
                self.nested('`');
                script.add(DYNAMIC);
            } else if matches!(c, ' ' | '\t' | '\r') {
                self.end_word(&mut script);
                self.bare.push(c);
                self.at += 1;
            } else if c == '\n' {
                self.cut(&mut script, 1);
                self.bare.push(c);
                // A heredoc body is input, not commands.
                for (end_word, tabs) in std::mem::take(&mut self.heredocs) {
                    let mut ended = false;
                    while self.at < self.source.len() && !ended {
                        let end = self.end_of('\n', self.at);
                        let line = self.slice(self.at, end);
                        let line = line.strip_suffix('\r').unwrap_or(&line);
                        self.at = (end + 1).min(self.source.len());
                        ended = if tabs {
                            line.trim_start_matches('\t') == end_word
                        } else {
                            line == end_word
                        };
                    }
                    if !ended {
                        self.synced = false;
                    }
                }
            } else if c == '#' && script.word.is_none() {
                self.at = self.end_of('\n', self.at);
            } else if c == ';' || c == '|' || (c == '&' && after != Some('>')) {
                self.bare.push(c);
                self.cut(&mut script, 1);
            } else if c == '(' && self.opens_data(&script) {
                // Inside a word `( … )` is data, except `name()` and a leading keyword.
                self.at += 1;
                self.balanced('(', ')', false);
                script.add(DYNAMIC);
            } else if c == '(' || c == ')' {
                self.bare.push(c);
                depth = if c == '(' {
                    depth + 1
                } else {
                    depth.saturating_sub(1)
                };
                self.cut(&mut script, 1);
            } else if (c == '<' || c == '>') && after == Some('(') {
                self.at += 2;
                self.nested(')');
                script.add(DYNAMIC);
            } else if c == '<' || c == '>' || c == '&' {
                // Digits right before a redirection name a descriptor (2>).
                if script.word.as_deref().is_some_and(|word| {
                    !word.is_empty() && word.bytes().all(|b| b.is_ascii_digit())
                }) {
                    script.word = None;
                } else {
                    self.end_word(&mut script);
                }
                self.bare.push(c);
                self.at += if c == '&' { 2 } else { 1 };
                if c != '<' {
                    if matches!(self.peek(0), Some('>' | '|')) {
                        self.at += 1;
                    }
                    script.next = if self.duplicate() {
                        Next::Argument
                    } else {
                        Next::Write
                    };
                } else if self.peek(0) == Some('<') {
                    self.at += 1;
                    let here_string = self.peek(0) == Some('<') || self.windows;
                    let tabs = !here_string && self.peek(0) == Some('-');
                    if self.peek(0) == Some('<') || tabs {
                        self.at += 1;
                    }
                    script.next = if here_string {
                        Next::Read
                    } else {
                        Next::Heredoc { tabs }
                    };
                } else if self.peek(0) == Some('>') {
                    self.at += 1;
                    script.next = Next::Write;
                } else {
                    script.next = if self.duplicate() {
                        Next::Argument
                    } else {
                        Next::Read
                    };
                }
            } else if c == '~' && script.word.is_none() {
                // `~` and `~/…` are the home directory; `~name` is somebody else's.
                let home = after.is_none_or(|a| {
                    js_space(a) || "/;&|()<>`".contains(a) || (self.windows && a == '\\')
                });
                script.add(if home { HOME } else { DYNAMIC });
                self.bare.push(c);
                self.at += 1;
            } else {
                script.add(c);
                self.bare.push(c);
                self.at += 1;
            }
        }
        self.cut(&mut script, 0);
        if depth > 0 {
            self.synced = false;
        }
        close.is_none()
    }

    fn opens_data(&self, script: &Script) -> bool {
        let Some(word) = script.word.as_deref() else {
            return false;
        };
        let empty_pair = self
            .source
            .iter()
            .take(self.at + 40)
            .skip(self.at + 1)
            .find(|c| !js_space(**c))
            == Some(&')');
        !empty_pair && !(script.command.words.is_empty() && (keyword(word) || word == "time"))
    }
}

impl Script {
    fn add(&mut self, ch: char) {
        self.word.get_or_insert_default().push(ch);
    }

    fn push(&mut self, text: &str) {
        self.word.get_or_insert_default().push_str(text);
    }
}

fn keyword(word: &str) -> bool {
    matches!(
        word,
        "if" | "then" | "else" | "elif" | "do" | "while" | "until" | "!" | "{"
    )
}

fn lex(source: &str, windows: bool) -> (Vec<Command>, String, bool) {
    let mut lexer = Lexer {
        source: source.chars().collect(),
        windows,
        commands: Vec::new(),
        heredocs: Vec::new(),
        bare: String::new(),
        at: 0,
        nesting: 0,
        synced: true,
    };
    lexer.script(None);
    let synced = lexer.synced && lexer.heredocs.is_empty();
    (lexer.commands, lexer.bare, synced)
}

/// A function that pipes itself into itself in the background, then runs.
fn fork_bomb(bare: &str) -> bool {
    macro_rules! space {
        () => {
            r"[\t\n\x0B\x0C\r \xA0\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}]"
        };
    }
    macro_rules! name {
        () => {
            "([A-Za-z_:.][A-Za-z0-9_:.-]{0,63})"
        };
    }
    macro_rules! bomb {
        ($head:expr) => {
            Regex::new(&format!(
                r"(?:^|{s_or}){head}{s}*\{{{s}*{n}{s}*\|{s}*{n}{s}*&{s}*\}}{s}*;?{s}*{n}",
                s_or = concat!("(?:", space!(), r"|[;&|(){}])"),
                head = $head,
                s = space!(),
                n = name!(),
            ))
            .expect("fork bomb pattern")
        };
    }
    static BOMBS: LazyLock<[Regex; 2]> = LazyLock::new(|| {
        [
            bomb!(format!(r"{n}{s}*\({s}*\)", n = name!(), s = space!())),
            bomb!(format!(
                r"function{s}+{n}{s}*(?:\({s}*\))?",
                n = name!(),
                s = space!()
            )),
        ]
    });
    BOMBS.iter().any(|bomb| {
        let mut from = 0;
        while let Some(found) = bomb.captures_at(bare, from) {
            let whole = found.get(0).expect("whole match");
            let again = bare[whole.end()..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric() || "_:.-".contains(c));
            if !again && (2..=4).all(|group| found[group] == found[1]) {
                return true;
            }
            from = whole.start()
                + bare[whole.start()..]
                    .chars()
                    .next()
                    .map_or(1, char::len_utf8);
            if from > bare.len() {
                break;
            }
        }
        false
    })
}

/// Commands that run the command after them.
#[derive(Default)]
struct Prefix {
    values: &'static str,
    named: &'static [&'static str],
    operands: usize,
    /// Options that only report on the command.
    asks: &'static str,
    asks_named: &'static [&'static str],
    /// `env -S`, whose value is more arguments.
    split: Option<(char, &'static str)>,
    lone_dash: bool,
    assigns: bool,
}

fn prefix(program: &str) -> Option<Prefix> {
    Some(match program {
        "sudo" => Prefix {
            values: "CDghpRrtTUu",
            named: &[
                "user",
                "group",
                "host",
                "prompt",
                "chdir",
                "chroot",
                "role",
                "type",
                "other-user",
                "close-from",
                "command-timeout",
            ],
            asks: "l",
            asks_named: &["list"],
            ..Prefix::default()
        },
        "doas" => Prefix {
            values: "Cu",
            ..Prefix::default()
        },
        "env" => Prefix {
            values: "uCS",
            named: &["unset", "chdir", "split-string"],
            split: Some(('S', "split-string")),
            lone_dash: true,
            assigns: true,
            ..Prefix::default()
        },
        "nice" => Prefix {
            values: "n",
            named: &["adjustment"],
            ..Prefix::default()
        },
        "timeout" => Prefix {
            values: "ks",
            named: &["kill-after", "signal"],
            operands: 1,
            ..Prefix::default()
        },
        "exec" => Prefix {
            values: "a",
            ..Prefix::default()
        },
        "command" => Prefix {
            asks: "vV",
            ..Prefix::default()
        },
        "nohup" | "time" | "builtin" | "busybox" => Prefix::default(),
        _ => return None,
    })
}

fn program_name(word: &str) -> String {
    let name = word
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(word)
        .to_lowercase();
    [".exe", ".com", ".cmd", ".bat"]
        .iter()
        .find_map(|suffix| name.strip_suffix(suffix))
        .unwrap_or(&name)
        .to_owned()
}

/// The words `env -S` makes of its value, or None where env would expand something.
fn split_words(value: Option<&str>) -> Option<Vec<String>> {
    let Some(value) = value else {
        return Some(Vec::new());
    };
    if value.contains(['$', '\\', '#', DYNAMIC]) {
        return None;
    }
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    for ch in value.chars() {
        if let Some(open) = quote {
            if ch == open {
                quote = None;
            } else {
                word.get_or_insert_default().push(ch);
            }
        } else if ch == '\'' || ch == '"' {
            quote = Some(ch);
            word.get_or_insert_default();
        } else if js_space(ch) {
            words.extend(word.take());
        } else {
            word.get_or_insert_default().push(ch);
        }
    }
    if quote.is_some() {
        return None;
    }
    words.extend(word);
    Some(words)
}

fn is_option(word: &str) -> bool {
    let mut chars = word.chars();
    chars.next() == Some('-')
        && chars
            .next()
            .is_some_and(|c| !matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}'))
}

/// Index of the command word past assignments, keywords and prefix commands.
fn command_index(words: &mut Vec<String>, synced: &mut bool) -> Option<usize> {
    let mut index = 0;
    while index < words.len() {
        let word = &words[index];
        if regex!(r"^[A-Za-z_][A-Za-z0-9_]*\+?=").is_match(word) || keyword(word) {
            index += 1;
            continue;
        }
        if word == "function" {
            index += 2;
            continue;
        }
        let Some(prefix) = prefix(&program_name(word)) else {
            return Some(index);
        };
        index += 1;
        while index < words.len() && is_option(&words[index]) {
            let option = words[index].clone();
            index += 1;
            if option == "--" {
                break;
            }
            let line: Option<String>;
            let spliced;
            if let Some(long) = option.strip_prefix("--") {
                if prefix.asks_named.contains(&long) {
                    return None;
                }
                let (name, attached) = match long.split_once('=') {
                    Some((name, attached)) => (name, Some(attached)),
                    None => (long, None),
                };
                if !name.is_empty()
                    && prefix
                        .split
                        .is_some_and(|(_, named)| named.starts_with(name))
                {
                    line = attached
                        .map(str::to_owned)
                        .or_else(|| words.get(index).cloned());
                    spliced = if attached.is_none() { 2 } else { 1 };
                } else {
                    if prefix.named.contains(&long) {
                        index += 1;
                    } else if !name.is_empty()
                        && attached.is_none()
                        && prefix.named.iter().any(|known| known.starts_with(name))
                    {
                        // getopt_long accepts any unambiguous start, so the next word may be its value.
                        *synced = false;
                    }
                    continue;
                }
            } else {
                // The first letter taking a value ends a cluster.
                let letters: Vec<char> = option.chars().skip(1).collect();
                let value = letters
                    .iter()
                    .position(|letter| prefix.values.contains(*letter));
                if letters[..value.unwrap_or(letters.len())]
                    .iter()
                    .any(|letter| prefix.asks.contains(*letter))
                {
                    return None;
                }
                match value {
                    Some(value)
                        if prefix
                            .split
                            .is_some_and(|(letter, _)| letter == letters[value]) =>
                    {
                        let rest: String = letters[value + 1..].iter().collect();
                        spliced = if rest.is_empty() { 2 } else { 1 };
                        line = if rest.is_empty() {
                            words.get(index).cloned()
                        } else {
                            Some(rest)
                        };
                    }
                    _ => {
                        if value.is_some_and(|value| value + 1 == letters.len()) {
                            index += 1;
                        }
                        continue;
                    }
                }
            }
            let Some(parts) = split_words(line.as_deref()) else {
                *synced = false;
                return None;
            };
            index -= 1;
            let end = (index + spliced).min(words.len());
            words.splice(index..end, parts);
        }
        if prefix.lone_dash && words.get(index).is_some_and(|word| word == "-") {
            index += 1;
        }
        if prefix.assigns {
            while words.get(index).is_some_and(|word| word.contains('=')) {
                index += 1;
            }
        }
        index += prefix.operands;
    }
    None
}

/// The command line a shell is handed with `-c`.
fn inline_script(args: &[String]) -> Option<&str> {
    let mut inline = false;
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--" {
        } else if regex!(r"^--[a-z-]+$").is_match(arg) {
            if arg == "--rcfile" || arg == "--init-file" {
                index += 1;
            }
        } else if regex!(r"^[-+][A-Za-z]+$").is_match(arg) {
            if arg.starts_with('-') && arg.contains('c') {
                inline = true;
            }
            if arg.ends_with(['o', 'O']) {
                index += 1;
            }
        } else {
            return inline.then_some(arg);
        }
        index += 1;
    }
    None
}

/// What `rm` deletes, or None when not recursive.
fn rm_targets(args: &[String]) -> Option<Vec<&str>> {
    let mut targets = Vec::new();
    let mut recursive = false;
    let mut operands_only = false;
    for arg in args {
        if operands_only || !is_option(arg) {
            targets.push(arg.as_str());
        } else if arg == "--" {
            operands_only = true;
        } else if regex!(r"^-[dfiIPvWx]*[rR][dfiIPRrvWx]*$").is_match(arg)
            || (arg.len() > 2 && "--recursive".starts_with(arg.as_str()))
        {
            recursive = true;
        }
    }
    recursive.then_some(targets)
}

struct Pass<'a> {
    host: Host<'a>,
    synced: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Posix,
    PowerShell,
}

fn block(rule: &'static str, label: impl Into<String>) -> Option<Block> {
    Some(Block {
        rule,
        label: label.into(),
    })
}

fn delete_home() -> Option<Block> {
    block("delete-home", "recursive delete of the home directory")
}

/// The rule a recursive delete of this path meets.
fn posix_target(word: &str, host: &Host) -> Option<Block> {
    if word.contains(DYNAMIC) {
        return None;
    }
    let from_home = word.starts_with(HOME);
    let path = word.strip_prefix(HOME).unwrap_or(word);
    if path.contains(HOME) || !(path.starts_with('/') || (from_home && path.is_empty())) {
        return None;
    }
    let mut parts = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(segment),
        }
    }
    if matches!(parts.last(), Some(&("*" | "*.*"))) {
        parts.pop();
    }
    // `~/..` holds home; `~/../name` cannot be placed, so it is allowed.
    if from_home {
        return if parts.is_empty() {
            delete_home()
        } else {
            None
        };
    }
    if parts.is_empty() {
        return block("delete-root", "recursive delete of the filesystem root");
    }
    let spelled = format!("/{}", parts.join("/"));
    let same = |left: &str, right: &str| {
        if host.mac {
            left.to_lowercase() == right.to_lowercase()
        } else {
            left == right
        }
    };
    let system = [
        "/etc",
        "/usr",
        "/bin",
        "/sbin",
        "/var",
        "/boot",
        "/home",
        "/lib",
        "/lib32",
        "/lib64",
        "/libx32",
        "/lib*",
        "/System",
        "/Library",
        "/Applications",
        "/Users",
    ];
    let mac: &[&str] = if host.mac {
        &["/private", "/private/etc", "/private/var"]
    } else {
        &[]
    };
    if let Some(directory) = system
        .iter()
        .chain(mac)
        .find(|directory| same(directory, &spelled))
    {
        return block(
            "delete-system-directory",
            format!("recursive delete of {directory}"),
        );
    }
    let home = host.home.map(|home| home.replace('\\', "/"))?;
    let home = home.trim_end_matches('/');
    if home.starts_with('/') && same(home, &spelled) {
        delete_home()
    } else {
        None
    }
}

fn disk_device(word: &str) -> bool {
    let path = regex!(r"/{2,}").replace_all(word, "/");
    regex!(r"^/dev/(?:r?disk[0-9]+(?:s[0-9]+)*|disk/.+|sd[a-z]{1,3}[0-9]*|hd[a-z][0-9]*|x?vd[a-z]{1,2}[0-9]*|nvme[0-9]+(?:n[0-9]+)?(?:p[0-9]+)?|mmcblk[0-9]+(?:p[0-9]+)?|md[0-9]+(?:p[0-9]+)?|md/[^/]+|dm-[0-9]+|mapper/[^/]+)$")
        .is_match(&path)
        && !regex!(r"^/dev/mapper/loop[0-9]").is_match(&path)
}

/// mkfs on any device but a scratch one erases it.
fn formats_device(word: &str) -> bool {
    let path = regex!(r"/{2,}").replace_all(word, "/");
    path.starts_with("/dev/")
        && path.len() > 5
        && !path.contains([HOME, DYNAMIC])
        && !regex!(r"^/dev/(?:mapper/)?(?:loop|ram|nbd|zram)[0-9]").is_match(&path)
}

/// PowerShell also takes an en dash, em dash or horizontal bar where a parameter's dash goes.
fn parameter_name(arg: &str) -> String {
    let lower = arg.to_lowercase();
    match lower.strip_prefix(['\u{2013}', '\u{2014}', '\u{2015}']) {
        Some(rest) => format!("-{rest}"),
        None => lower,
    }
}

fn run(line: Option<&str>, pass: &mut Pass, mode: Mode, depth: usize) -> Option<Block> {
    let line = line.filter(|line| !line.is_empty())?;
    if depth >= MAX_DEPTH {
        pass.synced = false;
        return None;
    }
    scan(line, pass, mode, depth + 1)
}

fn judge(command: &Command, pass: &mut Pass, mode: Mode, depth: usize) -> Option<Block> {
    let overwrite = || block("overwrite-disk", "overwriting a disk device");
    if mode == Mode::Posix && command.writes.iter().any(|word| disk_device(word)) {
        return overwrite();
    }
    let mut words = command.words.clone();
    let index = command_index(&mut words, &mut pass.synced)?;
    let program = program_name(&words[index]);
    let args = &words[index + 1..];

    if matches!(
        program.as_str(),
        "sh" | "bash" | "zsh" | "dash" | "ksh" | "ash" | "fish"
    ) {
        return run(inline_script(args), pass, Mode::Posix, depth);
    }
    // PowerShell 7 off Windows: its script is read both ways.
    if mode == Mode::Posix && (program == "pwsh" || program == "powershell") {
        let flag = args
            .iter()
            .position(|arg| arg.len() > 1 && "-command".starts_with(&arg.to_lowercase()));
        let inner = flag.map_or_else(String::new, |flag| args[flag + 1..].join(" "));
        return run(Some(&inner), pass, Mode::Posix, depth)
            .or_else(|| run(Some(&inner), pass, Mode::PowerShell, depth));
    }

    if mode == Mode::PowerShell {
        if !matches!(
            program.as_str(),
            "remove-item" | "ri" | "rd" | "del" | "erase"
        ) {
            return None;
        }
        let is_switch = |arg: &str| is_option(&parameter_name(arg));
        if !args
            .iter()
            .any(|arg| is_switch(arg) && "-recurse".starts_with(&parameter_name(arg)))
        {
            return None;
        }
        return args
            .iter()
            .filter(|arg| !is_switch(arg))
            .find_map(|target| posix_target(&target.replace('\\', "/"), &pass.host));
    }

    let format = || block("format-disk", "formatting a disk");
    match program.as_str() {
        "eval" => {
            let rest = if args.first().is_some_and(|arg| arg == "--") {
                &args[1..]
            } else {
                args
            };
            run(Some(&rest.join(" ")), pass, Mode::Posix, depth)
        }
        "rm" => rm_targets(args)?
            .into_iter()
            .find_map(|target| posix_target(target, &pass.host)),
        "dd" => {
            if args
                .iter()
                .any(|arg| arg.strip_prefix("of=").is_some_and(disk_device))
            {
                overwrite()
            } else {
                None
            }
        }
        "diskutil" => {
            let operands: Vec<_> = args.iter().filter(|arg| !arg.starts_with('-')).collect();
            let apfs = operands
                .first()
                .is_some_and(|arg| arg.to_lowercase() == "apfs");
            let verb = operands
                .get(usize::from(apfs))
                .map_or_else(String::new, |arg| arg.to_lowercase());
            // A disk from `$(hdiutil attach …)` is a fresh RAM disk.
            if ["erasedisk", "erasevolume", "reformat"].contains(&verb.as_str())
                && args.last().is_some_and(|arg| !arg.contains(DYNAMIC))
            {
                format()
            } else {
                None
            }
        }
        name if name == "mkfs" || name.starts_with("mkfs.") => {
            if args.iter().any(|arg| formats_device(arg)) {
                format()
            } else {
                None
            }
        }
        _ => None,
    }
}

fn scan(source: &str, pass: &mut Pass, mode: Mode, depth: usize) -> Option<Block> {
    let (commands, bare, synced) = lex(source, mode != Mode::Posix);
    if !synced {
        pass.synced = false;
    }
    if mode == Mode::Posix && fork_bomb(&bare) {
        return block("fork-bomb", "a fork bomb");
    }
    commands
        .iter()
        .find_map(|command| judge(command, pass, mode, depth))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    /// Readings recorded from pinned Node's `floorReading`.
    #[test]
    fn readings_match_the_recorded_pinned_node_corpus() {
        let corpus: Value = serde_json::from_str(include_str!("floor_corpus.json")).unwrap();
        let home = corpus["home"].as_str().unwrap();
        let cases = corpus["cases"].as_array().unwrap();
        assert!(cases.len() > 500);
        let mut wrong = Vec::new();
        for case in cases {
            let command = case[0].as_str().unwrap();
            for (column, mac) in [(1, true), (2, false)] {
                let expected = case[column].as_str().unwrap();
                let got = match read(
                    command,
                    &Host {
                        mac,
                        home: Some(home),
                    },
                ) {
                    Reading::Clear => "clear".to_owned(),
                    Reading::Unreadable => "unreadable".to_owned(),
                    Reading::Blocked(block) => format!("{}|{}", block.rule, block.label),
                };
                if got != expected {
                    wrong.push(format!("mac={mac} {command:?}: {got} != {expected}"));
                }
            }
        }
        assert!(
            wrong.is_empty(),
            "{}: {:#?}",
            wrong.len(),
            &wrong[..wrong.len().min(20)]
        );
    }
}
