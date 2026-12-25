//! The mail itself, as pinned Node server/email/client.ts speaks it through ImapFlow 2.10 and Nodemailer 10.3: an IMAP
//! sign-in that reads the newest message's header back, an SMTP check that a server offers TLS and a sign-in (and takes
//! one), a message sent through SMTP and filed in the Sent folder. One connection per call, closed after it.
//!
//! Security invariant: a password goes only over TLS whose certificate is valid for the host (Mozilla roots,
//! `webpki-roots`, as Node bundles); on a port that upgrades, no STARTTLS means nothing more is sent. No server's own
//! words reach an answer: every failure is one of our sentences.
use super::rules::{Fault, SendingError};
use super::store::{Account, Server};
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{self, ClientConfig, RootCertStore, crypto};

const CONNECT: Duration = Duration::from_secs(10);
const GREETING: Duration = Duration::from_secs(10);
const COMMAND: Duration = Duration::from_secs(45);
const MAX_LINE: usize = 64 * 1024;
const MAX_RESPONSE: usize = 4 * 1024 * 1024;

pub type Fut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Code {
    Password,
    Network,
    Server,
    Refused,
    NotFound,
    TooBig,
    Sending,
}

/// `EmailError`: a reading failure, in our own words.
#[derive(Clone, PartialEq, Debug)]
pub struct EmailError {
    pub code: Code,
    pub message: String,
}

impl EmailError {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    fn network() -> Self {
        Self::new(
            Code::Network,
            "The mail server did not answer over a secure connection.",
        )
    }

    fn password() -> Self {
        Self::new(
            Code::Password,
            "The mail server did not accept this address and password.",
        )
    }

    fn said_no(code: Option<u16>) -> Self {
        let coded = code.map(|code| format!(" ({code})")).unwrap_or_default();
        Self::new(Code::Server, format!("The mail server said no{coded}."))
    }
}

/// A send that failed reading (filing) or sending.
#[derive(Clone, PartialEq, Debug)]
pub enum Failure {
    Email(EmailError),
    Sending(SendingError),
}

impl Failure {
    pub fn message(&self) -> &str {
        match self {
            Failure::Email(error) => &error.message,
            Failure::Sending(error) => &error.message,
        }
    }
}

#[derive(Clone)]
pub struct Login {
    pub username: String,
    pub password: String,
}

/// What a connection test proves: the inbox opens, and its newest message's header reads back as one.
#[derive(Clone, PartialEq, Debug)]
pub struct Inbox {
    pub messages: u64,
    pub newest: Option<(String, String)>,
}

pub struct Message {
    pub to: Vec<String>,
    pub subject: String,
    pub text: String,
}

#[derive(Debug, PartialEq)]
pub struct Sent {
    pub message_id: String,
    pub accepted: Vec<String>,
    pub rejected: Vec<String>,
    pub filed: bool,
}

/// The mail servers, behind a seam so the service can be tested without one.
pub trait Mail: Send + Sync {
    fn mailbox<'a>(
        &'a self,
        login: &'a Login,
        imap: &'a Server,
    ) -> Fut<'a, Result<Inbox, EmailError>>;
    fn sending<'a>(
        &'a self,
        login: Option<&'a Login>,
        server: &'a Server,
    ) -> Fut<'a, Result<(), SendingError>>;
    fn send<'a>(
        &'a self,
        account: &'a Account,
        message: &'a Message,
    ) -> Fut<'a, Result<Sent, Failure>>;
}

pub struct Live;

impl Mail for Live {
    fn mailbox<'a>(
        &'a self,
        login: &'a Login,
        imap: &'a Server,
    ) -> Fut<'a, Result<Inbox, EmailError>> {
        Box::pin(test_mailbox(login, imap))
    }

    fn sending<'a>(
        &'a self,
        login: Option<&'a Login>,
        server: &'a Server,
    ) -> Fut<'a, Result<(), SendingError>> {
        Box::pin(test_sending(login, server))
    }

    fn send<'a>(
        &'a self,
        account: &'a Account,
        message: &'a Message,
    ) -> Fut<'a, Result<Sent, Failure>> {
        Box::pin(send_message(account, message))
    }
}

fn ring() -> Arc<crypto::CryptoProvider> {
    // rustls 0.23.49 deprecates the ring provider's `default_provider` because it has no post-quantum key exchange; ring is
    // the provider this build carries, and aws-lc is not built.
    #[allow(deprecated)]
    Arc::new(crypto::ring::default_provider())
}

fn mozilla() -> Option<&'static TlsConnector> {
    static TLS: OnceLock<Option<TlsConnector>> = OnceLock::new();
    TLS.get_or_init(|| {
        let mut roots = RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let config = ClientConfig::builder_with_provider(ring())
            .with_safe_default_protocol_versions()
            .ok()?
            .with_root_certificates(roots)
            .with_no_client_auth();
        Some(TlsConnector::from(Arc::new(config)))
    })
    .as_ref()
}

enum Stream {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
    Gone,
}

/// Why a connection could not be made, before any protocol was spoken.
#[derive(Debug, PartialEq, Clone, Copy)]
enum Reach {
    Missing,
    Silent,
    Certificate,
    /// What came back was not TLS: the port speaks in the clear.
    NotTls,
    Other,
}

struct Conn {
    stream: Stream,
    buffer: Vec<u8>,
}

fn lookup_failed(error: &io::Error) -> bool {
    let text = error.to_string();
    text.contains("failed to lookup address") && !text.contains("emporary failure")
}

fn tls_reach(error: &io::Error) -> Reach {
    match error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<rustls::Error>())
    {
        Some(rustls::Error::InvalidCertificate(_)) => Reach::Certificate,
        Some(rustls::Error::InvalidMessage(_)) => Reach::NotTls,
        Some(_) => Reach::Other,
        None if error.kind() == io::ErrorKind::InvalidData => Reach::NotTls,
        None => Reach::Silent,
    }
}

async fn secure(stream: TcpStream, host: &str) -> Result<TlsStream<TcpStream>, Reach> {
    let tls = mozilla().ok_or(Reach::Other)?;
    let name = ServerName::try_from(host.to_owned()).map_err(|_| Reach::Missing)?;
    match timeout(CONNECT, tls.connect(name, stream)).await {
        Ok(Ok(secured)) => Ok(secured),
        Ok(Err(error)) => Err(tls_reach(&error)),
        Err(_) => Err(Reach::Silent),
    }
}

