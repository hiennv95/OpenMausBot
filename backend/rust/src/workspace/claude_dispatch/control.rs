use super::RunningTurn;
use super::asks::Vote;
use std::{
    collections::{HashMap, hash_map::Entry},
    sync::{Arc, Mutex},
};
use tokio::sync::{mpsc, oneshot, watch};

#[derive(Default)]
pub(super) struct ActiveTurns {
    turns: Mutex<HashMap<String, Running>>,
    deleting: Mutex<std::collections::HashSet<String>>,
}

struct Running {
    bot: String,
    turn: String,
    cancel: Option<oneshot::Sender<()>>,
    steer: mpsc::Sender<super::steer::SteerRequest>,
    owner: Option<Arc<RunningTurn>>,
    settled: watch::Sender<Option<bool>>,
    asks: HashMap<String, OpenAsk>,
}

struct OpenAsk {
    /// The request carries a command the answer may save.
    rememberable: bool,
    /// Takes an answer in words, and no allow or deny.
    question: bool,
    /// A question that may also be declined.
    declinable: bool,
    vote: oneshot::Sender<Vote>,
}

pub(super) enum Answered {
    Sent,
    NotOpen,
}

pub(super) struct ActiveTurn {
    registry: Arc<ActiveTurns>,
    thread: Option<String>,
}

impl ActiveTurns {
    pub(super) fn register(
        self: &Arc<Self>,
        bot: &str,
        thread: &str,
        turn: &str,
    ) -> Option<(
        ActiveTurn,
        oneshot::Receiver<()>,
        mpsc::Receiver<super::steer::SteerRequest>,
    )> {
        let deleting = self.deleting.lock().expect("deleting bots lock");
        if deleting.contains(bot) {
            return None;
        }
        let mut turns = self.turns.lock().expect("active Claude turns lock");
        let Entry::Vacant(entry) = turns.entry(thread.to_owned()) else {
            return None;
        };
        let (cancel, stopped) = oneshot::channel();
        let (steer, steering) = mpsc::channel(1);
        let (settled, _) = watch::channel(None);
        entry.insert(Running {
            bot: bot.to_owned(),
            turn: turn.to_owned(),
            cancel: Some(cancel),
            steer,
            owner: None,
            settled,
            asks: HashMap::new(),
        });
        Some((
            ActiveTurn {
                registry: self.clone(),
                thread: Some(thread.to_owned()),
            },
            stopped,
            steering,
        ))
    }

    pub(super) fn engaged(&self, thread: &str) -> bool {
        self.turns
            .lock()
            .expect("active Claude turns lock")
            .contains_key(thread)
    }

    pub(super) fn steer_sender(
        &self,
        bot: &str,
        thread: &str,
    ) -> Option<mpsc::Sender<super::steer::SteerRequest>> {
        let turns = self.turns.lock().expect("active Claude turns lock");
        let active = turns.get(thread)?;
        (active.bot == bot && active.cancel.is_some()).then(|| active.steer.clone())
    }

    pub(super) fn stopping(&self, bot: &str, thread: &str) -> bool {
        let deleting = self.deleting.lock().expect("deleting bots lock");
        let turns = self.turns.lock().expect("active Claude turns lock");
        !deleting.contains(bot)
            && turns
                .get(thread)
                .is_some_and(|active| active.bot == bot && active.cancel.is_none())
    }

    pub(super) fn owner(&self, bot: &str, thread: &str) -> Option<Arc<RunningTurn>> {
        let turns = self.turns.lock().expect("active Claude turns lock");
        let active = turns.get(thread)?;
        if active.bot != bot {
            return None;
        }
        active.owner.clone()
    }

    pub(super) fn open_ask(
        &self,
        thread: &str,
        request_id: &str,
        rememberable: bool,
        (question, declinable): (bool, bool),
    ) -> Option<oneshot::Receiver<Vote>> {
        let mut turns = self.turns.lock().expect("active Claude turns lock");
        let active = turns.get_mut(thread)?;
        active.cancel.as_ref()?;
        let (vote, votes) = oneshot::channel();
        active.asks.insert(
            request_id.to_owned(),
            OpenAsk {
                rememberable,
                question,
                declinable,
                vote,
            },
        );
        Some(votes)
    }

    pub(super) fn has_ask(&self, thread: &str, request_id: &str) -> bool {
        let turns = self.turns.lock().expect("active Claude turns lock");
        turns
            .get(thread)
            .is_some_and(|active| active.asks.contains_key(request_id))
    }

    pub(super) fn close_ask(&self, thread: &str, request_id: &str) {
        let mut turns = self.turns.lock().expect("active Claude turns lock");
        if let Some(active) = turns.get_mut(thread) {
            active.asks.remove(request_id);
        }
    }

    pub(super) fn rememberable(&self, thread: &str, request_id: &str) -> bool {
        let turns = self.turns.lock().expect("active Claude turns lock");
        turns
            .get(thread)
            .and_then(|active| active.asks.get(request_id))
            .is_some_and(|ask| ask.rememberable)
    }

    pub(super) fn asks_question(&self, thread: &str, request_id: &str) -> bool {
        let turns = self.turns.lock().expect("active Claude turns lock");
        turns
            .get(thread)
            .and_then(|active| active.asks.get(request_id))
            .is_some_and(|ask| ask.question)
    }

