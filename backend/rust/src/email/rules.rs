//! What pinned Node's email routes accept and answer without reaching a mail server: the request schemas of
//! server/routes/email.ts, the address and host rules, ports and ways of starting TLS, the account view, the one-sentence
//! reasons, and the places a mailbox's servers are guessed at from its address alone (server/email/discover.ts, the part
//! that needs no DNS or web lookup).
use super::store::{Account, Server, js_len, port_of};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::sync::OnceLock;

/// JS `\s` in a `u` regex: WhiteSpace and LineTerminator, which is not Unicode White_Space (U+FEFF in, U+0085 out).
const JS_SPACE: &str = r"\t\n\x0B\x0C\r \u{A0}\u{1680}\u{2000}-\u{200A}\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}\u{FEFF}";

fn address_rule() -> &'static Regex {
    static RULE: OnceLock<Regex> = OnceLock::new();
    RULE.get_or_init(|| {
        Regex::new(&format!(
            r#"(?i)^[^{JS_SPACE}@<>()",;:]{{1,200}}@[a-z0-9-]+(?:\.[a-z0-9-]+)+$"#
        ))
        .expect("address rule")
    })
}

fn host_rule() -> &'static Regex {
    static RULE: OnceLock<Regex> = OnceLock::new();
    RULE.get_or_init(|| Regex::new(r"(?i)^[a-z0-9.-]{1,253}$").expect("host rule"))
}

fn valid_host() -> &'static Regex {
    static RULE: OnceLock<Regex> = OnceLock::new();
    RULE.get_or_init(|| {
        Regex::new(
            r"^[a-z0-9](?:[a-z0-9-]{0,62}[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]{0,62}[a-z0-9])?)+$",
        )
        .expect("host")
    })
}

/// discover.ts `validHost`: a lowercase DNS name of two labels or more, 253 characters at most.
pub fn discover_host(host: &str) -> bool {
    host.len() <= 253 && valid_host().is_match(host)
}

pub fn address_ok(address: &str) -> bool {
    address_rule().is_match(address)
}

pub fn host_ok(host: &str) -> bool {
    host_rule().is_match(host)
}

pub fn js_trim(text: &str) -> &str {
    crate::js_data::trim(text)
}

/// `"tls"` starts TLS on the first byte; `"starttls"` upgrades.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Security {
    Tls,
    Starttls,
}