impl Conn {
    async fn open(server: &Server) -> Result<Self, Reach> {
        let stream = match timeout(
            CONNECT,
            TcpStream::connect((server.host.as_str(), server.port)),
        )
        .await
        {
            Ok(Ok(stream)) => stream,
            Ok(Err(error)) if lookup_failed(&error) => return Err(Reach::Missing),
            Ok(Err(_)) | Err(_) => return Err(Reach::Silent),
        };
        let stream = if server.secure {
            Stream::Tls(Box::new(secure(stream, &server.host).await?))
        } else {
            Stream::Plain(stream)
        };
        Ok(Self {
            stream,
            buffer: Vec::new(),
        })
    }

    fn is_secure(&self) -> bool {
        matches!(self.stream, Stream::Tls(_))
    }

    async fn upgrade(&mut self, host: &str) -> Result<(), Reach> {
        if !self.buffer.is_empty() {
            return Err(Reach::Other);
        }
        match std::mem::replace(&mut self.stream, Stream::Gone) {
            Stream::Plain(stream) => {
                self.stream = Stream::Tls(Box::new(secure(stream, host).await?));
                Ok(())
            }
            other => {
                self.stream = other;
                Err(Reach::Other)
            }
        }
    }

    async fn fill(&mut self) -> io::Result<()> {
        let mut chunk = [0u8; 8192];
        let read = match &mut self.stream {
            Stream::Plain(stream) => stream.read(&mut chunk).await?,
            Stream::Tls(stream) => stream.read(&mut chunk).await?,
            Stream::Gone => 0,
        };
        if read == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.buffer.extend_from_slice(&chunk[..read]);
        Ok(())
    }

    async fn line_within(&mut self, within: Duration) -> io::Result<Vec<u8>> {
        timeout(within, async {
            loop {
                if let Some(end) = self.buffer.windows(2).position(|pair| pair == b"\r\n") {
                    let rest = self.buffer.split_off(end + 2);
                    return Ok(std::mem::replace(&mut self.buffer, rest));
                }
                if self.buffer.len() > MAX_LINE {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                self.fill().await?;
            }
        })
        .await
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
    }

    async fn exact(&mut self, length: usize) -> io::Result<Vec<u8>> {
        timeout(COMMAND, async {
            while self.buffer.len() < length {
                self.fill().await?;
            }
            let rest = self.buffer.split_off(length);
            Ok(std::mem::replace(&mut self.buffer, rest))
        })
        .await
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
    }

    async fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        let written = async {
            match &mut self.stream {
                Stream::Plain(stream) => write_all(stream, bytes).await,
                Stream::Tls(stream) => write_all(stream.as_mut(), bytes).await,
                Stream::Gone => Err(io::ErrorKind::NotConnected.into()),
            }
        };
        timeout(COMMAND, written)
            .await
            .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
    }
}

async fn write_all<S: AsyncWrite + AsyncRead + Unpin>(
    stream: &mut S,
    bytes: &[u8],
) -> io::Result<()> {
    stream.write_all(bytes).await?;
    stream.flush().await
}

/// An SMTP reply: its code and the lines after the code.
struct Reply {
    code: u16,
    lines: Vec<String>,
}

