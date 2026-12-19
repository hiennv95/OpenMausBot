use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use subtle::ConstantTimeEq;

/// Only a backstop for a turn whose end was never seen: a settled turn revokes its records at once.
pub const ORPHAN_LIFETIME: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// Live records across every thread; minting past it is refused rather than growing without bound.
pub const MAX_CAPABILITIES: usize = 4_096;
/// How long after its turn ends a background `PostToolUse` may still deliver that turn's full tool output.
pub const LATE_TOOL_RESULT_WINDOW: Duration = Duration::from_secs(60);
const ENDED_TURN_GENERATION: &str = "ended-turn";

/// The service an internal capability opens. Each internal route accepts exactly one kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Agents,
    Hooks,
    Data,
    Phone,
    Device,
    Browser,
    Computer,
    Email,
    Connectors,
    Lent,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Kind::Agents => "agents",
            Kind::Hooks => "hooks",
            Kind::Data => "data",
            Kind::Phone => "phone",
            Kind::Device => "device",
            Kind::Browser => "browser",
            Kind::Computer => "computer",
            Kind::Email => "email",
            Kind::Connectors => "connectors",
            Kind::Lent => "lent",
        }
    }
}

/// A turn-scoped grant behind an opaque bearer. Security invariant: the bot, thread and kind are read from this record
/// on every call, never from what the caller sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capability {
    pub bot_id: String,
    pub thread_id: String,
    pub generation: String,
    pub kind: Kind,
    orphan_expires_at: Instant,
}

#[derive(Debug, PartialEq, Eq)]
pub enum MintError {
    InactiveTurn,
    Full,
}

struct LateTurn {
    bot_id: String,
    thread_id: String,
    token: String,
    tool_use_ids: Vec<String>,
    until: Instant,
}

#[derive(Default)]
struct State {
    phone_owner: Option<(String, String)>,
    late: Vec<LateTurn>,
    active_generation: HashMap<String, String>,
    records: HashMap<String, Capability>,
    /// One bearer per thread, bot and kind, so an engine process kept warm between turns keeps its launch environment.
    bearers: HashMap<(String, String, Kind), String>,
}

#[derive(Default)]
pub struct Capabilities {
    state: Mutex<State>,
}

