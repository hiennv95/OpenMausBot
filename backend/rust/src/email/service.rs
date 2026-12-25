//! Connecting a mailbox, checking its outgoing server again, a test message and disconnecting, as pinned Node
//! server/email/service.ts does them on a desktop (no Team Cloud refusal, no Cloud public-address guard).
//!
//! Security invariant: a server that refuses the password ends the round: the password goes to no other host.
use super::discover::{Fetch, discover};
use super::rules::{
    Candidates, Connect, Fault, Hint, Outgoing, Rule, SendingError, Username, address_ok, given,
    host_ok, on_port, outgoing_host_problem, password_help, sending_hint, sending_problem,
    sending_summary, smtp_beside, status, typed_outgoing, view,
};
use super::store::{Account, Accounts, MAX_EMAIL_ACCOUNTS, Server, parse_account};
use super::wire::{Code, EmailError, Failure, Inbox, Login, Mail, Message};
use futures_util::StreamExt;
use futures_util::stream::{FuturesOrdered, FuturesUnordered};
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const FIND: Duration = Duration::from_secs(60);
const SIGN_IN: Duration = Duration::from_secs(60);

/// Where the mailboxes rest. `save` of no mailboxes removes the file.
pub trait Vault: Send {
    fn accounts(&mut self) -> Accounts;
    fn save(&mut self, accounts: &Accounts) -> Result<(), Unavailable>;
}

/// The mailboxes could not be read or saved.
#[derive(Debug, PartialEq, Eq)]
pub struct Unavailable;

pub struct Service {
    vault: Arc<Mutex<Box<dyn Vault>>>,
    mail: Arc<dyn Mail>,
    fetch: Arc<dyn Fetch>,
    now: fn() -> f64,
}

pub fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_millis() as f64)
}

enum Sending {
    Works {
        smtp: Server,
        login: Login,
    },
    Fails {
        problem: String,
        tried: Option<Server>,
    },
}

enum SignIn {
    In {
        imap: Server,
        username: String,
        inbox: Inbox,
    },
    Thrown(EmailError),
    Returned(EmailError),
}

fn local_part(address: &str) -> &str {
    &address[..address.rfind('@').unwrap_or(0)]
}

/// The outgoing sign-in to keep: only what differs from the incoming one.
fn own_login(account: &mut Account, login: &Login, username: &str, password: &str) {
    account.smtp_username = (login.username != username).then(|| login.username.clone());
    account.smtp_password = (login.password != password).then(|| login.password.clone());
}

/// `sendingNames`: one typed, else the one reading took, then the address or its local part.
fn sending_names(address: &str, reading: &str, typed: Option<&str>) -> Vec<String> {
    if let Some(typed) = typed {
        return vec![typed.to_owned()];
    }
    let mut names: Vec<String> = Vec::new();
    for name in [reading, address, local_part(address)] {
        if !names.iter().any(|seen| seen == name) {
            names.push(name.to_owned());
        }
    }
    names
}

fn inbox_value(inbox: &Inbox) -> Value {
    let mut map = Map::new();
    map.insert("messages".into(), inbox.messages.into());
    if let Some((from, subject)) = &inbox.newest {
        map.insert("newest".into(), json!({ "from": from, "subject": subject }));
    }
    Value::Object(map)
}

fn refusal(error: &str) -> Value {
    json!({ "ok": false, "error": error })
}

impl Service {
    pub fn new(vault: Box<dyn Vault>, mail: Arc<dyn Mail>, fetch: Arc<dyn Fetch>) -> Self {
        Self {
            vault: Arc::new(Mutex::new(vault)),
            mail,
            fetch,
            now: now_ms,
        }
    }

    #[cfg(test)]
    fn at(
        vault: Box<dyn Vault>,
        mail: Arc<dyn Mail>,
        fetch: Arc<dyn Fetch>,
        now: fn() -> f64,
    ) -> Self {
        Self {
            vault: Arc::new(Mutex::new(vault)),
            mail,
            fetch,
            now,
        }
    }

    fn accounts(&self) -> Accounts {
        self.vault
            .lock()
            .map(|mut vault| vault.accounts())
            .unwrap_or_default()
    }

    fn change(&self, edit: impl FnOnce(&mut Accounts) -> bool) -> Result<(), Unavailable> {
        let mut vault = self.vault.lock().map_err(|_| Unavailable)?;
        let mut accounts = vault.accounts();
        if edit(&mut accounts) {
            vault.save(&accounts)?;
        }
        Ok(())
    }