async fn reply(conn: &mut Conn, within: Duration) -> io::Result<Reply> {
    let mut lines = Vec::new();
    loop {
        let raw = conn.line_within(within).await?;
        let line = String::from_utf8_lossy(&raw[..raw.len() - 2]).into_owned();
        let code = line
            .get(..3)
            .and_then(|code| code.parse::<u16>().ok())
            .ok_or(io::ErrorKind::InvalidData)?;
        let more = line.as_bytes().get(3) == Some(&b'-');
        lines.push(line.get(4..).unwrap_or("").to_owned());
        if !more {
            return Ok(Reply { code, lines });
        }
        if lines.len() > 1_000 {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
}

struct Smtp {
    conn: Conn,
    server: Server,
    mechanisms: Vec<String>,
}

fn reach_fault(reach: Reach, server: &Server, greeting: bool) -> Fault {
    match reach {
        Reach::Missing => Fault::Missing,
        Reach::Certificate => Fault::Certificate,
        Reach::NotTls if server.secure => Fault::WrongSecurity,
        Reach::Silent if greeting && !server.secure => Fault::WrongSecurity,
        _ => Fault::NoAnswer,
    }
}

fn io_fault(error: &io::Error, server: &Server, greeting: bool) -> Fault {
    if error.kind() == io::ErrorKind::TimedOut {
        return reach_fault(Reach::Silent, server, greeting);
    }
    match tls_reach(error) {
        Reach::Certificate => Fault::Certificate,
        Reach::NotTls if server.secure => Fault::WrongSecurity,
        _ => Fault::NoAnswer,
    }
}

/// How one SMTP step failed: the server's reply code, or the connection.
enum Step {
    Code(u16),
    Lost(Fault),
}

impl Smtp {
    fn error(&self, step: Step) -> SendingError {
        match step {
            Step::Code(code) => SendingError::new(Fault::Server, &self.server, Some(code)),
            Step::Lost(fault) => SendingError::new(fault, &self.server, None),
        }
    }

    async fn ehlo(&mut self) -> Result<Reply, SendingError> {
        self.command("EHLO [127.0.0.1]\r\n", 250)
            .await
            .map_err(|step| self.error(step))
    }

    async fn command(&mut self, line: &str, want: u16) -> Result<Reply, Step> {
        let server = self.server.clone();
        self.conn
            .write(line.as_bytes())
            .await
            .map_err(|error| Step::Lost(io_fault(&error, &server, false)))?;
        let answer = reply(&mut self.conn, COMMAND)
            .await
            .map_err(|error| Step::Lost(io_fault(&error, &server, false)))?;
        if answer.code != want {
            return Err(Step::Code(answer.code));
        }
        Ok(answer)
    }

    fn read_mechanisms(&mut self, ehlo: &Reply) {
        self.mechanisms = ehlo
            .lines
            .iter()
            .filter_map(|line| {
                let upper = line.to_ascii_uppercase();
                upper
                    .strip_prefix("AUTH ")
                    .or_else(|| upper.strip_prefix("AUTH="))
                    .map(str::to_owned)
            })
            .flat_map(|list| {
                list.split_whitespace()
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .collect();
    }

    /// Connects, starts TLS one way or the other, and reads what sign-ins are on offer.
    async fn open(server: &Server) -> Result<Self, SendingError> {
        let conn = Conn::open(server)
            .await
            .map_err(|reach| SendingError::new(reach_fault(reach, server, false), server, None))?;
        let mut smtp = Smtp {
            conn,
            server: server.clone(),
            mechanisms: Vec::new(),
        };
        let greeting = reply(&mut smtp.conn, GREETING)
            .await
            .map_err(|error| SendingError::new(io_fault(&error, server, true), server, None))?;
        if greeting.code != 220 {
            return Err(SendingError::new(
                Fault::Server,
                server,
                Some(greeting.code),
            ));
        }
        let mut ehlo = smtp.ehlo().await?;
        if !smtp.conn.is_secure() {
            let offers = ehlo
                .lines
                .iter()
                .any(|line| line.trim().eq_ignore_ascii_case("STARTTLS"));
            if !offers {
                return Err(SendingError::new(Fault::NoTls, server, None));
            }
            smtp.command("STARTTLS\r\n", 220)
                .await
                .map_err(|_| SendingError::new(Fault::NoTls, server, None))?;
            let host = server.host.clone();
            smtp.conn.upgrade(&host).await.map_err(|reach| {
                SendingError::new(reach_fault(reach, server, false), server, None)
            })?;
            ehlo = smtp.ehlo().await?;
        }
        smtp.read_mechanisms(&ehlo);
        Ok(smtp)
    }

    fn mechanism(&self) -> Option<&'static str> {
        self.mechanisms
            .iter()
            .find_map(|offered| match offered.as_str() {
                "PLAIN" => Some("PLAIN"),
                "LOGIN" => Some("LOGIN"),
                _ => None,
            })
    }

    /// A refused sign-in by its code, as Nodemailer's EAUTH: 500 to 504 offer none, 530 and up refuse the password.
    fn refused(&self, step: Step) -> SendingError {
        match step {
            Step::Code(code) if (500..=504).contains(&code) => {
                SendingError::new(Fault::NoSignIn, &self.server, None)
            }
            Step::Code(code) if code >= 530 => {
                SendingError::new(Fault::Password, &self.server, None)
            }
            other => self.error(other),
        }
    }

    async fn login(&mut self, login: &Login) -> Result<(), SendingError> {
        use base64::Engine;
        let b64 = |text: &[u8]| base64::engine::general_purpose::STANDARD.encode(text);
        match self.mechanism() {
            Some("PLAIN") => {
                let token = b64(format!("\0{}\0{}", login.username, login.password).as_bytes());
                let sent = self.command(&format!("AUTH PLAIN {token}\r\n"), 235).await;
                sent.map_err(|step| self.refused(step))?;
            }
            Some(_) => {
                let steps = [
                    ("AUTH LOGIN\r\n".to_owned(), 334),
                    (format!("{}\r\n", b64(login.username.as_bytes())), 334),
                    (format!("{}\r\n", b64(login.password.as_bytes())), 235),
                ];
                for (line, want) in steps {
                    let sent = self.command(&line, want).await;
                    sent.map_err(|step| self.refused(step))?;
                }
            }
            None => return Err(SendingError::new(Fault::NoSignIn, &self.server, None)),
        }
        Ok(())
    }

    async fn quit(mut self) {
        let _ = self.conn.write(b"QUIT\r\n").await;
    }
}

/// `testSending`: whether this outgoing server answers over TLS with a valid certificate and offers a sign-in, and,
/// given a login, takes it. Nothing is sent, and without a login no password either.
pub async fn test_sending(login: Option<&Login>, server: &Server) -> Result<(), SendingError> {
    let mut smtp = Smtp::open(server).await?;
    if smtp.mechanism().is_none() {
        return Err(SendingError::new(Fault::NoSignIn, server, None));
    }
    if let Some(login) = login {
        smtp.login(login).await?;
    }
    smtp.quit().await;
    Ok(())
}

/// The sign-in an account sends with: the outgoing server's own, else the incoming one's.
pub fn sending_login(account: &Account) -> Login {
    Login {
        username: account
            .smtp_username
            .clone()
            .unwrap_or_else(|| account.username.clone()),
        password: account
            .smtp_password
            .clone()
            .unwrap_or_else(|| account.password.clone()),
    }
}

fn domain_of(address: &str) -> &str {
    address
        .rsplit_once('@')
        .map_or("localhost", |(_, domain)| domain)
}

/// One plain-text message as Nodemailer's MailComposer writes it for a short ASCII or UTF-8 text, without Bcc.
pub fn compose(from: &str, message: &Message, id: &str, date: &str) -> (String, Vec<u8>) {
    let message_id = format!("<{id}@{}>", domain_of(from));
    let ascii = message.text.is_ascii() && message.subject.is_ascii();
    let subject = if message.subject.is_ascii() {
        message.subject.clone()
    } else {
        use base64::Engine;
        format!(
            "=?UTF-8?B?{}?=",
            base64::engine::general_purpose::STANDARD.encode(message.subject.as_bytes())
        )
    };
    let mut body = message.text.replace("\r\n", "\n").replace('\n', "\r\n");
    if body.starts_with('.') {
        body.insert(0, '.');
    }
    let body = body.replace("\r\n.", "\r\n..");
    let raw = format!(
        "From: {from}\r\nTo: {}\r\nSubject: {subject}\r\nMessage-ID: {message_id}\r\nDate: {date}\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: {}\r\n\r\n{body}\r\n",
        message.to.join(", "),
        if ascii { "7bit" } else { "8bit" },
    );
    (message_id, raw.into_bytes())
}

/// `sendMessage` for a plain-text message: sends as the mailbox's own address, then files a copy in its Sent folder
/// when it has one. `filed: false` means sending worked and filing did not.
pub async fn send_message(account: &Account, message: &Message) -> Result<Sent, Failure> {
    let Some(server) = &account.smtp else {
        return Err(Failure::Email(EmailError::new(
            Code::Refused,
            format!("No outgoing server is set for {}.", account.address),
        )));
    };
    let id = uuid::Uuid::new_v4().to_string();
    let date = jiff::Timestamp::now()
        .strftime("%a, %d %b %Y %H:%M:%S +0000")
        .to_string();
    let (message_id, raw) = compose(&account.address, message, &id, &date);
    let mut smtp = Smtp::open(server).await.map_err(Failure::Sending)?;
    smtp.login(&sending_login(account))
        .await
        .map_err(Failure::Sending)?;
    let rejected = |step: Step| match step {
        Step::Code(code) => {
            Failure::Sending(SendingError::new(Fault::Rejected, server, Some(code)))
        }
        Step::Lost(fault) => Failure::Sending(SendingError::new(fault, server, None)),
    };
    let from = smtp
        .command(&format!("MAIL FROM:<{}>\r\n", account.address), 250)
        .await;
    from.map_err(rejected)?;
    let (mut accepted, mut refused) = (Vec::new(), Vec::new());
    for to in &message.to {
        match smtp.command(&format!("RCPT TO:<{to}>\r\n"), 250).await {
            Ok(_) => accepted.push(to.clone()),
            Err(Step::Code(_)) => refused.push(to.clone()),
            Err(step) => return Err(rejected(step)),
        }
    }
    if accepted.is_empty() {
        return Err(Failure::Sending(SendingError::new(
            Fault::Rejected,
            server,
            None,
        )));
    }
    let data = smtp.command("DATA\r\n", 354).await;
    data.map_err(rejected)?;
    let mut data = raw.clone();
    data.extend_from_slice(b".\r\n");
    smtp.conn.write(&data).await.map_err(|error| {
        Failure::Sending(SendingError::new(
            io_fault(&error, server, false),
            server,
            None,
        ))
    })?;
    match reply(&mut smtp.conn, COMMAND).await {
        Ok(answer) if answer.code == 250 => {}
        Ok(answer) => {
            return Err(Failure::Sending(SendingError::new(
                Fault::Rejected,
                server,
                Some(answer.code),
            )));
        }
        Err(error) => {
            return Err(Failure::Sending(SendingError::new(
                io_fault(&error, server, false),
                server,
                None,
            )));
        }
    }
    smtp.quit().await;
    let unstuffed = String::from_utf8_lossy(&raw)
        .replace("\r\n..", "\r\n.")
        .into_bytes();
    let filed = file_in_sent(account, &unstuffed).await.unwrap_or(false);
    Ok(Sent {
        message_id,
        accepted,
        rejected: refused,
        filed,
    })
}

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Atom(String),
    Text(Vec<u8>),
    Nil,
    List(Vec<Tok>),
}

impl Tok {
    pub fn text(&self) -> Option<String> {
        match self {
            Tok::Atom(atom) => Some(atom.clone()),
            Tok::Text(bytes) => Some(String::from_utf8_lossy(bytes).into_owned()),
            _ => None,
        }
    }
}

/// One IMAP response, literals inline, as tokens.
pub fn parse_response(raw: &[u8]) -> Option<Vec<Tok>> {
    let mut at = 0;
    let tokens = parse_items(raw, &mut at, false)?;
    Some(tokens)
}

fn parse_items(raw: &[u8], at: &mut usize, nested: bool) -> Option<Vec<Tok>> {
    let mut out = Vec::new();
    loop {
        while raw.get(*at) == Some(&b' ') {
            *at += 1;
        }
        match raw.get(*at) {
            None => return (!nested).then_some(out),
            Some(b'\r') | Some(b'\n') => return (!nested).then_some(out),
            Some(b')') => {
                *at += 1;
                return nested.then_some(out);
            }
            Some(b'(') => {
                *at += 1;
                out.push(Tok::List(parse_items(raw, at, true)?));
            }
            Some(b'"') => {
                *at += 1;
                let mut text = Vec::new();
                loop {
                    match *raw.get(*at)? {
                        b'\\' => {
                            text.push(*raw.get(*at + 1)?);
                            *at += 2;
                        }
                        b'"' => {
                            *at += 1;
                            break;
                        }
                        b'\r' | b'\n' => return None,
                        byte => {
                            text.push(byte);
                            *at += 1;
                        }
                    }
                }
                out.push(Tok::Text(text));
            }
            Some(b'{') => {
                let close = raw[*at..].iter().position(|b| *b == b'}')? + *at;
                let digits = std::str::from_utf8(&raw[*at + 1..close])
                    .ok()?
                    .trim_end_matches('+');
                let length: usize = digits.parse().ok()?;
                let start = close + 3;
                if raw.get(close + 1..start)? != b"\r\n" {
                    return None;
                }
                out.push(Tok::Text(raw.get(start..start + length)?.to_vec()));
                *at = start + length;
            }
            Some(_) => {
                let start = *at;
                let mut depth = 0;
                while let Some(&byte) = raw.get(*at) {
                    match byte {
                        b'[' => depth += 1,
                        b']' => depth -= 1,
                        b' ' | b'(' | b')' | b'\r' | b'\n' if depth <= 0 => break,
                        _ => {}
                    }
                    *at += 1;
                }
                let atom = String::from_utf8_lossy(&raw[start..*at]).into_owned();
                out.push(if atom.eq_ignore_ascii_case("NIL") {
                    Tok::Nil
                } else {
                    Tok::Atom(atom)
                });
            }
        }
    }
}

/// The literal a line announces at its end, `{n}` or `{n+}`.
fn announced(line: &[u8]) -> Option<usize> {
    let body = line.strip_suffix(b"\r\n")?.strip_suffix(b"}")?;
    let open = body.iter().rposition(|b| *b == b'{')?;
    std::str::from_utf8(&body[open + 1..])
        .ok()?
        .trim_end_matches('+')
        .parse()
        .ok()
}

struct Imap {
    conn: Conn,
    tag: u32,
    capabilities: Vec<String>,
}

enum Done {
    Ok,
    No,
    Bad,
}

impl Imap {
    async fn response(&mut self, within: Duration) -> io::Result<Vec<u8>> {
        let mut raw = Vec::new();
        loop {
            let line = self.conn.line_within(within).await?;
            let literal = announced(&line);
            raw.extend_from_slice(&line);
            match literal {
                Some(length) if raw.len() + length <= MAX_RESPONSE => {
                    raw.extend_from_slice(&self.conn.exact(length).await?);
                }
                Some(_) => return Err(io::ErrorKind::InvalidData.into()),
                None => return Ok(raw),
            }
        }
    }

    /// Sends one tagged command and gathers the untagged responses until its tagged end.
    async fn run(&mut self, command: &[u8]) -> io::Result<(Done, Vec<Vec<Tok>>)> {
        self.tag += 1;
        let tag = format!("A{}", self.tag);
        let mut line = format!("{tag} ").into_bytes();
        line.extend_from_slice(command);
        line.extend_from_slice(b"\r\n");
        self.conn.write(&line).await?;
        self.collect(&tag).await
    }

    async fn collect(&mut self, tag: &str) -> io::Result<(Done, Vec<Vec<Tok>>)> {
        let mut untagged = Vec::new();
        loop {
            let raw = self.response(COMMAND).await?;
            let tokens = parse_response(&raw).ok_or(io::ErrorKind::InvalidData)?;
            match tokens.first() {
                Some(Tok::Atom(first)) if first == tag => {
                    let status = tokens
                        .get(1)
                        .and_then(Tok::text)
                        .unwrap_or_default()
                        .to_ascii_uppercase();
                    let done = match status.as_str() {
                        "OK" => Done::Ok,
                        "NO" => Done::No,
                        _ => Done::Bad,
                    };
                    return Ok((done, untagged));
                }
                Some(Tok::Atom(first)) if first == "*" => {
                    if untagged.len() > 100_000 {
                        return Err(io::ErrorKind::InvalidData.into());
                    }
                    untagged.push(tokens);
                }
                _ => {}
            }
        }
    }

    fn note_capabilities(&mut self, untagged: &[Vec<Tok>]) {
        for tokens in untagged {
            if matches!(tokens.get(1), Some(Tok::Atom(word)) if word.eq_ignore_ascii_case("CAPABILITY"))
            {
                self.capabilities = tokens[2..]
                    .iter()
                    .filter_map(Tok::text)
                    .map(|c| c.to_ascii_uppercase())
                    .collect();
            }
        }
    }

    fn has(&self, capability: &str) -> bool {
        self.capabilities.iter().any(|c| c == capability)
    }

    async fn capability(&mut self) -> Result<(), EmailError> {
        let (_, untagged) = self
            .run(b"CAPABILITY")
            .await
            .map_err(|_| EmailError::network())?;
        self.note_capabilities(&untagged);
        Ok(())
    }

    async fn open(login: &Login, server: &Server) -> Result<Self, EmailError> {
        let conn = Conn::open(server)
            .await
            .map_err(|_| EmailError::network())?;
        let mut imap = Imap {
            conn,
            tag: 0,
            capabilities: Vec::new(),
        };
        let greeting = imap
            .response(GREETING)
            .await
            .map_err(|_| EmailError::network())?;
        let words = parse_response(&greeting).unwrap_or_default();
        let status = words
            .get(1)
            .and_then(Tok::text)
            .unwrap_or_default()
            .to_ascii_uppercase();
        if status != "OK" && status != "PREAUTH" {
            return Err(EmailError::said_no(None));
        }
        imap.capability().await?;
        if !imap.conn.is_secure() {
            if !imap.has("STARTTLS") {
                return Err(EmailError::network());
            }
            match imap.run(b"STARTTLS").await {
                Ok((Done::Ok, _)) => {}
                _ => return Err(EmailError::network()),
            }
            let host = server.host.clone();
            imap.conn
                .upgrade(&host)
                .await
                .map_err(|_| EmailError::network())?;
            imap.capability().await?;
        }
        if status != "PREAUTH" {
            imap.sign_in(login).await?;
        }
        Ok(imap)
    }

    async fn sign_in(&mut self, login: &Login) -> Result<(), EmailError> {
        use base64::Engine;
        let outcome = if self.has("AUTH=PLAIN") {
            let token = base64::engine::general_purpose::STANDARD
                .encode(format!("\0{}\0{}", login.username, login.password).as_bytes());
            if self.has("SASL-IR") {
                self.run(format!("AUTHENTICATE PLAIN {token}").as_bytes())
                    .await
            } else {
                self.tag += 1;
                let tag = format!("A{}", self.tag);
                async {
                    self.conn
                        .write(format!("{tag} AUTHENTICATE PLAIN\r\n").as_bytes())
                        .await?;
                    let next = self.conn.line_within(COMMAND).await?;
                    if !next.starts_with(b"+") {
                        return Ok((Done::Bad, Vec::new()));
                    }
                    self.conn.write(format!("{token}\r\n").as_bytes()).await?;
                    self.collect(&tag).await
                }
                .await
            }
        } else if self.has("LOGINDISABLED") {
            return Err(EmailError::network());
        } else {
            let command = [
                b"LOGIN ".as_slice(),
                &astring(&login.username),
                b" ",
                &astring(&login.password),
            ]
            .concat();
            self.run_literals(&command).await
        };
        match outcome {
            Ok((Done::Ok, untagged)) => {
                self.note_capabilities(&untagged);
                Ok(())
            }
            Ok((Done::No, _)) => Err(EmailError::password()),
            Ok((Done::Bad, _)) => Err(EmailError::said_no(None)),
            Err(_) => Err(EmailError::network()),
        }
    }

    /// A command whose arguments may hold synchronizing literals: each waits for the server's go-ahead.
    async fn run_literals(&mut self, command: &[u8]) -> io::Result<(Done, Vec<Vec<Tok>>)> {
        self.tag += 1;
        let tag = format!("A{}", self.tag);
        let mut pending = format!("{tag} ").into_bytes();
        let mut rest = command;
        while let Some(open) = find_literal(rest) {
            let (head, tail) = rest.split_at(open.end);
            pending.extend_from_slice(head);
            self.conn.write(&pending).await?;
            pending.clear();
            let next = self.conn.line_within(COMMAND).await?;
            if !next.starts_with(b"+") {
                return Ok((Done::Bad, Vec::new()));
            }
            let (literal, after) = tail.split_at(open.length);
            pending.extend_from_slice(literal);
            rest = after;
        }
        pending.extend_from_slice(rest);
        pending.extend_from_slice(b"\r\n");
        self.conn.write(&pending).await?;
        self.collect(&tag).await
    }

    async fn logout(mut self) {
        let _ = self.run(b"LOGOUT").await;
    }
}

struct Literal {
    end: usize,
    length: usize,
}

/// Where the next `{n}\r\n` this client wrote ends, and the bytes it announces.
fn find_literal(command: &[u8]) -> Option<Literal> {
    let mut from = 0;
    while let Some(open) = command[from..]
        .iter()
        .position(|b| *b == b'{')
        .map(|p| p + from)
    {
        let close = command[open..]
            .iter()
            .position(|b| *b == b'}')
            .map(|p| p + open)?;
        let digits = std::str::from_utf8(&command[open + 1..close]).ok();
        if let (Some(length), Some(b"\r\n")) = (
            digits.and_then(|d| d.parse::<usize>().ok()),
            command.get(close + 1..close + 3),
        ) {
            return Some(Literal {
                end: close + 3,
                length,
            });
        }
        from = close + 1;
    }
    None
}

/// An IMAP astring: quoted where it can be, else a literal (`{n}` CRLF then the bytes).
pub fn astring(text: &str) -> Vec<u8> {
    if text.is_ascii() && !text.bytes().any(|b| matches!(b, b'\r' | b'\n' | 0)) {
        format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\"")).into_bytes()
    } else {
        let mut out = format!("{{{}}}\r\n", text.len()).into_bytes();
        out.extend_from_slice(text.as_bytes());
        out
    }
}