    pub(super) fn answer(&self, bot: &str, thread: &str, request_id: &str, vote: Vote) -> Answered {
        let mut turns = self.turns.lock().expect("active Claude turns lock");
        let Some(active) = turns.get_mut(thread).filter(|active| {
            active.bot == bot
                && active.cancel.is_some()
                && active.asks.get(request_id).is_some_and(|ask| {
                    ask.question == vote.words || (ask.declinable && !vote.allow)
                })
        }) else {
            return Answered::NotOpen;
        };
        let ask = active.asks.remove(request_id).expect("matched open ask");
        match ask.vote.send(vote) {
            Ok(()) => Answered::Sent,
            Err(_) => Answered::NotOpen,
        }
    }

    pub(super) fn stop(
        &self,
        bot: &str,
        thread: &str,
        turn: Option<&str>,
    ) -> Option<watch::Receiver<Option<bool>>> {
        let mut turns = self.turns.lock().expect("active Claude turns lock");
        let active = turns.get_mut(thread)?;
        if active.bot != bot || turn.is_some_and(|id| active.turn != id) {
            return None;
        }
        let settled = active.settled.subscribe();
        if let Some(cancel) = active.cancel.take() {
            let _ = cancel.send(());
        }
        Some(settled)
    }

    pub(super) fn delete_bot(&self, bot: &str) {
        let mut deleting = self.deleting.lock().expect("deleting bots lock");
        deleting.insert(bot.to_owned());
    }

    pub(super) fn bot_threads(&self, bot: &str) -> Vec<String> {
        let turns = self.turns.lock().expect("active Claude turns lock");
        turns
            .iter()
            .filter(|(_, active)| active.bot == bot)
            .map(|(thread, _)| thread.clone())
            .collect()
    }

    pub(super) fn deleted(&self, bot: &str) {
        self.deleting
            .lock()
            .expect("deleting bots lock")
            .remove(bot);
    }
}

impl ActiveTurn {
    pub(super) fn bind(&self, owner: Arc<RunningTurn>) {
        let mut turns = self
            .registry
            .turns
            .lock()
            .expect("active Claude turns lock");
        let active = turns
            .get_mut(&owner.target.thread)
            .expect("registered Claude turn");
        active.owner = Some(owner);
    }

    pub(super) fn stop_requested(&self) -> bool {
        let turns = self
            .registry
            .turns
            .lock()
            .expect("active Claude turns lock");
        let thread = self.thread.as_ref().expect("registered Claude thread");
        turns
            .get(thread)
            .expect("registered Claude turn")
            .cancel
            .is_none()
    }

    pub(super) fn finish(mut self, success: bool) {
        self.settle(success);
    }

    fn settle(&mut self, success: bool) {
        let Some(thread) = self.thread.take() else {
            return;
        };
        let mut turns = self
            .registry
            .turns
            .lock()
            .expect("active Claude turns lock");
        let active = turns.remove(&thread).expect("registered Claude turn");
        active.settled.send_replace(Some(success));
    }
}

impl Drop for ActiveTurn {
    fn drop(&mut self) {
        self.settle(false);
    }
}

pub(super) async fn confirmed_stop(mut settled: watch::Receiver<Option<bool>>) -> bool {
    settled
        .wait_for(Option::is_some)
        .await
        .is_ok_and(|result| *result == Some(true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stop_waits_for_exact_turn_and_leaves_other_threads_running() {
        let turns = Arc::new(ActiveTurns::default());
        let (active, mut stopped, _) = turns.register("bot", "thread", "turn").unwrap();
        let (other, mut other_stopped, _) = turns.register("bot", "other", "other-turn").unwrap();
        assert!(turns.register("different", "thread", "duplicate").is_none());
        assert!(turns.stop("different", "thread", Some("turn")).is_none());
        assert!(turns.stop("bot", "thread", Some("stale")).is_none());
        assert_eq!(stopped.try_recv(), Err(oneshot::error::TryRecvError::Empty));

        let first = turns.stop("bot", "thread", Some("turn")).unwrap();
        let retry = turns.stop("bot", "thread", Some("turn")).unwrap();
        stopped.await.unwrap();
        assert_eq!(*first.borrow(), None);
        assert_eq!(*retry.borrow(), None);
        assert_eq!(
            other_stopped.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        );
        active.finish(true);
        assert!(confirmed_stop(first).await);
        assert!(confirmed_stop(retry).await);

        let (_next, mut next_stopped, _) = turns.register("bot", "thread", "next").unwrap();
        assert!(turns.stop("bot", "thread", Some("turn")).is_none());
        assert_eq!(
            next_stopped.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        );
        other.finish(true);
    }

    #[tokio::test]
    async fn dropped_guard_reports_failed_settlement_and_releases_thread() {
        let turns = Arc::new(ActiveTurns::default());
        let (active, _stopped, _) = turns.register("bot", "thread", "turn").unwrap();
        let settlement = turns.stop("bot", "thread", None).unwrap();
        drop(active);
        assert!(!confirmed_stop(settlement).await);
        assert!(turns.register("bot", "thread", "next").is_some());
    }
}
