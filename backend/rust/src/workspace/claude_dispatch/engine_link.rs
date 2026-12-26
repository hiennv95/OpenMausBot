//! The engine a conversation's turn runs on when it isn't Claude: Codex's app-server, one of the engines that speak ACP,
//! Pi, or a provider's HTTP API. Each is started, asked, stopped and waited for in its own words, and its events come out in one shape.
use omb_backend::{
    acp, chat_api,
    codex::{self, Decision, Respond, SteerOutcome},
    engine::{claude_invocation::Entries, probe_process::RunnerGroup},
};
use serde_json::{Value, json};
use std::{
    future::Future,
    io,
    pin::Pin,
    sync::{Arc, LazyLock, Mutex},
};
use tokio::sync::mpsc;

type Pending<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// The API engines' conversations live in their drivers, so those last as long as the process.
static API: LazyLock<chat_api::Drivers> = LazyLock::new(chat_api::Drivers::default);

/// Drops what deleted conversations sent their API engines.
pub(super) fn forget(threads: &[String]) {
    API.forget(threads);
}

/// What a turn is launched with.
pub(super) enum Launch {
    Codex {
        host: codex::Host,
        config: codex::Config,
    },
    Acp {
        engine: acp::Engine,
        only_replayed_images: bool,
        host: acp::Host,
        config: acp::Config,
    },
    Api {
        engine: chat_api::Engine,
        host: chat_api::Host,
        config: chat_api::Config,
    },
}

impl Launch {
    /// The driver kind its events carry.
    pub(super) fn kind(&self) -> &'static str {
        match self {
            Self::Codex { .. } => "codex",
            Self::Acp { engine, .. } => engine.kind(),
            Self::Api { engine, .. } => engine.kind(),
        }
    }

    pub(super) fn name(&self) -> &'static str {
        match self {
            Self::Codex { .. } => "Codex",
            Self::Acp { engine, .. } => engine.name(),
            Self::Api { engine, .. } => engine.name(),
        }
    }

    pub(super) fn env(&self) -> &Entries<String> {
        match self {
            Self::Codex { host, .. } => &host.env,
            Self::Acp { host, .. } => &host.env,
            Self::Api { host, .. } => &host.env,
        }
    }

    /// Starts the turn `text` describes; its events arrive in order and end with `turn.completed`.
    pub(super) async fn start(
        self,
        text: &str,
        events: mpsc::UnboundedSender<Value>,
        warm: Arc<codex::Warm>,
    ) -> io::Result<Running> {
        match self {
            Self::Codex { host, config } => {
                let turn = codex::Turn::parse(text).map_err(io::Error::other)?;
                let sink: codex::Sink = Arc::new(move |event| {
                    let _ = events.send(event);
                });
                codex::Driver::new(host, config)
                    .keeping(warm)
                    .send_turn(turn, sink)
                    .await
                    .map(Running::Codex)
                    .map_err(io::Error::other)
            }
            Self::Acp {
                engine,
                host,
                config,
                only_replayed_images,
            } => {
                let mut turn = acp::Turn::parse(text).map_err(io::Error::other)?;
                turn.only_replayed_images = only_replayed_images;
                let names = Names(uuid::Uuid::new_v4().simple().to_string());
                let shaper = Mutex::new(names.scoped());
                let sink: acp::Sink = Arc::new(move |event| {
                    let mut shape = shaper.lock().expect("engine events");
                    let _ = events.send(shape(event));
                });
                acp::Driver::new(host, engine, config)
                    .send_turn(turn, sink)
                    .await
                    .map(|handle| Running::Acp(handle, names))
                    .map_err(io::Error::other)
            }
            Self::Api {
                engine,
                host,
                config,
            } => {
                let turn = chat_api::Turn::parse(text).map_err(io::Error::other)?;
                let names = Names(uuid::Uuid::new_v4().simple().to_string());
                let shaper = Mutex::new(names.scoped());
                let sink: chat_api::Sink = Arc::new(move |event| {
                    let mut shape = shaper.lock().expect("engine events");
                    let _ = events.send(shape(event));
                });
                API.driver(host, engine, config)
                    .send_turn(turn, sink)
                    .await
                    .map(|handle| Running::Api(handle, names))
                    .map_err(io::Error::other)
            }
        }
    }
}

/// An ACP driver numbers its requests from one in every turn and names no reply, but a card and a row are found by
/// their id for as long as the conversation lives: both get this turn's own.
#[derive(Clone)]
pub(super) struct Names(String);

impl Names {
    fn request(&self, id: &str) -> String {
        format!("{id}-{}", self.0)
    }