/// `readsAsHeaders`: a header is a field name and a colon.
pub fn reads_as_headers(raw: &str) -> bool {
    raw.lines().any(|line| {
        let name: Vec<u8> = line
            .bytes()
            .take_while(|b| (b'!'..=b'~').contains(b) && *b != b':')
            .collect();
        !name.is_empty() && line.as_bytes().get(name.len()) == Some(&b':')
    })
}

fn charset_text(charset: &str, bytes: &[u8]) -> Option<String> {
    match charset.to_ascii_lowercase().as_str() {
        "utf-8" | "utf8" | "us-ascii" => Some(String::from_utf8_lossy(bytes).into_owned()),
        "iso-8859-1" | "latin1" | "windows-1252" => {
            Some(bytes.iter().map(|b| char::from(*b)).collect())
        }
        _ => None,
    }
}

fn decode_word(word: &str) -> Option<String> {
    use base64::Engine;
    let inner = word.strip_prefix("=?")?.strip_suffix("?=")?;
    let mut parts = inner.splitn(3, '?');
    let (charset, encoding, text) = (parts.next()?, parts.next()?, parts.next()?);
    let charset = charset.split('*').next()?;
    let bytes = match encoding {
        "B" | "b" => base64::engine::general_purpose::STANDARD
            .decode(text)
            .ok()?,
        "Q" | "q" => {
            let mut out = Vec::new();
            let raw = text.as_bytes();
            let mut i = 0;
            while i < raw.len() {
                match raw[i] {
                    b'_' => out.push(b' '),
                    b'=' => {
                        out.push(
                            u8::from_str_radix(
                                std::str::from_utf8(raw.get(i + 1..i + 3)?).ok()?,
                                16,
                            )
                            .ok()?,
                        );
                        i += 2;
                    }
                    byte => out.push(byte),
                }
                i += 1;
            }
            out
        }
        _ => return None,
    };
    charset_text(charset, &bytes)
}