impl Capabilities {
    pub(super) fn claim_phone(&self, capability: &Capability) -> Option<bool> {
        let mut state = self.lock();
        if capability.kind != Kind::Phone
            || !is_active(&state.active_generation, capability, Instant::now())
        {
            return None;
        }
        let owner = (capability.thread_id.clone(), capability.generation.clone());
        if state
            .phone_owner
            .as_ref()
            .is_some_and(|held| held != &owner)
        {
            return Some(false);
        }
        state.phone_owner = Some(owner);
        Some(true)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Starts a turn on `thread_id`, revoking every record of the turn before it.
    pub fn begin_turn(&self, thread_id: &str) -> String {
        let generation = uuid::Uuid::new_v4().to_string();
        let mut state = self.lock();
        if let Some(previous) = state.active_generation.get(thread_id).cloned() {
            revoke(&mut state, thread_id, &previous);
        }
        state
            .active_generation
            .insert(thread_id.to_owned(), generation.clone());
        generation
    }

    pub fn end_turn(&self, thread_id: &str, generation: &str) {
        revoke(&mut self.lock(), thread_id, generation);
    }

    /// Retires the thread's bearers too, so nothing that still holds one is honoured again.
    pub fn forget_thread(&self, thread_id: &str) {
        let mut state = self.lock();
        if let Some(generation) = state.active_generation.get(thread_id).cloned() {
            revoke(&mut state, thread_id, &generation);
        }
        state
            .records
            .retain(|_, record| record.thread_id != thread_id);
        state
            .bearers
            .retain(|(thread, _, _), _| thread != thread_id);
        state.late.retain(|turn| turn.thread_id != thread_id);
    }

    /// At a turn's end, under its hooks bearer: the tool calls whose full output was not saved yet.
    pub fn remember_late_tool_results(
        &self,
        bot_id: &str,
        thread_id: &str,
        hooks_token: &str,
        tool_use_ids: Vec<String>,
    ) {
        let mut state = self.lock();
        let now = Instant::now();
        state
            .late
            .retain(|turn| turn.until > now && !turn.tool_use_ids.is_empty());
        if tool_use_ids.is_empty() || state.late.len() >= MAX_CAPABILITIES {
            return;
        }
        state.late.push(LateTurn {
            bot_id: bot_id.to_owned(),
            thread_id: thread_id.to_owned(),
            token: hooks_token.to_owned(),
            tool_use_ids,
            until: now + LATE_TOOL_RESULT_WINDOW,
        });
    }

    /// Security invariant: an ended turn's hooks bearer is a capability that is never active, so only the hook route
    /// takes it, and only within the window after its turn with tool output still unsaved.
    pub fn ended_turn_hooks(&self, header: Option<&[u8]>) -> Option<Capability> {
        let got = header.unwrap_or_default();
        let now = Instant::now();
        let mut state = self.lock();
        state
            .late
            .retain(|turn| turn.until > now && !turn.tool_use_ids.is_empty());
        state.late.iter().find_map(|turn| {
            presents(got, &turn.token).then(|| Capability {
                bot_id: turn.bot_id.clone(),
                thread_id: turn.thread_id.clone(),
                generation: ENDED_TURN_GENERATION.to_owned(),
                kind: Kind::Hooks,
                orphan_expires_at: now,
            })
        })
    }

    pub fn mint(
        &self,
        bot_id: &str,
        thread_id: &str,
        generation: &str,
        kind: Kind,
    ) -> Result<String, MintError> {
        self.mint_until(
            bot_id,
            thread_id,
            generation,
            kind,
            Instant::now() + ORPHAN_LIFETIME,
        )
    }

    /// Writes the turn's hook token to `path` in a folder of its own (mode 0700): a turn renames a new token over the
    /// file, so a sandbox can keep the folder read-only without holding a stale copy.
    #[cfg(unix)]
    pub fn write_turn_hook_token(
        &self,
        bot_id: &str,
        thread_id: &str,
        generation: &str,
        path: &std::path::Path,
    ) -> std::io::Result<()> {
        use std::io::{self, Write};
        use std::os::unix::fs::DirBuilderExt;

        let token = self
            .mint(bot_id, thread_id, generation, Kind::Hooks)
            .map_err(|_| io::Error::other("could not issue Claude hook capability"))?;
        let folder = path
            .parent()
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(folder)?;
        let mut staged = tempfile::NamedTempFile::new_in(folder)?;
        staged.write_all(token.as_bytes())?;
        staged.persist(path)?;
        Ok(())
    }

    fn mint_until(
        &self,
        bot_id: &str,
        thread_id: &str,
        generation: &str,
        kind: Kind,
        orphan_expires_at: Instant,
    ) -> Result<String, MintError> {
        let mut state = self.lock();
        if state.active_generation.get(thread_id).map(String::as_str) != Some(generation) {
            return Err(MintError::InactiveTurn);
        }
        let key = (thread_id.to_owned(), bot_id.to_owned(), kind);
        let token = match state.bearers.get(&key) {
            Some(token) => token.clone(),
            None => {
                if state.bearers.len() >= MAX_CAPABILITIES {
                    return Err(MintError::Full);
                }
                let token = random_token();
                state.bearers.insert(key, token.clone());
                token
            }
        };
        if state
            .records
            .get(&token)
            .map(|record| record.generation.as_str())
            != Some(generation)
        {
            if state.records.len() >= MAX_CAPABILITIES && !state.records.contains_key(&token) {
                return Err(MintError::Full);
            }
            state.records.insert(
                token.clone(),
                Capability {
                    bot_id: bot_id.to_owned(),
                    thread_id: thread_id.to_owned(),
                    generation: generation.to_owned(),
                    kind,
                    orphan_expires_at,
                },
            );
        }
        Ok(token)
    }

    /// The live record whose bearer is exactly this `Authorization` header, compared in constant time per record.
    pub fn authorize(&self, header: Option<&[u8]>) -> Option<Capability> {
        let got = header.unwrap_or_default();
        let now = Instant::now();
        let mut state = self.lock();
        let State {
            active_generation,
            records,
            ..
        } = &mut *state;
        records.retain(|_, record| is_active(active_generation, record, now));
        records
            .iter()
            .find_map(|(token, record)| presents(got, token).then(|| record.clone()))
    }

    pub fn is_active(&self, capability: &Capability) -> bool {
        is_active(&self.lock().active_generation, capability, Instant::now())
    }
}

fn presents(header: &[u8], token: &str) -> bool {
    let expected = format!("Bearer {token}");
    header.len() == expected.len() && bool::from(header.ct_eq(expected.as_bytes()))
}

fn is_active(
    active_generation: &HashMap<String, String>,
    record: &Capability,
    now: Instant,
) -> bool {
    record.orphan_expires_at > now
        && active_generation.get(&record.thread_id).map(String::as_str)
            == Some(record.generation.as_str())
}

fn revoke(state: &mut State, thread_id: &str, generation: &str) {
    if state
        .phone_owner
        .as_ref()
        .is_some_and(|(thread, active)| thread == thread_id && active == generation)
    {
        state.phone_owner = None;
    }
    state
        .records
        .retain(|_, record| !(record.thread_id == thread_id && record.generation == generation));
    if state.active_generation.get(thread_id).map(String::as_str) == Some(generation) {
        state.active_generation.remove(thread_id);
    }
}

/// Two version-4 UUIDs from the OS generator: 244 random bits, as 64 hex characters.
fn random_token() -> String {
    [uuid::Uuid::new_v4(), uuid::Uuid::new_v4()]
        .iter()
        .flat_map(|id| *id.as_bytes())
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl std::fmt::Display for Kind {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.label())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_past_its_orphan_lifetime_is_refused_and_dropped() {
        let capabilities = Capabilities::default();
        let generation = capabilities.begin_turn("t");
        let token = capabilities
            .mint_until("b", "t", &generation, Kind::Data, Instant::now())
            .unwrap();
        assert!(
            capabilities
                .authorize(Some(format!("Bearer {token}").as_bytes()))
                .is_none()
        );
        assert!(capabilities.lock().records.is_empty());
    }

    #[test]
    fn a_turn_cannot_mint_for_a_generation_that_is_not_live() {
        let capabilities = Capabilities::default();
        assert_eq!(
            capabilities.mint("b", "t", "g", Kind::Data),
            Err(MintError::InactiveTurn)
        );
        let first = capabilities.begin_turn("t");
        let second = capabilities.begin_turn("t");
        assert_eq!(
            capabilities.mint("b", "t", &first, Kind::Data),
            Err(MintError::InactiveTurn)
        );
        let token = capabilities.mint("b", "t", &second, Kind::Data).unwrap();
        let next = capabilities.begin_turn("t");
        assert!(
            capabilities
                .authorize(Some(format!("Bearer {token}").as_bytes()))
                .is_none()
        );
        assert_eq!(
            capabilities.mint("b", "t", &next, Kind::Data).unwrap(),
            token
        );
    }
}