    pub fn status(&self) -> Value {
        status(&self.accounts().0)
    }

    /// The passwords, for a held-secret scrubber.
    pub fn secret_values(&self) -> Vec<String> {
        self.accounts().secret_values()
    }

    /// `adopt`: mailboxes moved from the person's computer; one already here at that address is kept.
    pub fn adopt(&self, values: &[Value]) -> Result<(usize, usize), Unavailable> {
        let (mut adopted, mut kept) = (0, 0);
        self.change(|accounts| {
            for account in values.iter().filter_map(parse_account) {
                if accounts.get(&account.address).is_some()
                    || accounts.0.len() >= MAX_EMAIL_ACCOUNTS
                {
                    kept += 1;
                    continue;
                }
                accounts.put(account);
                adopted += 1;
            }
            adopted > 0
        })?;
        Ok((adopted, kept))
    }

    async fn sign_in(
        &self,
        address: &str,
        password: &str,
        username: Option<&str>,
        found: &Candidates,
        deadline: Instant,
    ) -> SignIn {
        let names: Vec<String> = match (username, found.username) {
            (Some(name), _) => vec![name.to_owned()],
            (None, Some(Username::Localpart)) => vec![local_part(address).to_owned()],
            (None, Some(Username::Address)) => vec![address.to_owned()],
            (None, None) => vec![address.to_owned(), local_part(address).to_owned()],
        };
        let mut last: Option<EmailError> = None;
        for imap in &found.imap {
            if Instant::now() > deadline {
                break;
            }
            for (index, name) in names.iter().enumerate() {
                let login = Login {
                    username: name.clone(),
                    password: password.to_owned(),
                };
                match self.mail.mailbox(&login, imap).await {
                    Ok(inbox) => {
                        return SignIn::In {
                            imap: imap.clone(),
                            username: name.clone(),
                            inbox,
                        };
                    }
                    Err(failed) if failed.code != Code::Password => {
                        last = Some(failed);
                        break;
                    }
                    Err(failed) => {
                        if index == names.len() - 1 {
                            return SignIn::Thrown(failed);
                        }
                        last = Some(failed);
                    }
                }
            }
        }
        SignIn::Returned(last.unwrap_or_else(|| {
            EmailError::new(Code::Network, "No mail server was found for this address.")
        }))
    }

    /// `reach`: a server that answers over TLS with a sign-in on offer, either way of starting TLS unless one was chosen.
    async fn reach(&self, server: &Server, exact: bool) -> Result<Server, SendingError> {
        let mut ways = vec![server.clone()];
        if !exact {
            ways.push(Server {
                secure: !server.secure,
                ..server.clone()
            });
        }
        let mut misses: Vec<Option<SendingError>> = vec![None; ways.len()];
        let mut tries: FuturesUnordered<_> = ways
            .iter()
            .enumerate()
            .map(|(index, way)| async move { (index, self.mail.sending(None, way).await) })
            .collect();
        while let Some((index, result)) = tries.next().await {
            match result {
                Ok(()) => return Ok(ways[index].clone()),
                Err(miss) => misses[index] = Some(miss),
            }
        }
        let misses: Vec<SendingError> = misses.into_iter().flatten().collect();
        Err(misses
            .iter()
            .find(|miss| miss.fault != Fault::NoAnswer)
            .unwrap_or(&misses[0])
            .clone())
    }

    /// `findSending`: every place is reached at once without the password; then it goes, in order, only to those that
    /// answered.
    async fn find_sending(
        &self,
        logins: &[Login],
        candidates: &[Server],
        exact: bool,
        hint: Option<&Hint>,
    ) -> Sending {
        let mut places: Vec<&Server> = Vec::new();
        for server in candidates {
            if !places
                .iter()
                .any(|seen| seen.host == server.host && seen.port == server.port)
            {
                places.push(server);
            }
        }
        let mut reached: FuturesOrdered<_> = places
            .iter()
            .map(|server| self.reach(server, exact))
            .collect();
        let mut misses: Vec<SendingError> = Vec::new();
        let deadline = Instant::now() + SIGN_IN;
        while let Some(answer) = reached.next().await {
            let server = match answer {
                Ok(server) => server,
                Err(miss) => {
                    misses.push(miss);
                    continue;
                }
            };
            if Instant::now() > deadline {
                break;
            }
            let mut refused: Option<SendingError> = None;
            for login in logins {
                match self.mail.sending(Some(login), &server).await {
                    Ok(()) => {
                        return Sending::Works {
                            smtp: server,
                            login: login.clone(),
                        };
                    }
                    Err(failed) if failed.fault != Fault::Password => {
                        misses.push(failed);
                        refused = None;
                        break;
                    }
                    Err(failed) => refused = Some(failed),
                }
            }
            if let Some(refused) = refused {
                return Sending::Fails {
                    problem: refused.message + &sending_hint(hint),
                    tried: Some(server),
                };
            }
        }
        let (problem, tried) = sending_summary(&misses);
        Sending::Fails { problem, tried }
    }