/// RFC 2047 encoded words in a header value, joined where only space separates them; one it can't read stays as it is.
pub fn decode_words(value: &str) -> String {
    let mut out = String::new();
    let mut last_encoded = false;
    let mut pending_space = String::new();
    for piece in value.split_inclusive(char::is_whitespace) {
        let word = piece.trim_end();
        let space = &piece[word.len()..];
        match decode_word(word) {
            Some(decoded) => {
                if !last_encoded {
                    out.push_str(&pending_space);
                }
                out.push_str(&decoded);
                last_encoded = true;
            }
            None => {
                out.push_str(&pending_space);
                out.push_str(word);
                last_encoded = false;
            }
        }
        pending_space = space.to_owned();
    }
    out.push_str(&pending_space);
    out
}

fn address_of(tok: &Tok) -> Option<String> {
    let Tok::List(parts) = tok else { return None };
    let name = parts
        .first()
        .and_then(Tok::text)
        .map(|name| decode_words(&name))
        .filter(|name| !name.is_empty());
    let mailbox = parts.get(2).and_then(Tok::text);
    let host = parts.get(3).and_then(Tok::text);
    let address = match (mailbox, host) {
        (Some(mailbox), Some(host)) => format!("{mailbox}@{host}"),
        (Some(mailbox), None) => mailbox,
        _ => String::new(),
    };
    let shown = match name {
        Some(name) => format!("{name} <{address}>"),
        None => address,
    };
    (!shown.is_empty()).then_some(shown)
}