#[derive(Clone, Default, PartialEq, Debug)]
pub struct Outgoing {
    pub smtp_host: Option<String>,
    pub smtp_port: Option<u16>,
    pub smtp_security: Option<Security>,
    pub smtp_username: Option<String>,
    pub smtp_password: Option<String>,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Connect {
    pub address: String,
    pub password: String,
    pub imap_host: Option<String>,
    pub imap_port: Option<u16>,
    pub username: Option<String>,
    pub outgoing: Outgoing,
}

const OUTGOING_KEYS: [&str; 5] = [
    "smtpHost",
    "smtpPort",
    "smtpSecurity",
    "smtpUsername",
    "smtpPassword",
];
const CONNECT_KEYS: [&str; 5] = ["address", "password", "imapHost", "imapPort", "username"];

/// zod `z.string().trim().max(max)` when present: the trimmed text.
fn trimmed(map: &Map<String, Value>, key: &str, max: usize) -> Result<Option<String>, ()> {
    match map.get(key) {
        None => Ok(None),
        Some(Value::String(text)) => {
            let text = js_trim(text);
            if js_len(text) > max {
                Err(())
            } else {
                Ok(Some(text.to_owned()))
            }
        }
        Some(_) => Err(()),
    }
}

fn port(map: &Map<String, Value>, key: &str) -> Result<Option<u16>, ()> {
    match map.get(key) {
        None => Ok(None),
        Some(value) => port_of(value).map(Some).ok_or(()),
    }
}

fn outgoing_of(map: &Map<String, Value>) -> Result<Outgoing, ()> {
    let smtp_security = match map.get("smtpSecurity") {
        None => None,
        Some(Value::String(word)) if word == "tls" => Some(Security::Tls),
        Some(Value::String(word)) if word == "starttls" => Some(Security::Starttls),
        Some(_) => return Err(()),
    };
    let smtp_password = match map.get("smtpPassword") {
        None => None,
        Some(Value::String(text)) if js_len(text) <= 4_096 => Some(text.clone()),
        Some(_) => return Err(()),
    };
    Ok(Outgoing {
        smtp_host: trimmed(map, "smtpHost", 253)?,
        smtp_port: port(map, "smtpPort")?,
        smtp_security,
        smtp_username: trimmed(map, "smtpUsername", 320)?,
        smtp_password,
    })
}

/// The `outgoing` schema, strict: any other key refuses the body.
pub fn parse_outgoing(body: &Value) -> Option<Outgoing> {
    let map = body.as_object()?;
    if map.keys().any(|key| !OUTGOING_KEYS.contains(&key.as_str())) {
        return None;
    }
    outgoing_of(map).ok()
}

/// The connect `body` schema, strict.
pub fn parse_connect(body: &Value) -> Option<Connect> {
    let map = body.as_object()?;
    if map
        .keys()
        .any(|key| !OUTGOING_KEYS.contains(&key.as_str()) && !CONNECT_KEYS.contains(&key.as_str()))
    {
        return None;
    }
    let address = trimmed(map, "address", 320).ok()??;
    if js_len(&address) < 3 {
        return None;
    }
    let password = match map.get("password")? {
        Value::String(text) if (1..=4_096).contains(&js_len(text)) => text.clone(),
        _ => return None,
    };
    Some(Connect {
        address,
        password,
        imap_host: trimmed(map, "imapHost", 253).ok()?,
        imap_port: port(map, "imapPort").ok()?,
        username: trimmed(map, "username", 320).ok()?,
        outgoing: outgoing_of(map).ok()?,
    })
}

/// A typed host, trimmed, when it is not empty.
pub fn given(host: &Option<String>) -> Option<&str> {
    host.as_deref().map(js_trim).filter(|host| !host.is_empty())
}

/// `onPort`: the first port of each pair starts in TLS, the second upgrades; any other port is tried both ways, TLS first.
pub fn on_port(host: &str, port: Option<u16>, (tls, upgraded): (u16, u16)) -> Vec<Server> {
    let at = |port, secure| Server {
        host: host.to_owned(),
        port,
        secure,
    };
    match port {
        Some(port) if port == tls => vec![at(port, true)],
        Some(port) if port == upgraded => vec![at(port, false)],
        Some(port) => vec![at(port, true), at(port, false)],
        None => vec![at(tls, true), at(upgraded, false)],
    }
}

/// `typedOutgoing`.
pub fn typed_outgoing(fields: &Outgoing) -> Option<Vec<Server>> {
    let host = given(&fields.smtp_host)?.to_lowercase();
    if let Some(security) = fields.smtp_security {
        let secure = security == Security::Tls;
        let port = fields.smtp_port.unwrap_or(if secure { 465 } else { 587 });
        return Some(vec![Server { host, port, secure }]);
    }
    Some(on_port(&host, fields.smtp_port, (465, 587)))
}

pub fn outgoing_host_problem(fields: &Outgoing) -> Option<&'static str> {
    given(&fields.smtp_host)
        .filter(|host| !host_ok(host))
        .map(|_| "A mail server is a name like mail.example.com.")
}

fn security(server: &Server) -> &'static str {
    if server.secure { "tls" } else { "starttls" }
}

/// `sendingProblem`.
pub fn sending_problem(account: &Account) -> Option<String> {
    account.sending_problem.clone().or_else(|| {
        account
            .smtp
            .is_none()
            .then(|| "No outgoing server is set for sending.".to_owned())
    })
}

/// `new Date(ms).toISOString()`.
pub fn iso_millis(ms: f64) -> String {
    let whole = ms.trunc() as i64;
    match jiff::Timestamp::from_millisecond(whole) {
        Ok(at) => {
            let zoned = at.to_zoned_datetime(jiff::tz::TimeZone::UTC);
            format!(
                "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
                zoned.year(),
                zoned.month(),
                zoned.day(),
                zoned.hour(),
                zoned.minute(),
                zoned.second(),
                zoned.millisecond()
            )
        }
        Err(_) => String::new(),
    }
}