    /// `connect`: nothing is saved until a real header has been read back; sending is checked too.
    pub async fn connect(&self, request: &Connect) -> Result<Value, Unavailable> {
        let address = request.address.as_str();
        let password = request.password.as_str();
        if !address_ok(address) {
            return Ok(refusal(
                "Enter your whole email address, like you@example.com.",
            ));
        }
        if password.is_empty() {
            return Ok(refusal("Enter the password for this mailbox."));
        }
        for host in [&request.imap_host, &request.outgoing.smtp_host] {
            if given(host).is_some_and(|host| !host_ok(host)) {
                return Ok(
                    json!({ "ok": false, "error": "A mail server is a name like mail.example.com.", "needsServer": true }),
                );
            }
        }
        let stored = self.accounts();
        let existing = stored.get(address).cloned();
        if existing.is_none() && stored.0.len() >= MAX_EMAIL_ACCOUNTS {
            return Ok(refusal(&format!(
                "You can connect at most {MAX_EMAIL_ACCOUNTS} mailboxes."
            )));
        }
        let deadline = Instant::now() + FIND;
        let imap_host = given(&request.imap_host).map(str::to_lowercase);
        let outgoing = typed_outgoing(&request.outgoing);
        let mut found = if imap_host.is_some() && outgoing.is_some() {
            Candidates::default()
        } else {
            discover(address, &*self.fetch).await
        };
        if imap_host.is_none()
            && let Some(provider) = found
                .provider
                .as_ref()
                .filter(|p| p.rule == Rule::NoPassword)
        {
            return Ok(
                json!({ "ok": false, "error": password_help(Some(provider)), "signIn": provider.hint.value() }),
            );
        }
        if let Some(host) = &imap_host {
            found.imap = on_port(host, request.imap_port, (993, 143));
        } else if let Some(existing) = &existing {
            let rest: Vec<Server> = found
                .imap
                .drain(..)
                .filter(|s| s.host != existing.imap.host || s.port != existing.imap.port)
                .collect();
            found.imap = std::iter::once(existing.imap.clone()).chain(rest).collect();
        }
        let typed_name = given(&request.username);
        let (imap, username, inbox) = match self
            .sign_in(address, password, typed_name, &found, deadline)
            .await
        {
            SignIn::In {
                imap,
                username,
                inbox,
            } => (imap, username, inbox),
            SignIn::Thrown(failed) if failed.code != Code::Password => {
                return Ok(refusal(&failed.message));
            }
            SignIn::Thrown(_) => {
                let mut answer = refusal(&password_help(found.provider.as_ref()));
                if let Some(provider) = &found.provider {
                    answer["signIn"] = provider.hint.value();
                }
                return Ok(answer);
            }
            SignIn::Returned(failed) if failed.code == Code::Refused => {
                return Ok(json!({ "ok": false, "needsServer": true, "error": failed.message }));
            }
            SignIn::Returned(_) => {
                let error = if imap_host.is_some() {
                    "That mail server did not answer over a secure connection. Check its name and port."
                } else {
                    "We couldn't find your mail server. Type its name, which your mail provider's help pages list."
                };
                return Ok(json!({ "ok": false, "needsServer": true, "error": error }));
            }
        };
        let smtp_password = request
            .outgoing
            .smtp_password
            .clone()
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| password.to_owned());
        let typed_smtp_name = given(&request.outgoing.smtp_username);
        let logins: Vec<Login> = sending_names(address, &username, typed_smtp_name)
            .into_iter()
            .map(|username| Login {
                username,
                password: smtp_password.clone(),
            })
            .collect();
        let places = outgoing.unwrap_or_else(|| {
            existing
                .as_ref()
                .and_then(|e| e.smtp.clone())
                .into_iter()
                .chain(found.smtp.iter().cloned())
                .chain(smtp_beside(&imap.host))
                .collect()
        });
        let hint = found.provider.as_ref().map(|p| &p.hint);
        let sending = self
            .find_sending(
                &logins,
                &places,
                request.outgoing.smtp_security.is_some(),
                hint,
            )
            .await;
        let mut account = Account {
            address: address.to_owned(),
            username: username.clone(),
            password: password.to_owned(),
            imap,
            smtp: None,
            smtp_username: None,
            smtp_password: None,
            connected_at: (self.now)(),
            problem: None,
            sending_problem: None,
            smtp_tried: None,
        };
        let sending_answer = match &sending {
            Sending::Works { smtp, login } => {
                account.smtp = Some(smtp.clone());
                own_login(&mut account, login, &username, password);
                json!({ "ok": true })
            }
            Sending::Fails { problem, tried } => {
                let kept = Login {
                    username: typed_smtp_name.map_or_else(|| username.clone(), str::to_owned),
                    password: smtp_password.clone(),
                };
                own_login(&mut account, &kept, &username, password);
                account.sending_problem = Some(problem.clone());
                account.smtp_tried = tried.clone();
                let mut answer = json!({ "ok": false, "problem": problem });
                if let Some(hint) = hint {
                    answer["signIn"] = hint.value();
                }
                answer
            }
        };
        let shown = view(&account);
        self.change(|accounts| {
            accounts.put(account);
            true
        })?;
        Ok(
            json!({ "ok": true, "account": shown, "inbox": inbox_value(&inbox), "sending": sending_answer }),
        )
    }

    /// `checkOutgoing`: sending checked again without signing in to read again. A failed check leaves a working server.
    pub async fn check_outgoing(
        &self,
        address: &str,
        fields: &Outgoing,
    ) -> Result<Value, Unavailable> {
        let Some(account) = self.accounts().get(address).cloned() else {
            return Ok(refusal(&format!("No mailbox {address} is connected.")));
        };
        if let Some(bad) = outgoing_host_problem(fields) {
            return Ok(refusal(bad));
        }
        let password = fields
            .smtp_password
            .clone()
            .filter(|p| !p.is_empty())
            .or_else(|| account.smtp_password.clone())
            .unwrap_or_else(|| account.password.clone());
        let reading = account
            .smtp_username
            .clone()
            .unwrap_or_else(|| account.username.clone());
        let logins: Vec<Login> =
            sending_names(&account.address, &reading, given(&fields.smtp_username))
                .into_iter()
                .map(|username| Login {
                    username,
                    password: password.clone(),
                })
                .collect();
        let typed = typed_outgoing(fields);
        let found = match typed {
            None => Some(discover(&account.address, &*self.fetch).await),
            Some(_) => None,
        };
        let places = typed.unwrap_or_else(|| {
            account
                .smtp
                .clone()
                .into_iter()
                .chain(account.smtp_tried.clone())
                .chain(found.iter().flat_map(|f| f.smtp.iter().cloned()))
                .chain(smtp_beside(&account.imap.host))
                .collect()
        });
        let hint = found
            .as_ref()
            .and_then(|f| f.provider.as_ref())
            .map(|p| &p.hint);
        let sending = self
            .find_sending(&logins, &places, fields.smtp_security.is_some(), hint)
            .await;
        let Some(current) = self
            .accounts()
            .get(address)
            .cloned()
            .filter(|c| c.password == account.password)
        else {
            return Ok(refusal(
                "This mailbox changed while sending was checked. Check again.",
            ));
        };
        let mut next = Account {
            smtp_username: None,
            smtp_password: None,
            sending_problem: None,
            smtp_tried: None,
            ..current.clone()
        };
        match sending {
            Sending::Works { smtp, login } => {
                next.smtp = Some(smtp);
                own_login(&mut next, &login, &current.username, &current.password);
                let shown = view(&next);
                self.change(|accounts| {
                    accounts.put(next);
                    true
                })?;
                Ok(json!({ "ok": true, "account": shown }))
            }
            Sending::Fails { problem, .. }
                if current.smtp.is_some() && current.sending_problem.is_none() =>
            {
                Ok(refusal(&problem))
            }
            Sending::Fails { problem, tried } => {
                next.smtp = None;
                let kept = Login {
                    username: logins[0].username.clone(),
                    password,
                };
                own_login(&mut next, &kept, &current.username, &current.password);
                next.sending_problem = Some(problem.clone());
                next.smtp_tried = tried;
                let shown = view(&next);
                self.change(|accounts| {
                    accounts.put(next);
                    true
                })?;
                Ok(json!({ "ok": false, "error": problem, "account": shown }))
            }
        }
    }

    /// `sendTest`: a short message from a mailbox to itself.
    pub async fn send_test(&self, address: &str) -> Result<Value, Unavailable> {
        let Some(account) = self.accounts().get(address).cloned() else {
            return Ok(refusal(&format!("No mailbox {address} is connected.")));
        };
        if let Some(problem) = sending_problem(&account) {
            return Ok(refusal(&problem));
        }
        let message = Message {
            to: vec![account.address.clone()],
            subject: "OpenMausBot test".into(),
            text: format!(
                "This message is a test from OpenMausBot: sending from {} works.",
                account.address
            ),
        };
        match self.mail.send(&account, &message).await {
            Ok(_) => Ok(json!({ "ok": true })),
            Err(failure) => {
                if let Failure::Sending(error) = &failure
                    && error.fault.lasting()
                {
                    self.change(|accounts| {
                        accounts.mark_sending_problem(&account, &error.message)
                    })?;
                }
                Ok(refusal(failure.message()))
            }
        }
    }

    pub fn disconnect(&self, address: &str) -> Result<Value, Unavailable> {
        self.change(|accounts| accounts.remove(address))?;
        Ok(self.status())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::email::rules::{Outgoing, Security, parse_connect};
    use crate::email::store::tests::account;
    use crate::email::wire::{Fut, Sent};

    type Held = Arc<Mutex<(Accounts, usize)>>;

    struct Memory(Held);

    impl Vault for Memory {
        fn accounts(&mut self) -> Accounts {
            self.0.lock().unwrap().0.clone()
        }
        fn save(&mut self, accounts: &Accounts) -> Result<(), Unavailable> {
            let mut held = self.0.lock().unwrap();
            held.0 = accounts.clone();
            held.1 += 1;
            Ok(())
        }
    }

    /// Takes `fake-pass` at imap.shop.example:993 and smtp.shop.example:465 only; everything else is silent.
    #[derive(Default)]
    struct Fake {
        passwords_sent_to: Mutex<Vec<String>>,
    }

    impl Mail for Fake {
        fn mailbox<'a>(
            &'a self,
            login: &'a Login,
            imap: &'a Server,
        ) -> Fut<'a, Result<Inbox, EmailError>> {
            Box::pin(async move {
                if imap.host != "imap.shop.example" || imap.port != 993 {
                    return Err(EmailError::new(Code::Network, "x"));
                }
                if login.password != "fake-pass" {
                    return Err(EmailError::new(Code::Password, "x"));
                }
                Ok(Inbox {
                    messages: 2,
                    newest: Some(("A <a@b.example>".into(), "Hi".into())),
                })
            })
        }
        fn sending<'a>(
            &'a self,
            login: Option<&'a Login>,
            server: &'a Server,
        ) -> Fut<'a, Result<(), SendingError>> {
            Box::pin(async move {
                if server.host != "smtp.shop.example" || server.port != 465 || !server.secure {
                    return Err(SendingError::new(Fault::NoAnswer, server, None));
                }
                if let Some(login) = login {
                    self.passwords_sent_to
                        .lock()
                        .unwrap()
                        .push(server.host.clone());
                    if login.password != "fake-pass" {
                        return Err(SendingError::new(Fault::Password, server, None));
                    }
                }
                Ok(())
            })
        }
        fn send<'a>(&'a self, _: &'a Account, _: &'a Message) -> Fut<'a, Result<Sent, Failure>> {
            Box::pin(async {
                Err(Failure::Sending(SendingError::new(
                    Fault::Certificate,
                    &Server {
                        host: "smtp.shop.example".into(),
                        port: 465,
                        secure: true,
                    },
                    None,
                )))
            })
        }
    }

    #[derive(Default)]
    struct Web {
        asked: Mutex<Vec<String>>,
    }

    impl Fetch for Web {
        fn text<'a>(&'a self, url: &'a str) -> Fut<'a, Option<String>> {
            Box::pin(async move {
                self.asked.lock().unwrap().push(url.to_owned());
                None
            })
        }
    }

    fn service() -> (Service, Held) {
        let (service, held, _) = service_asking();
        (service, held)
    }

    fn service_asking() -> (Service, Held, Arc<Web>) {
        let held = Arc::new(Mutex::new((Accounts::default(), 0)));
        let web = Arc::new(Web::default());
        let service = Service::at(
            Box::new(Memory(held.clone())),
            Arc::new(Fake::default()),
            web.clone(),
            || 1_700_000_000_000.0,
        );
        (service, held, web)
    }

    #[tokio::test]
    async fn a_mailbox_with_no_typed_server_is_looked_for_in_the_domains_autoconfig_files_first() {
        let (service, held, web) = service_asking();
        let request =
            parse_connect(&json!({ "address": "ann@shop.example", "password": "fake-pass" }))
                .unwrap();
        let answer = service.connect(&request).await.unwrap();
        assert_eq!(answer["ok"], true);
        let mut asked = web.asked.lock().unwrap().clone();
        asked.sort();
        assert_eq!(
            asked,
            [
                "https://autoconfig.shop.example/mail/config-v1.1.xml",
                "https://autoconfig.thunderbird.net/v1.1/shop.example",
                "https://shop.example/.well-known/autoconfig/mail/config-v1.1.xml",
            ]
        );
        assert_eq!(held.lock().unwrap().0.0[0].imap.host, "imap.shop.example");
    }

    #[tokio::test]
    async fn typed_servers_ask_nobody() {
        let (service, _, web) = service_asking();
        let request = parse_connect(&json!({ "address": "ann@shop.example", "password": "fake-pass", "imapHost": "imap.shop.example", "smtpHost": "smtp.shop.example" })).unwrap();
        assert_eq!(service.connect(&request).await.unwrap()["ok"], true);
        assert!(web.asked.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_typed_mailbox_connects_reads_and_finds_its_sending_server() {
        let (service, held) = service();
        let request = parse_connect(&json!({ "address": "ann@shop.example", "password": "fake-pass", "imapHost": "IMAP.shop.example", "smtpHost": "smtp.shop.example" })).unwrap();
        let answer = service.connect(&request).await.unwrap();
        assert_eq!(answer["ok"], true);
        assert_eq!(
            answer["inbox"],
            json!({ "messages": 2, "newest": { "from": "A <a@b.example>", "subject": "Hi" } })
        );
        assert_eq!(answer["sending"], json!({ "ok": true }));
        assert_eq!(answer["account"]["smtpSecurity"], "tls");
        assert!(!answer.to_string().contains("fake-pass"));
        let saved = held.lock().unwrap().0.clone();
        assert_eq!(saved.0[0].username, "ann@shop.example");
        assert_eq!(saved.0[0].smtp_password, None);
    }

    #[tokio::test]
    async fn a_refused_password_goes_nowhere_else_and_nothing_is_saved() {
        let (service, held) = service();
        let request = parse_connect(&json!({ "address": "ann@shop.example", "password": "wrong", "imapHost": "imap.shop.example", "imapPort": 993, "smtpHost": "smtp.shop.example" })).unwrap();
        let answer = service.connect(&request).await.unwrap();
        assert_eq!(
            answer,
            json!({ "ok": false, "error": "The mail server did not accept this address and password. Check them and try again." })
        );
        assert_eq!(held.lock().unwrap().1, 0);
        let silent = parse_connect(&json!({ "address": "ann@shop.example", "password": "fake-pass", "imapHost": "127.0.0.1", "smtpHost": "127.0.0.1" })).unwrap();
        assert_eq!(service.connect(&silent).await.unwrap()["needsServer"], true);
    }

    #[tokio::test]
    async fn a_failed_check_keeps_a_working_server_and_a_lasting_send_failure_is_kept() {
        let (service, held) = service();
        let mut one = account("ann@shop.example");
        one.password = "fake-pass".into();
        held.lock().unwrap().0.put(one);
        let typed = Outgoing {
            smtp_host: Some("127.0.0.1".into()),
            smtp_port: Some(2525),
            smtp_security: Some(Security::Tls),
            ..Outgoing::default()
        };
        let answer = service
            .check_outgoing("ann@shop.example", &typed)
            .await
            .unwrap();
        assert_eq!(
            answer,
            json!({ "ok": false, "error": "127.0.0.1 didn't answer on 2525." })
        );
        assert_eq!(held.lock().unwrap().1, 0);
        let answer = service.send_test("ANN@shop.example").await.unwrap();
        assert_eq!(answer["ok"], false);
        assert!(held.lock().unwrap().0.0[0].sending_problem.is_some());
        assert_eq!(
            service.disconnect("ann@shop.example").unwrap(),
            json!({ "state": "signed-out", "accounts": [] })
        );
    }
}