/// The first sender and the subject of an ENVELOPE.
pub fn envelope_from_subject(envelope: &[Tok]) -> (String, String) {
    let subject = envelope
        .get(1)
        .and_then(Tok::text)
        .map(|s| decode_words(&s))
        .unwrap_or_default();
    let from = match envelope.get(2) {
        Some(Tok::List(list)) => list.iter().find_map(address_of).unwrap_or_default(),
        _ => String::new(),
    };
    (from, subject)
}

fn fetched<'a>(untagged: &'a [Vec<Tok>], key: &str) -> Option<&'a Tok> {
    untagged.iter().find_map(|tokens| {
        if !matches!(tokens.get(2), Some(Tok::Atom(word)) if word.eq_ignore_ascii_case("FETCH")) {
            return None;
        }
        let Some(Tok::List(items)) = tokens.get(3) else {
            return None;
        };
        items
            .chunks(2)
            .find(|pair| matches!(&pair[0], Tok::Atom(name) if name.eq_ignore_ascii_case(key)))
            .and_then(|pair| pair.get(1))
    })
}

/// `testMailbox`.
pub async fn test_mailbox(login: &Login, server: &Server) -> Result<Inbox, EmailError> {
    let mut imap = Imap::open(login, server).await?;
    let result = async {
        let (done, untagged) = imap
            .run(b"EXAMINE INBOX")
            .await
            .map_err(|_| EmailError::network())?;
        if !matches!(done, Done::Ok) {
            return Err(EmailError::said_no(None));
        }
        let messages = untagged
            .iter()
            .find_map(|tokens| match (tokens.get(1), tokens.get(2)) {
                (Some(Tok::Atom(n)), Some(Tok::Atom(word)))
                    if word.eq_ignore_ascii_case("EXISTS") =>
                {
                    n.parse::<u64>().ok()
                }
                _ => None,
            })
            .unwrap_or(0);
        if messages == 0 {
            return Ok(Inbox {
                messages: 0,
                newest: None,
            });
        }
        let (done, untagged) = imap
            .run(b"FETCH * (UID ENVELOPE BODY.PEEK[HEADER])")
            .await
            .map_err(|_| EmailError::network())?;
        let unreadable = || {
            EmailError::new(
                Code::Server,
                "The mailbox opened, but its messages' headers could not be read.",
            )
        };
        if !matches!(done, Done::Ok) {
            return Err(unreadable());
        }
        let header = fetched(&untagged, "BODY[HEADER]")
            .and_then(Tok::text)
            .unwrap_or_default();
        if !reads_as_headers(&header) {
            return Err(unreadable());
        }
        let (from, subject) = match fetched(&untagged, "ENVELOPE") {
            Some(Tok::List(envelope)) => envelope_from_subject(envelope),
            _ => (String::new(), String::new()),
        };
        Ok(Inbox {
            messages,
            newest: Some((from, subject)),
        })
    }
    .await;
    imap.logout().await;
    result
}

