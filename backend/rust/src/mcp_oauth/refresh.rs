//! One refresh of a sign-in's access token (pinned Node server/mcp-oauth-refresh.ts), and what became of the refresh
//! token it presented. A server that replaces the token on every use revokes the whole grant when it sees one of them a
//! second time, so a token it may have replaced is spent for good; the one Google sign-in's own endpoint keeps it.
use super::form::{Answer, ClientAuth, Failed, tokens_from};
use super::{Client, GOOGLE_ACCOUNT_KEY, Record, State, now_ms};
use std::future::Future;
use std::io;

pub const REFRESH_IN_FLIGHT_MS: f64 = 60_000.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Refreshed,
    Rejected,
    Expired,
    Unreachable,
}

impl Outcome {
    pub fn word(self) -> &'static str {
        match self {
            Outcome::Refreshed => "refreshed",
            Outcome::Rejected => "rejected",
            Outcome::Expired => "expired",
            Outcome::Unreachable => "unreachable",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Policy {
    Replaces,
    Keeps,
}

/// `refreshTokenPolicy`: MausBot's sign-in relay is not reached from this backend, so only the Google key keeps.
pub fn policy(name: &str) -> Policy {
    if name == GOOGLE_ACCOUNT_KEY {
        Policy::Keeps
    } else {
        Policy::Replaces
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sent {
    Present,
    Wait,
    End,
}

pub fn sent_token_state(policy: Policy, sent_at: Option<f64>, now: f64) -> Sent {
    match policy {
        Policy::Replaces => Sent::End,
        Policy::Keeps if sent_at.is_some_and(|at| now - at < REFRESH_IN_FLIGHT_MS) => Sent::Wait,
        Policy::Keeps => Sent::Present,
    }
}

/// The store a refresh reads through. Every call reads the file again, as Node's store does.
pub trait SignIns {
    fn get(&self, name: &str, url: &str) -> io::Result<Option<Record>>;
    fn put(&self, name: &str, record: &Record) -> io::Result<()>;
    fn spent_refresh(&self, name: &str) -> io::Result<Option<String>>;
    fn spent_at(&self, name: &str) -> io::Result<Option<f64>>;
    fn mark_spent(&self, name: &str, token: &str, at: f64) -> io::Result<()>;
    fn clear_spent(&self, name: &str, token: &str) -> io::Result<()>;
}

#[derive(Debug, PartialEq)]
pub struct Renewed {
    pub token: Option<String>,
    pub outcome: Option<Outcome>,
}

fn renewed(token: Option<String>, outcome: Option<Outcome>) -> io::Result<Renewed> {
    Ok(Renewed { token, outcome })
}

/// `renewSignIn` for a record whose state is signed-in with tokens. `resource`: the RFC 8707 field when the sign-in names one.
pub async fn renew<S, P, F>(
    store: &S,
    name: &str,
    record: &Record,
    forced: bool,
    client: Client,
    resource: Option<&str>,
    post: P,
) -> io::Result<Renewed>
where
    S: SignIns,
    P: FnOnce(String, Vec<(String, String)>, ClientAuth) -> F,
    F: Future<Output = Result<Answer, Failed>>,
{
    let Some(tokens) = record.tokens.as_ref() else {
        return renewed(None, None);
    };
    let still_valid = |now: f64| !forced && tokens.expires_at.is_some_and(|at| at > now);
    let valid_token = |now: f64| still_valid(now).then(|| tokens.access.clone());
    let client = match client {
        Client::Auth(client) => Some(client),
        Client::Missing => None,
        Client::Unsupported => return renewed(valid_token(now_ms()), None),
    };
    let (Some(refresh), Some(endpoint), Some(client)) = (
        tokens.refresh.clone(),
        record.token_endpoint.clone(),
        client,
    ) else {
        if still_valid(now_ms()) {
            return renewed(Some(tokens.access.clone()), None);
        }
        mark_needs(store, name, &record.url)?;
        return renewed(None, Some(Outcome::Expired));
    };
    let policy = policy(name);
    if let Some(sent_before) = store.spent_refresh(name)?
        && sent_before == refresh
    {
        match sent_token_state(policy, store.spent_at(name)?, now_ms()) {
            Sent::End => {
                mark_needs(store, name, &record.url)?;
                return renewed(None, Some(Outcome::Expired));
            }
            Sent::Wait => return renewed(valid_token(now_ms()), Some(Outcome::Unreachable)),
            Sent::Present => store.clear_spent(name, &sent_before)?,
        }
    }
    store.mark_spent(name, &refresh, now_ms())?;
    let mut form = vec![
        ("grant_type".to_owned(), "refresh_token".to_owned()),
        ("refresh_token".to_owned(), refresh.clone()),
    ];
    if let Some(resource) = resource {
        form.push(("resource".to_owned(), resource.to_owned()));
    }
    let answer = match post(endpoint, form, client).await {
        Ok(answer) => answer,
        Err(failed) => {
            if failed == Failed::NeverSent {
                store.clear_spent(name, &refresh)?;
            }
            if !same(store, name, record)? {
                return renewed(None, None);
            }
            return renewed(valid_token(now_ms()), Some(Outcome::Unreachable));
        }
    };
    if !same(store, name, record)? {
        return renewed(None, None);
    }
    if answer.ok() && (answer.too_large || answer.unreadable) {
        if answer.too_large && policy == Policy::Keeps {
            store.clear_spent(name, &refresh)?;
        }
        return renewed(valid_token(now_ms()), Some(Outcome::Unreachable));
    }
    let next = if answer.ok() {
        tokens_from(&answer.body, Some(tokens), name == GOOGLE_ACCOUNT_KEY)
    } else {
        None
    };
    let Some(next) = next else {
        let dead = matches!(answer.status, 400 | 401)
            && matches!(answer.error(), Some("invalid_grant" | "invalid_client"));
        if !dead {
            store.clear_spent(name, &refresh)?;
            return renewed(valid_token(now_ms()), Some(Outcome::Unreachable));
        }
        mark_needs(store, name, &record.url)?;
        return renewed(None, Some(Outcome::Rejected));
    };
    if next.refresh.as_deref() == Some(refresh.as_str()) {
        store.clear_spent(name, &refresh)?;
    }
    let refused = store
        .get(name, &record.url)?
        .is_some_and(|current| current.refused);
    let access = next.access.clone();
    store.put(
        name,
        &Record {
            refused,
            state: State::SignedIn,
            tokens: Some(next),
            ..record.clone()
        },
    )?;
    renewed(Some(access), Some(Outcome::Refreshed))
}

/// `markNeedsSignIn`: the record stored now, without its tokens.
pub fn mark_needs<S: SignIns>(store: &S, name: &str, url: &str) -> io::Result<()> {
    let next = match store.get(name, url)? {
        Some(current) => current.signed_out(url),
        None => Record::needs_sign_in(url),
    };
    store.put(name, &next)
}

fn same<S: SignIns>(store: &S, name: &str, record: &Record) -> io::Result<bool> {
    Ok(store
        .get(name, &record.url)?
        .is_some_and(|stored| stored.same_sign_in(record)))
}

#[cfg(test)]
mod tests {
    use super::super::form::Method;
    use super::super::{Document, Tokens};
    use super::*;
    use serde_json::{Map, Value, json};
    use std::cell::RefCell;

    #[derive(Default)]
    struct Memory(RefCell<Document>);

    impl SignIns for Memory {
        fn get(&self, name: &str, url: &str) -> io::Result<Option<Record>> {
            Ok(self.0.borrow().get(name, url).cloned())
        }
        fn put(&self, name: &str, record: &Record) -> io::Result<()> {
            self.0.borrow_mut().servers.insert(name, record.clone());
            Ok(())
        }
        fn spent_refresh(&self, name: &str) -> io::Result<Option<String>> {
            Ok(self.0.borrow().spent_refresh.get(name).cloned())
        }
        fn spent_at(&self, name: &str) -> io::Result<Option<f64>> {
            Ok(self.0.borrow().spent_at.get(name).copied())
        }
        fn mark_spent(&self, name: &str, token: &str, at: f64) -> io::Result<()> {
            self.0.borrow_mut().mark_spent(name, token, at);
            Ok(())
        }
        fn clear_spent(&self, name: &str, token: &str) -> io::Result<()> {
            self.0.borrow_mut().clear_spent(name, token);
            Ok(())
        }
    }

    fn signed_in(expires_at: Option<f64>) -> Record {
        Record {
            state: State::SignedIn,
            client_id: Some("c".into()),
            token_endpoint: Some("http://127.0.0.1:1/token".into()),
            tokens: Some(Tokens {
                access: "a1".into(),
                refresh: Some("r1".into()),
                expires_at,
                scope: None,
            }),
            ..Record::needs_sign_in("http://127.0.0.1:2/mcp")
        }
    }

    fn client() -> Client {
        Client::Auth(ClientAuth {
            id: "c".into(),
            secret: None,
            method: Method::None,
        })
    }

    fn answer(status: u16, body: Value) -> Result<Answer, Failed> {
        Ok(Answer {
            status,
            body: body.as_object().cloned().unwrap_or_else(Map::new),
            retry_after: None,
            too_large: false,
            unreadable: false,
        })
    }

    async fn run(store: &Memory, record: &Record, reply: Result<Answer, Failed>) -> Renewed {
        store.put("s", record).unwrap();
        renew(store, "s", record, false, client(), None, |_, form, _| {
            assert_eq!(form[1], ("refresh_token".to_owned(), "r1".to_owned()));
            async move { reply }
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn a_new_token_is_kept_and_the_rotated_one_stays_spent() {
        let store = Memory::default();
        let record = signed_in(Some(0.0));
        let done = run(
            &store,
            &record,
            answer(
                200,
                json!({ "access_token": "a2", "refresh_token": "r2", "expires_in": 3600 }),
            ),
        )
        .await;
        assert_eq!(
            done,
            Renewed {
                token: Some("a2".into()),
                outcome: Some(Outcome::Refreshed)
            }
        );
        let kept = store.get("s", &record.url).unwrap().unwrap();
        assert_eq!(kept.tokens.unwrap().refresh.as_deref(), Some("r2"));
        assert_eq!(store.spent_refresh("s").unwrap().as_deref(), Some("r1"));
    }

    #[tokio::test]
    async fn a_kept_refresh_token_is_no_longer_spent() {
        let store = Memory::default();
        let done = run(
            &store,
            &signed_in(Some(0.0)),
            answer(200, json!({ "access_token": "a2" })),
        )
        .await;
        assert_eq!(done.outcome, Some(Outcome::Refreshed));
        assert_eq!(store.spent_refresh("s").unwrap(), None);
    }

    #[tokio::test]
    async fn invalid_grant_ends_the_sign_in() {
        let store = Memory::default();
        let record = signed_in(Some(0.0));
        let done = run(
            &store,
            &record,
            answer(400, json!({ "error": "invalid_grant" })),
        )
        .await;
        assert_eq!(
            done,
            Renewed {
                token: None,
                outcome: Some(Outcome::Rejected)
            }
        );
        let kept = store.get("s", &record.url).unwrap().unwrap();
        assert_eq!((kept.state, kept.tokens), (State::NeedsSignIn, None));
    }

    #[tokio::test]
    async fn a_busy_server_leaves_the_token_presentable() {
        let store = Memory::default();
        let future = now_ms() + 600_000.0;
        let done = run(&store, &signed_in(Some(future)), answer(503, json!({}))).await;
        assert_eq!(
            done,
            Renewed {
                token: Some("a1".into()),
                outcome: Some(Outcome::Unreachable)
            }
        );
        assert_eq!(store.spent_refresh("s").unwrap(), None);
    }

    #[tokio::test]
    async fn a_lost_answer_keeps_the_token_spent_and_the_next_try_ends_it() {
        let store = Memory::default();
        let record = signed_in(Some(0.0));
        let done = run(&store, &record, Err(Failed::Lost)).await;
        assert_eq!(
            done,
            Renewed {
                token: None,
                outcome: Some(Outcome::Unreachable)
            }
        );
        assert_eq!(store.spent_refresh("s").unwrap().as_deref(), Some("r1"));
        let again = renew(
            &store,
            "s",
            &record,
            false,
            client(),
            None,
            |_, _, _| async { panic!("a spent token is never sent again") },
        )
        .await
        .unwrap();
        assert_eq!(
            again,
            Renewed {
                token: None,
                outcome: Some(Outcome::Expired)
            }
        );
    }

    #[tokio::test]
    async fn a_connection_that_never_opened_presented_nothing() {
        let store = Memory::default();
        run(&store, &signed_in(Some(0.0)), Err(Failed::NeverSent)).await;
        assert_eq!(store.spent_refresh("s").unwrap(), None);
    }

    #[tokio::test]
    async fn nothing_to_refresh_with_ends_an_expired_sign_in() {
        let store = Memory::default();
        let mut record = signed_in(Some(0.0));
        record.tokens.as_mut().unwrap().refresh = None;
        store.put("s", &record).unwrap();
        let done = renew(
            &store,
            "s",
            &record,
            false,
            client(),
            None,
            |_, _, _| async { panic!("nothing to send") },
        )
        .await
        .unwrap();
        assert_eq!(
            done,
            Renewed {
                token: None,
                outcome: Some(Outcome::Expired)
            }
        );
    }

    #[tokio::test]
    async fn a_vault_secret_changes_nothing() {
        let store = Memory::default();
        let record = signed_in(Some(0.0));
        store.put("s", &record).unwrap();
        let done = renew(
            &store,
            "s",
            &record,
            false,
            Client::Unsupported,
            None,
            |_, _, _| async { panic!("nothing to send") },
        )
        .await
        .unwrap();
        assert_eq!(
            done,
            Renewed {
                token: None,
                outcome: None
            }
        );
        assert_eq!(store.get("s", &record.url).unwrap(), Some(record));
    }
}