/// `view`: what the app shows of a mailbox. Never a password.
pub fn view(account: &Account) -> Value {
    let mut map = Map::new();
    map.insert("address".into(), account.address.clone().into());
    map.insert("imapHost".into(), account.imap.host.clone().into());
    if let Some(smtp) = &account.smtp {
        map.insert("smtpHost".into(), smtp.host.clone().into());
        map.insert("smtpPort".into(), smtp.port.into());
        map.insert("smtpSecurity".into(), security(smtp).into());
    }
    if let (None, Some(tried)) = (&account.smtp, &account.smtp_tried) {
        map.insert(
            "smtpTried".into(),
            json!({ "smtpHost": tried.host, "smtpPort": tried.port, "smtpSecurity": security(tried) }),
        );
    }
    if let Some(name) = &account.smtp_username {
        map.insert("smtpUsername".into(), name.clone().into());
    }
    map.insert(
        "connectedAt".into(),
        iso_millis(account.connected_at).into(),
    );
    if let Some(problem) = &account.problem {
        map.insert("problem".into(), problem.clone().into());
    }
    if let Some(problem) = sending_problem(account) {
        map.insert("sendingProblem".into(), problem.into());
    }
    Value::Object(map)
}

/// `status` where mailboxes may be connected (a desktop; a Team Cloud refuses them in Node).
pub fn status(accounts: &[Account]) -> Value {
    json!({
        "state": if accounts.is_empty() { "signed-out" } else { "connected" },
        "accounts": accounts.iter().map(view).collect::<Vec<_>>(),
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fault {
    Missing,
    NoAnswer,
    WrongSecurity,
    Certificate,
    NoTls,
    NoSignIn,
    Password,
    Refused,
    Rejected,
    Server,
}

impl Fault {
    /// `LASTING_SENDING_FAULTS`: faults that stay until the person changes something.
    pub fn lasting(self) -> bool {
        matches!(
            self,
            Fault::Missing
                | Fault::WrongSecurity
                | Fault::Certificate
                | Fault::NoTls
                | Fault::NoSignIn
                | Fault::Password
                | Fault::Refused
        )
    }

    fn telling(self) -> usize {
        [
            Fault::Password,
            Fault::Refused,
            Fault::NoSignIn,
            Fault::NoTls,
            Fault::WrongSecurity,
            Fault::Server,
            Fault::Rejected,
            Fault::Certificate,
            Fault::NoAnswer,
            Fault::Missing,
        ]
        .iter()
        .position(|fault| *fault == self)
        .unwrap_or(usize::MAX)
    }
}

/// `sendingSentence`: one plain sentence that names the server, never the server's own words.
pub fn sending_sentence(fault: Fault, server: &Server, code: Option<u16>) -> String {
    let at = format!("{}:{}", server.host, server.port);
    let coded = code.map(|code| format!(" ({code})")).unwrap_or_default();
    match fault {
        Fault::Missing => format!("There is no mail server called {}.", server.host),
        Fault::NoAnswer => format!("{} didn't answer on port {}.", server.host, server.port),
        Fault::WrongSecurity if server.secure => {
            format!(
                "{at} starts without TLS and upgrades with STARTTLS; choose STARTTLS for it, not SSL/TLS."
            )
        }
        Fault::WrongSecurity => {
            format!(
                "{at} expects SSL/TLS from the first byte; choose SSL/TLS for it, not STARTTLS."
            )
        }
        Fault::Certificate => format!(
            "The certificate of {} isn't valid for that name, so the password wasn't sent there.",
            server.host
        ),
        Fault::NoTls => {
            format!("{at} doesn't offer a secure connection, so the password wasn't sent there.")
        }
        Fault::NoSignIn => format!("{at} doesn't offer a sign-in for sending."),
        Fault::Password => format!("The outgoing server {at} refused the password."),
        Fault::Refused => "My Cloud can only reach mail servers on the public internet.".into(),
        Fault::Rejected => {
            format!("The outgoing server {at} refused this message's sender or recipients{coded}.")
        }
        Fault::Server => format!("The outgoing server {at} said no{coded}."),
    }
}

/// An outgoing server's no, with the server it came from.
#[derive(Clone, PartialEq, Debug)]
pub struct SendingError {
    pub fault: Fault,
    pub server: Server,
    pub message: String,
}

impl SendingError {
    pub fn new(fault: Fault, server: &Server, code: Option<u16>) -> Self {
        Self {
            fault,
            server: server.clone(),
            message: sending_sentence(fault, server, code),
        }
    }
}

/// `sendingSummary`: why no outgoing server would do, and the server it is about.
pub fn sending_summary(misses: &[SendingError]) -> (String, Option<Server>) {
    let told = misses
        .iter()
        .filter(|miss| !matches!(miss.fault, Fault::NoAnswer | Fault::Missing))
        .min_by_key(|miss| miss.fault.telling());
    if let Some(told) = told {
        return (told.message.clone(), Some(told.server.clone()));
    }
    let silent: Vec<&SendingError> = misses
        .iter()
        .filter(|miss| miss.fault == Fault::NoAnswer)
        .collect();
    if silent.is_empty() {
        return (
            "No outgoing mail server was found for this address.".into(),
            None,
        );
    }
    let mut hosts: Vec<&str> = Vec::new();
    for miss in &silent {
        if !hosts.contains(&miss.server.host.as_str()) {
            hosts.push(&miss.server.host);
        }
    }
    let mut ports: Vec<u16> = silent.iter().map(|miss| miss.server.port).collect();
    ports.sort_unstable();
    ports.dedup();
    let on = match ports.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!(
            "{} or {last}",
            rest.iter()
                .map(u16::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        _ => ports[0].to_string(),
    };
    let problem = if hosts.len() == 1 {
        format!("{} didn't answer on {on}.", hosts[0])
    } else {
        format!(
            "No outgoing mail server answered: {}{} on {on}.",
            hosts[..hosts.len().min(3)].join(", "),
            if hosts.len() > 3 { " and more" } else { "" }
        )
    };
    (problem, Some(silent[0].server.clone()))
}

/// A provider whose own sign-in fits better than a mailbox password.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Hint {
    pub provider: &'static str,
    pub app: Option<&'static str>,
    pub app_password_url: Option<&'static str>,
}

impl Hint {
    pub fn value(&self) -> Value {
        let mut map = Map::new();
        map.insert("provider".into(), self.provider.into());
        if let Some(app) = self.app {
            map.insert("app".into(), app.into());
        }
        if let Some(url) = self.app_password_url {
            map.insert("appPasswordUrl".into(), url.into());
        }
        Value::Object(map)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Rule {
    AppPassword,
    NoPassword,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Provider {
    pub rule: Rule,
    pub hint: Hint,
}

/// `sendingHint`.
pub fn sending_hint(hint: Option<&Hint>) -> String {
    match hint {
        Some(hint) if hint.app == Some("outlook") => " Microsoft is turning off password sign-in for sending (off by default from December 2026): connect Outlook in Connected apps instead.".into(),
        Some(hint) if hint.app == Some("gmail") => " Google needs an app password for this, made with 2-step verification on, or connect Gmail in Connected apps instead.".into(),
        Some(hint) => format!(" {} needs an app password for this, made in the account's security settings.", hint.provider),
        None => String::new(),
    }
}

/// `passwordHelp`.
pub fn password_help(provider: Option<&Provider>) -> String {
    match provider {
        Some(p) if p.hint.app == Some("outlook") => "Microsoft doesn't let mail programs in with a password: sign in with Microsoft instead.".into(),
        Some(p) if p.hint.app == Some("gmail") => "Google needs an app password here (with 2-step verification on), or sign in with Google instead.".into(),
        Some(p) => format!("{} needs an app password here, made in your account's security settings, not your normal password.", p.hint.provider),
        None => "The mail server did not accept this address and password. Check them and try again.".into(),
    }
}

/// Where to look for a mailbox's servers, likeliest first, each place once.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Candidates {
    pub imap: Vec<Server>,
    pub smtp: Vec<Server>,
    pub username: Option<Username>,
    pub provider: Option<Provider>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Username {
    Address,
    Localpart,
}

impl Candidates {
    /// Each place once, first seen first; a found list's choice of sign-in name is kept when none was chosen.
    pub fn merge(&mut self, found: Candidates) {
        self.add(found.imap, found.smtp);
        if self.username.is_none() {
            self.username = found.username;
        }
    }

    fn add(&mut self, imap: Vec<Server>, smtp: Vec<Server>) {
        let fresh = |list: &mut Vec<Server>, more: Vec<Server>| {
            for server in more {
                if !list
                    .iter()
                    .any(|seen| seen.host == server.host && seen.port == server.port)
                {
                    list.push(server);
                }
            }
        };
        fresh(&mut self.imap, imap);
        fresh(&mut self.smtp, smtp);
    }
}

pub fn imap_on(host: &str) -> Vec<Server> {
    vec![
        Server {
            host: host.into(),
            port: 993,
            secure: true,
        },
        Server {
            host: host.into(),
            port: 143,
            secure: false,
        },
    ]
}

pub fn smtp_on(host: &str, tls_first: bool) -> Vec<Server> {
    let mut both = vec![
        Server {
            host: host.into(),
            port: 587,
            secure: false,
        },
        Server {
            host: host.into(),
            port: 465,
            secure: true,
        },
    ];
    if tls_first {
        both.reverse();
    }
    both
}

/// `smtpBeside`: where the outgoing server usually is, beside an incoming one that took the password.
pub fn smtp_beside(incoming: &str) -> Vec<Server> {
    static RULE: OnceLock<Regex> = OnceLock::new();
    let rule = RULE.get_or_init(|| {
        Regex::new(r"^(?:imap|imaps|pop|pop3|mail|secureimap)\d*\.(.+)$").expect("beside")
    });
    let host = incoming.to_lowercase();
    let mut names: Vec<String> = Vec::new();
    if let Some(rest) = rule
        .captures(&host)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str())
        && rest.contains('.')
    {
        names.push(format!("smtp.{rest}"));
        names.push(format!("mail.{rest}"));
    }
    names.push(host);
    let mut seen: Vec<String> = Vec::new();
    for name in names {
        if !seen.contains(&name) {
            seen.push(name);
        }
    }
    seen.into_iter()
        .filter(|name| discover_host(name))
        .flat_map(|name| smtp_on(&name, false))
        .collect()
}

struct Known {
    domain: Option<&'static str>,
    imap: &'static str,
    smtp: &'static str,
    smtps: bool,
    provider: Option<(Rule, Hint)>,
}

fn known() -> &'static [(Option<Regex>, Known)] {
    static KNOWN: OnceLock<Vec<(Option<Regex>, Known)>> = OnceLock::new();
    KNOWN.get_or_init(|| {
        let hint = |provider, app, url| Hint {
            provider,
            app,
            app_password_url: url,
        };
        let rows = vec![
            Known {
                domain: Some(r"^(?:gmail|googlemail)\.com$"),
                imap: "imap.gmail.com",
                smtp: "smtp.gmail.com",
                smtps: false,
                provider: Some((
                    Rule::AppPassword,
                    hint(
                        "Google",
                        Some("gmail"),
                        Some("https://myaccount.google.com/apppasswords"),
                    ),
                )),
            },
            Known {
                domain: Some(r"^(?:outlook|hotmail|live|msn)\.[a-z.]+$"),
                imap: "outlook.office365.com",
                smtp: "smtp.office365.com",
                smtps: false,
                provider: Some((Rule::NoPassword, hint("Microsoft", Some("outlook"), None))),
            },
            Known {
                domain: Some(r"^(?:icloud|me|mac)\.com$"),
                imap: "imap.mail.me.com",
                smtp: "smtp.mail.me.com",
                smtps: false,
                provider: Some((
                    Rule::AppPassword,
                    hint(
                        "Apple",
                        None,
                        Some("https://account.apple.com/account/manage"),
                    ),
                )),
            },
            Known {
                domain: Some(r"^yahoo\.[a-z.]+$"),
                imap: "imap.mail.yahoo.com",
                smtp: "smtp.mail.yahoo.com",
                smtps: false,
                provider: Some((
                    Rule::AppPassword,
                    hint(
                        "Yahoo",
                        None,
                        Some("https://login.yahoo.com/account/security"),
                    ),
                )),
            },
            Known {
                domain: Some(r"^gmx\.[a-z.]+$"),
                imap: "imap.gmx.net",
                smtp: "mail.gmx.net",
                smtps: false,
                provider: None,
            },
            Known {
                domain: Some(r"^web\.de$"),
                imap: "imap.web.de",
                smtp: "smtp.web.de",
                smtps: false,
                provider: None,
            },
            Known {
                domain: Some(r"^t-online\.de$"),
                imap: "secureimap.t-online.de",
                smtp: "securesmtp.t-online.de",
                smtps: false,
                provider: None,
            },
        ];
        rows.into_iter()
            .map(|row| {
                (
                    row.domain
                        .map(|rule| Regex::new(rule).expect("known domain")),
                    row,
                )
            })
            .collect()
    })
}

/// The domain of an address, as `discoverMailServers` takes it.
pub fn domain_of(address: &str) -> String {
    js_trim(&address[address.rfind('@').map_or(0, |at| at + 1)..]).to_lowercase()
}

/// The well-known providers that own this domain, with the provider's sign-in rule.
pub fn known_candidates(domain: &str) -> Candidates {
    let mut out = Candidates::default();
    let matched: Vec<&Known> = known()
        .iter()
        .filter(|(rule, _)| rule.as_ref().is_some_and(|rule| rule.is_match(domain)))
        .map(|(_, row)| row)
        .collect();
    for row in &matched {
        out.add(imap_on(row.imap), smtp_on(row.smtp, row.smtps));
    }
    out.provider = matched.iter().find_map(|row| {
        row.provider
            .clone()
            .map(|(rule, hint)| Provider { rule, hint })
    });
    out
}

/// The usual names, last: `imap.<domain>` and `mail.<domain>` for reading, `smtp.<domain>` and `mail.<domain>` for sending.
pub fn guessed_candidates(domain: &str) -> Candidates {
    let mut out = Candidates::default();
    out.add(
        [format!("imap.{domain}"), format!("mail.{domain}")]
            .iter()
            .flat_map(|host| imap_on(host))
            .collect(),
        [format!("smtp.{domain}"), format!("mail.{domain}")]
            .iter()
            .flat_map(|host| smtp_on(host, false))
            .collect(),
    );
    out
}

/// What `discoverMailServers` finds without a lookup of any kind: the well-known providers by the address's own domain,
/// then the usual names.
pub fn local_candidates(address: &str) -> Candidates {
    let domain = domain_of(address);
    if !discover_host(&domain) {
        return Candidates::default();
    }
    let mut out = known_candidates(&domain);
    out.merge(guessed_candidates(&domain));
    out
}

/// `parseAutoconfig`: the servers in a Mozilla autoconfig file, TLS only, with `%EMAILDOMAIN%` filled in.
pub fn parse_autoconfig(xml: &str, domain: &str) -> Candidates {
    static BLOCK: OnceLock<Regex> = OnceLock::new();
    let block = BLOCK.get_or_init(|| {
        Regex::new(r#"(?is)<(incomingServer|outgoingServer)\s+type="(\w+)"\s*>(.*?)</(incomingServer|outgoingServer)>"#)
            .expect("autoconfig block")
    });
    let tag = |text: &str, name: &str| -> String {
        let rule =
            Regex::new(&format!(r"(?i)<{name}>\s*([^<]*?)\s*</{name}>")).expect("autoconfig tag");
        rule.captures(text)
            .and_then(|c| c.get(1))
            .map_or(String::new(), |m| m.as_str().to_owned())
    };
    let mut out = Candidates::default();
    for found in block.captures_iter(xml) {
        let (kind, closing) = (&found[1], &found[4]);
        if kind != closing {
            continue;
        }
        let incoming = kind.eq_ignore_ascii_case("incomingServer");
        let wanted = if incoming {
            found[2].eq_ignore_ascii_case("imap")
        } else {
            found[2].eq_ignore_ascii_case("smtp")
        };
        if !wanted {
            continue;
        }
        let body = &found[3];
        let host = tag(body, "hostname")
            .replace("%EMAILDOMAIN%", domain)
            .to_lowercase();
        let port = tag(body, "port")
            .parse::<u16>()
            .ok()
            .filter(|port| *port >= 1);
        let socket = tag(body, "socketType").to_uppercase();
        let (Some(port), true, true) = (
            port,
            discover_host(&host),
            socket == "SSL" || socket == "STARTTLS",
        ) else {
            continue;
        };
        let server = Server {
            host,
            port,
            secure: socket == "SSL",
        };
        if incoming {
            out.imap.push(server)
        } else {
            out.smtp.push(server)
        }
        let user = tag(body, "username");
        if out.username.is_none() && user == "%EMAILADDRESS%" {
            out.username = Some(Username::Address);
        }
        if out.username.is_none() && user == "%EMAILLOCALPART%" {
            out.username = Some(Username::Localpart);
        }
    }
    out
}

/// `decodeURIComponent`, or none where it throws.
pub fn decode_uri_component(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes.get(i + 1..i + 3)?;
            let text = std::str::from_utf8(hex).ok()?;
            out.push(u8::from_str_radix(text, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::email::store::tests::account;

    #[test]
    fn the_connect_schema_is_strict_trims_and_counts_like_zod() {
        let ok = parse_connect(
            &json!({ "address": "  ann@shop.example ", "password": " p ", "imapPort": 993.0 }),
        )
        .unwrap();
        assert_eq!(
            (ok.address.as_str(), ok.password.as_str(), ok.imap_port),
            ("ann@shop.example", " p ", Some(993))
        );
        for bad in [
            json!({ "address": "ann@shop.example" }),
            json!({ "address": "a ", "password": "p" }),
            json!({ "address": "ann@shop.example", "password": "" }),
            json!({ "address": "ann@shop.example", "password": "p", "other": 1 }),
            json!({ "address": "ann@shop.example", "password": "p", "imapPort": 0 }),
            json!({ "address": "ann@shop.example", "password": "p", "imapPort": 1.5 }),
            json!({ "address": "ann@shop.example", "password": "p", "smtpSecurity": "ssl" }),
            json!({ "address": "ann@shop.example", "password": "p", "imapHost": null }),
            json!([]),
        ] {
            assert!(parse_connect(&bad).is_none(), "{bad}");
        }
        assert!(parse_outgoing(&json!({})).is_some());
        assert!(parse_outgoing(&json!({ "password": "x" })).is_none());
        assert!(parse_outgoing(&json!({ "smtpHost": "h".repeat(254) })).is_none());
        assert!(parse_outgoing(&json!({ "smtpHost": format!(" {} ", "h".repeat(253)) })).is_some());
    }

    #[test]
    fn addresses_and_hosts_follow_the_node_patterns() {
        assert!(address_ok("ann@shop.example"));
        assert!(address_ok("ANN@SHOP.EXAMPLE"));
        assert!(!address_ok("ann@shop"));
        assert!(!address_ok("a n@shop.example"));
        assert!(!address_ok("a\u{feff}n@shop.example"));
        assert!(address_ok("a\u{85}n@shop.example"));
        assert!(
            host_ok("127.0.0.1") && host_ok("Mail.Example.com") && !host_ok("mail_example.com")
        );
    }

    #[test]
    fn typed_ports_mean_one_way_or_both() {
        let both = on_port("h", Some(2525), (465, 587));
        assert_eq!(
            both.iter().map(|s| (s.port, s.secure)).collect::<Vec<_>>(),
            [(2525, true), (2525, false)]
        );
        let typed = typed_outgoing(&Outgoing {
            smtp_host: Some(" SMTP.X.example ".into()),
            smtp_security: Some(Security::Starttls),
            ..Outgoing::default()
        })
        .unwrap();
        assert_eq!(
            typed,
            [Server {
                host: "smtp.x.example".into(),
                port: 587,
                secure: false
            }]
        );
        assert!(
            typed_outgoing(&Outgoing {
                smtp_host: Some("  ".into()),
                ..Outgoing::default()
            })
            .is_none()
        );
    }

    #[test]
    fn the_view_never_carries_a_password_and_names_what_does_not_send() {
        let mut one = account("ann@shop.example");
        one.smtp = None;
        one.smtp_password = Some("fake-smtp".into());
        one.smtp_tried = Some(Server {
            host: "smtp.shop.example".into(),
            port: 465,
            secure: true,
        });
        let shown = view(&one);
        assert_eq!(shown["connectedAt"], "2023-11-14T22:13:20.000Z");
        assert_eq!(
            shown["sendingProblem"],
            "No outgoing server is set for sending."
        );
        assert_eq!(shown["smtpTried"]["smtpSecurity"], "tls");
        assert!(!shown.to_string().contains("fake-"));
    }

    #[test]
    fn a_summary_says_what_answered_first_then_who_was_silent() {
        let s = |host: &str, port| Server {
            host: host.into(),
            port,
            secure: false,
        };
        let silent = [
            SendingError::new(Fault::NoAnswer, &s("a.example", 587), None),
            SendingError::new(Fault::NoAnswer, &s("a.example", 465), None),
        ];
        assert_eq!(
            sending_summary(&silent).0,
            "a.example didn't answer on 465 or 587."
        );
        let told = [
            silent[0].clone(),
            SendingError::new(Fault::Server, &s("b.example", 587), Some(554)),
            SendingError::new(Fault::NoTls, &s("c.example", 587), None),
        ];
        assert_eq!(
            sending_summary(&told).0,
            "c.example:587 doesn't offer a secure connection, so the password wasn't sent there."
        );
        assert_eq!(
            sending_summary(&[]).0,
            "No outgoing mail server was found for this address."
        );
    }

    #[test]
    fn guesses_and_providers_come_from_the_domain() {
        let found = local_candidates("ann@outlook.com");
        assert_eq!(found.provider.unwrap().rule, Rule::NoPassword);
        assert_eq!(found.imap[0].host, "outlook.office365.com");
        let plain = local_candidates("ann@shop.example");
        assert_eq!(
            plain
                .imap
                .iter()
                .map(|s| s.host.as_str())
                .collect::<Vec<_>>(),
            [
                "imap.shop.example",
                "imap.shop.example",
                "mail.shop.example",
                "mail.shop.example"
            ]
        );
        assert_eq!(
            smtp_beside("imap.shop.example")
                .iter()
                .map(|s| s.host.as_str())
                .collect::<Vec<_>>()[..2],
            ["smtp.shop.example", "smtp.shop.example"]
        );
    }

    #[test]
    fn an_autoconfig_file_gives_tls_servers_only() {
        let xml = r#"<clientConfig><incomingServer type="imap"><hostname>imap.%EMAILDOMAIN%</hostname><port>993</port><socketType>SSL</socketType><username>%EMAILADDRESS%</username></incomingServer><incomingServer type="pop3"><hostname>pop.x.example</hostname><port>995</port><socketType>SSL</socketType></incomingServer><outgoingServer type="smtp"><hostname>smtp.x.example</hostname><port>25</port><socketType>plain</socketType></outgoingServer></clientConfig>"#;
        let found = parse_autoconfig(xml, "x.example");
        assert_eq!(
            found.imap,
            [Server {
                host: "imap.x.example".into(),
                port: 993,
                secure: true
            }]
        );
        assert!(found.smtp.is_empty());
        assert_eq!(found.username, Some(Username::Address));
    }

    #[test]
    fn decoding_a_path_part_throws_where_node_does() {
        assert_eq!(
            decode_uri_component("ann%40shop.example").as_deref(),
            Some("ann@shop.example")
        );
        assert!(decode_uri_component("%E0%A4%A").is_none());
        assert!(decode_uri_component("%FF").is_none());
    }
}