    fn driver_request<'a>(&self, id: &'a str) -> &'a str {
        id.strip_suffix(self.0.as_str())
            .and_then(|id| id.strip_suffix('-'))
            .unwrap_or(id)
    }

    fn scoped(&self) -> impl FnMut(Value) -> Value + Send + 'static + use<> {
        let names = self.clone();
        let mut replies = 0usize;
        move |mut event| {
            if let Some(id) = event["requestId"].as_str() {
                event["requestId"] = json!(names.request(id));
            }
            let reply = (event["type"] == "content.delta" || event["type"] == "item.completed")
                && (event["streamKind"] == "assistant_text"
                    || event["itemType"] == "assistant_text");
            if reply && event["itemId"].is_null() {
                event["itemId"] = json!(format!("reply-{replies}"));
                if event["type"] == "item.completed" {
                    replies += 1;
                }
            }
            if event["itemType"] == "assistant_image" {
                let notice = json!({
                    "type": "runtime.notice",
                    "eventId": event["eventId"], "provider": event["provider"],
                    "threadId": event["threadId"], "turnId": event["turnId"],
                    "createdAt": event["createdAt"],
                    "message": "The engine drew a picture, which this server can't keep yet.",
                });
                return notice;
            }
            event
        }
    }
}

pub(super) enum Running {
    Codex(codex::Handle),
    Acp(acp::Handle, Names),
    Api(chat_api::Handle, Names),
}

impl Running {
    pub(super) fn leader(&self) -> Option<RunnerGroup> {
        let pid = match self {
            Self::Codex(handle) => handle.pid(),
            Self::Acp(handle, _) => handle.pid(),
            Self::Api(..) => None,
        }?;
        RunnerGroup::leader(pid as i32)
    }

    pub(super) fn interrupt(&self) -> Pending<()> {
        match self {
            Self::Codex(handle) => Box::pin(handle.interrupt()),
            Self::Acp(handle, _) => Box::pin(handle.interrupt()),
            Self::Api(handle, _) => Box::pin(handle.interrupt()),
        }
    }

    pub(super) fn respond(
        &self,
        request: &str,
        decision: Decision,
        message: Option<&str>,
    ) -> Pending<Respond> {
        match self {
            Self::Codex(handle) => Box::pin(handle.respond(request, decision, message)),
            Self::Acp(handle, names) => {
                Box::pin(handle.respond(names.driver_request(request), decision, message))
            }
            Self::Api(handle, names) => {
                Box::pin(handle.respond(names.driver_request(request), decision, message))
            }
        }
    }

    /// Codex and the API engines take words into a running turn; for any other engine the message waits its turn.
    pub(super) async fn steer(&self, prompt: &str) -> SteerOutcome {
        match self {
            Self::Codex(handle) => handle.steer(prompt).await,
            Self::Acp(..) => SteerOutcome::Refused,
            Self::Api(handle, _) => handle.steer(prompt).await,
        }
    }

    pub(super) async fn join(self) {
        match self {
            Self::Codex(handle) => handle.join().await,
            Self::Acp(handle, _) => handle.join().await,
            Self::Api(handle, _) => handle.join().await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_later_turns_first_card_is_not_the_earlier_ones() {
        let (first, second) = (Names("a1".into()), Names("b2".into()));
        assert_ne!(first.request("acp-t-1"), second.request("acp-t-1"));
        assert_eq!(first.driver_request(&first.request("acp-t-1")), "acp-t-1");
        assert_eq!(
            first.driver_request(&second.request("acp-t-1")),
            "acp-t-1-b2"
        );
    }

    #[test]
    fn a_replys_pieces_share_its_id_and_the_next_reply_has_another() {
        let mut scoped = Names("n".into()).scoped();
        let mut id = |event: Value| scoped(event)["itemId"].clone();
        let delta = json!({ "type": "content.delta", "streamKind": "assistant_text" });
        let done = json!({ "type": "item.completed", "itemType": "assistant_text" });
        assert_eq!(id(delta.clone()), "reply-0");
        assert_eq!(id(done.clone()), "reply-0");
        assert_eq!(id(delta), "reply-1");
        let thought = json!({ "type": "content.delta", "streamKind": "reasoning_text" });
        assert!(id(thought).is_null());
        let tool = json!({ "type": "item.completed", "itemType": "tool", "itemId": "call-1" });
        assert_eq!(id(tool), "call-1");
        assert_eq!(id(done), "reply-1");
    }

    #[test]
    fn a_picture_leaves_a_line_and_not_its_bytes() {
        let mut scoped = Names("n".into()).scoped();
        let shown = scoped(
            json!({ "type": "item.completed", "itemType": "assistant_image", "data": "AAAA" }),
        );
        assert_eq!(shown["type"], "runtime.notice");
        assert!(!shown.to_string().contains("AAAA"));
    }
}