/// The Sent folder a LIST names by its `\Sent` attribute (RFC 6154), raw as the server wrote it.
pub fn sent_folder(untagged: &[Vec<Tok>]) -> Option<Vec<u8>> {
    untagged.iter().find_map(|tokens| {
        if !matches!(tokens.get(1), Some(Tok::Atom(word)) if word.eq_ignore_ascii_case("LIST")) {
            return None;
        }
        let Some(Tok::List(flags)) = tokens.get(2) else {
            return None;
        };
        let sent = flags
            .iter()
            .any(|flag| matches!(flag, Tok::Atom(f) if f.eq_ignore_ascii_case("\\Sent")));
        if !sent {
            return None;
        }
        match tokens.get(4)? {
            Tok::Atom(name) => Some(name.clone().into_bytes()),
            Tok::Text(name) => Some(name.clone()),
            _ => None,
        }
    })
}

async fn file_in_sent(account: &Account, raw: &[u8]) -> Result<bool, EmailError> {
    let login = Login {
        username: account.username.clone(),
        password: account.password.clone(),
    };
    let mut imap = Imap::open(&login, &account.imap).await?;
    let result = async {
        let list: &[u8] = if imap.has("SPECIAL-USE") {
            b"LIST \"\" \"*\" RETURN (SPECIAL-USE)"
        } else {
            b"LIST \"\" \"*\""
        };
        let (_, untagged) = imap.run(list).await.map_err(|_| EmailError::network())?;
        let Some(folder) = sent_folder(&untagged) else {
            return Ok(false);
        };
        let name = String::from_utf8(folder).map_err(|_| EmailError::said_no(None))?;
        let mut command = b"APPEND ".to_vec();
        command.extend_from_slice(&astring(&name));
        command.extend_from_slice(format!(" (\\Seen) {{{}}}\r\n", raw.len()).as_bytes());
        command.extend_from_slice(raw);
        match imap.run_literals(&command).await {
            Ok((Done::Ok, _)) => Ok(true),
            _ => Ok(false),
        }
    }
    .await;
    imap.logout().await;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fetch_response_with_a_literal_parses_into_its_envelope_and_header() {
        let raw = b"* 3 FETCH (UID 9 ENVELOPE (\"Mon, 1 Jan 2024 10:00:00 +0000\" \"=?UTF-8?B?SMOpbGxv?= there\" ((\"=?iso-8859-1?Q?Ren=E9?=\" NIL \"rene\" \"shop.example\")) NIL NIL NIL NIL NIL NIL \"<a@b>\") BODY[HEADER] {21}\r\nSubject: Hi\r\nX: y\r\n\r\n)\r\n";
        let tokens = parse_response(raw).expect("parses");
        let untagged = vec![tokens];
        let Some(Tok::List(envelope)) = fetched(&untagged, "ENVELOPE") else {
            panic!("envelope")
        };
        assert_eq!(
            envelope_from_subject(envelope),
            ("René <rene@shop.example>".into(), "Héllo there".into())
        );
        let header = fetched(&untagged, "BODY[HEADER]")
            .and_then(Tok::text)
            .unwrap();
        assert!(reads_as_headers(&header));
        assert!(!reads_as_headers(")"));
    }

    #[test]
    fn a_line_announces_its_literal() {
        assert_eq!(announced(b"* 1 FETCH (BODY[HEADER] {12}\r\n"), Some(12));
        assert_eq!(announced(b"A1 OK done\r\n"), None);
        assert_eq!(announced(b"* LIST () \"/\" {5+}\r\n"), Some(5));
    }

    #[test]
    fn credentials_are_quoted_or_sent_as_literals() {
        assert_eq!(astring("a\"b\\c"), b"\"a\\\"b\\\\c\"".to_vec());
        assert_eq!(astring("pässword"), b"{9}\r\np\xc3\xa4ssword".to_vec());
        let command = [
            b"LOGIN ".as_slice(),
            &astring("ann"),
            b" ",
            &astring("pässword"),
        ]
        .concat();
        let literal = find_literal(&command).expect("literal");
        assert_eq!(
            &command[literal.end..literal.end + literal.length],
            "pässword".as_bytes()
        );
    }

    #[test]
    fn the_sent_folder_is_the_one_marked_sent() {
        let lists = [
            parse_response(b"* LIST (\\HasNoChildren) \"/\" INBOX\r\n").unwrap(),
            parse_response(b"* LIST (\\HasNoChildren \\Sent) \"/\" \"Gesendete Objekte\"\r\n")
                .unwrap(),
        ];
        assert_eq!(sent_folder(&lists), Some(b"Gesendete Objekte".to_vec()));
    }

    #[test]
    fn a_composed_message_is_dot_stuffed_and_names_its_id() {
        let message = Message {
            to: vec!["ann@shop.example".into()],
            subject: "OpenMausBot test".into(),
            text: ".start\nline\n.dot".into(),
        };
        let (id, raw) = compose(
            "ann@shop.example",
            &message,
            "x1",
            "Mon, 01 Jan 2024 00:00:00 +0000",
        );
        assert_eq!(id, "<x1@shop.example>");
        let text = String::from_utf8(raw).unwrap();
        assert!(text.ends_with("\r\n\r\n..start\r\nline\r\n..dot\r\n"));
        assert!(text.contains("Content-Transfer-Encoding: 7bit"));
    }

    #[tokio::test]
    async fn a_closed_port_is_silence_and_plain_text_on_a_tls_port_is_the_wrong_way() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let _ = socket.write_all(b"220 plain.example ESMTP\r\n").await;
            }
        });
        let plain = Server {
            host: "127.0.0.1".into(),
            port,
            secure: true,
        };
        assert_eq!(
            test_sending(None, &plain).await.unwrap_err().fault,
            Fault::WrongSecurity
        );
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gone = closed.local_addr().unwrap().port();
        drop(closed);
        let server = Server {
            host: "127.0.0.1".into(),
            port: gone,
            secure: false,
        };
        let error = test_sending(None, &server).await.unwrap_err();
        assert_eq!(
            (error.fault, error.message.as_str()),
            (
                Fault::NoAnswer,
                format!("127.0.0.1 didn't answer on port {gone}.").as_str()
            )
        );
        let login = Login {
            username: "ann".into(),
            password: "fake".into(),
        };
        assert_eq!(
            test_mailbox(&login, &server).await.unwrap_err(),
            EmailError::network()
        );
    }

    #[tokio::test]
    async fn a_port_that_upgrades_but_offers_no_starttls_gets_no_password() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(tokio::sync::Mutex::new(Vec::<u8>::new()));
        let heard = seen.clone();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            socket.write_all(b"220 x ESMTP\r\n").await.unwrap();
            let mut buffer = [0u8; 512];
            let read = socket.read(&mut buffer).await.unwrap();
            heard.lock().await.extend_from_slice(&buffer[..read]);
            socket
                .write_all(b"250-x\r\n250 AUTH PLAIN\r\n")
                .await
                .unwrap();
            let read = socket.read(&mut buffer).await.unwrap_or(0);
            heard.lock().await.extend_from_slice(&buffer[..read]);
        });
        let server = Server {
            host: "127.0.0.1".into(),
            port,
            secure: false,
        };
        let login = Login {
            username: "ann".into(),
            password: "fake-secret".into(),
        };
        assert_eq!(
            test_sending(Some(&login), &server).await.unwrap_err().fault,
            Fault::NoTls
        );
        let heard = String::from_utf8_lossy(&seen.lock().await).into_owned();
        assert!(!heard.contains("AUTH") && !heard.contains("fake-secret"));
    }

    /// Everything a client sends until it stops or `within` passes.
    async fn heard_until_quiet(socket: &mut TcpStream) -> String {
        let mut heard = Vec::new();
        let mut buffer = [0u8; 2048];
        while let Ok(Ok(read)) = timeout(Duration::from_millis(600), socket.read(&mut buffer)).await
        {
            if read == 0 {
                break;
            }
            heard.extend_from_slice(&buffer[..read]);
        }
        String::from_utf8_lossy(&heard).into_owned()
    }

    async fn one_shot<F, Fut2>(script: F) -> (u16, Arc<tokio::sync::Mutex<String>>)
    where
        F: FnOnce(TcpStream, Arc<tokio::sync::Mutex<String>>) -> Fut2 + Send + 'static,
        Fut2: Future<Output = ()> + Send + 'static,
    {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(tokio::sync::Mutex::new(String::new()));
        let kept = seen.clone();
        tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            script(socket, kept).await;
        });
        (port, seen)
    }

    async fn line(socket: &mut TcpStream) -> String {
        let mut text = Vec::new();
        let mut byte = [0u8; 1];
        while let Ok(1) = socket.read(&mut byte).await {
            text.push(byte[0]);
            if text.ends_with(b"\r\n") {
                break;
            }
        }
        String::from_utf8_lossy(&text).into_owned()
    }

    fn never_sent(heard: &str) {
        assert!(
            !heard.contains("fake-secret") && !heard.contains("AUTH") && !heard.contains("LOGIN"),
            "heard: {heard}"
        );
    }

    #[tokio::test]
    async fn an_imap_port_that_offers_no_starttls_gets_no_password() {
        let (port, seen) = one_shot(|mut socket, seen| async move {
            socket.write_all(b"* OK hi\r\n").await.unwrap();
            let asked = line(&mut socket).await;
            seen.lock().await.push_str(&asked);
            socket
                .write_all(b"* CAPABILITY IMAP4rev1 AUTH=PLAIN LOGINDISABLED\r\nA1 OK done\r\n")
                .await
                .unwrap();
            let rest = heard_until_quiet(&mut socket).await;
            seen.lock().await.push_str(&rest);
        })
        .await;
        let server = Server {
            host: "127.0.0.1".into(),
            port,
            secure: false,
        };
        let login = Login {
            username: "ann".into(),
            password: "fake-secret".into(),
        };
        assert_eq!(
            test_mailbox(&login, &server).await.unwrap_err(),
            EmailError::network()
        );
        tokio::time::sleep(Duration::from_millis(800)).await;
        let heard = seen.lock().await.clone();
        assert!(heard.contains("CAPABILITY"));
        never_sent(&heard);
    }

    #[tokio::test]
    async fn an_imap_port_that_agrees_to_starttls_but_stays_plain_gets_no_password() {
        let (port, seen) = one_shot(|mut socket, seen| async move {
            socket.write_all(b"* OK hi\r\n").await.unwrap();
            let _ = line(&mut socket).await;
            socket
                .write_all(b"* CAPABILITY IMAP4rev1 STARTTLS AUTH=PLAIN\r\nA1 OK done\r\n")
                .await
                .unwrap();
            let _ = line(&mut socket).await;
            socket
                .write_all(b"A2 OK begin TLS now\r\n* OK but not really\r\n")
                .await
                .unwrap();
            let rest = heard_until_quiet(&mut socket).await;
            seen.lock().await.push_str(&rest);
        })
        .await;
        let server = Server {
            host: "127.0.0.1".into(),
            port,
            secure: false,
        };
        let login = Login {
            username: "ann".into(),
            password: "fake-secret".into(),
        };
        assert_eq!(
            test_mailbox(&login, &server).await.unwrap_err(),
            EmailError::network()
        );
        tokio::time::sleep(Duration::from_millis(800)).await;
        never_sent(&seen.lock().await);
    }

    #[tokio::test]
    async fn an_smtp_port_that_agrees_to_starttls_but_stays_plain_gets_no_password() {
        let (port, seen) = one_shot(|mut socket, seen| async move {
            socket.write_all(b"220 x ESMTP\r\n").await.unwrap();
            let _ = line(&mut socket).await;
            socket
                .write_all(b"250-x\r\n250-STARTTLS\r\n250 AUTH PLAIN\r\n")
                .await
                .unwrap();
            let _ = line(&mut socket).await;
            socket
                .write_all(b"220 go ahead\r\n250 AUTH PLAIN, but in clear text\r\n")
                .await
                .unwrap();
            let rest = heard_until_quiet(&mut socket).await;
            seen.lock().await.push_str(&rest);
        })
        .await;
        let server = Server {
            host: "127.0.0.1".into(),
            port,
            secure: false,
        };
        let login = Login {
            username: "ann".into(),
            password: "fake-secret".into(),
        };
        assert!(test_sending(Some(&login), &server).await.is_err());
        tokio::time::sleep(Duration::from_millis(800)).await;
        never_sent(&seen.lock().await);
    }
}
