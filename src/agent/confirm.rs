//! In-memory approval and dispatch state for assistant-requested Teams writes.

use super::SessionId;
use std::collections::{HashMap, HashSet, VecDeque};

/// The maximum number of live writes awaiting approval or a backend result.
pub const MAX_ACTIVE_WRITES: usize = 128;
/// The maximum number of exact fingerprints retained after ambiguous delivery.
pub const MAX_UNCERTAIN_WRITES: usize = 512;
/// The maximum number of recent terminal states retained for diagnostics and tests.
const MAX_RECENT_STATES: usize = 128;
/// The maximum number of session/conversation pairs remembered as approved.
const MAX_ARMED_CONVERSATIONS: usize = 256;

/// The user-visible lifecycle of one immutable write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteState {
    /// Waiting for an explicit answer in the Teams-write modal.
    AwaitingApproval,
    /// Approved once, or covered by this ACP session's conversation arm.
    Approved,
    /// Submitted to the backend exactly once.
    Dispatched,
    /// No further transition is possible.
    Finished(WriteFinish),
}

/// The terminal outcome retained for a write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteFinish {
    /// The backend confirmed success.
    Succeeded,
    /// The backend refused or failed without ambiguous delivery.
    Failed,
    /// The backend cannot tell whether the service applied the write.
    DeliveryUnknown,
    /// The user or session cancelled before dispatch.
    CancelledBeforeDispatch,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ActionKey {
    session: SessionId,
    conversation: String,
    fingerprint: String,
}

#[derive(Clone, Debug)]
struct Entry {
    session: SessionId,
    conversation: String,
    keys: Vec<ActionKey>,
    state: WriteState,
}

/// Serializes approval, cancellation, and dispatch; an approved operation can be dispatched only once.
#[derive(Debug, Default)]
pub struct WriteGate {
    next_id: u64,
    /// Only live entries are kept here; terminal states go into the bounded `recent` queue.
    entries: HashMap<u64, Entry>,
    inflight: HashMap<ActionKey, u64>,
    /// Ambiguous delivery is retained as a hard stop for the exact same operation.
    uncertain: HashSet<ActionKey>,
    /// Once the exact-fingerprint set fills, reject all further writes rather than evict an uncertain write.
    uncertainty_saturated: bool,
    armed: HashSet<(SessionId, String)>,
    recent: VecDeque<(u64, WriteState)>,
}

impl WriteGate {
    /// Register one prepared action; returns whether it needs a modal answer.
    #[cfg(test)]
    pub fn register(
        &mut self,
        session: SessionId,
        conversation: String,
        fingerprint: String,
        confirm_always: bool,
    ) -> Result<(u64, bool), ()> {
        self.register_aliases(session, conversation, vec![fingerprint], confirm_always)
    }

    /// Register the request and rendered-operation identities as aliases of one action.
    pub fn register_aliases(
        &mut self,
        session: SessionId,
        conversation: String,
        fingerprints: Vec<String>,
        confirm_always: bool,
    ) -> Result<(u64, bool), ()> {
        if fingerprints.is_empty() || fingerprints.len() > 2 {
            return Err(());
        }
        let keys: Vec<_> = fingerprints
            .into_iter()
            .map(|fingerprint| ActionKey {
                session,
                conversation: conversation.clone(),
                fingerprint,
            })
            .collect();
        if self.uncertainty_saturated
            || self.uncertain.len() >= MAX_UNCERTAIN_WRITES
            || self.entries.len() >= MAX_ACTIVE_WRITES
            || keys
                .iter()
                .any(|key| self.inflight.contains_key(key) || self.uncertain.contains(key))
        {
            return Err(());
        }
        self.next_id = self.next_id.checked_add(1).ok_or(())?;
        let id = self.next_id;
        let armed = !confirm_always && self.armed.contains(&(session, conversation.clone()));
        let state = if armed {
            WriteState::Approved
        } else {
            WriteState::AwaitingApproval
        };
        for key in &keys {
            self.inflight.insert(key.clone(), id);
        }
        self.entries.insert(
            id,
            Entry {
                session,
                conversation,
                keys,
                state,
            },
        );
        Ok((id, !armed))
    }

    /// Approve exactly one pending operation, optionally arming its session/conversation pair.
    pub fn approve(&mut self, id: u64, arm_session: bool) -> bool {
        if arm_session && !self.can_arm(id) {
            return false;
        }
        let Some(entry) = self.entries.get_mut(&id) else {
            return false;
        };
        if entry.state != WriteState::AwaitingApproval {
            return false;
        }
        entry.state = WriteState::Approved;
        if arm_session
            && (self.armed.len() < MAX_ARMED_CONVERSATIONS
                || self
                    .armed
                    .contains(&(entry.session, entry.conversation.clone())))
        {
            self.armed
                .insert((entry.session, entry.conversation.clone()));
        }
        true
    }

    /// Whether approving `id` can also arm its session/conversation pair.
    pub fn can_arm(&self, id: u64) -> bool {
        self.entries.get(&id).is_some_and(|entry| {
            self.armed.len() < MAX_ARMED_CONVERSATIONS
                || self
                    .armed
                    .contains(&(entry.session, entry.conversation.clone()))
        })
    }

    /// Cancel before dispatch. Once `dispatch` wins, cancellation cannot claim the write did not happen.
    pub fn cancel(&mut self, id: u64) -> bool {
        let Some(mut entry) = self.entries.remove(&id) else {
            return false;
        };
        if !matches!(
            entry.state,
            WriteState::AwaitingApproval | WriteState::Approved
        ) {
            self.entries.insert(id, entry);
            return false;
        }
        entry.state = WriteState::Finished(WriteFinish::CancelledBeforeDispatch);
        for key in &entry.keys {
            self.inflight.remove(key);
        }
        self.remember(id, entry.state);
        true
    }

    /// Claim the one dispatch transition. A cancellation or second dispatch makes this return false.
    pub fn dispatch(&mut self, id: u64) -> bool {
        let Some(entry) = self.entries.get_mut(&id) else {
            return false;
        };
        if entry.state != WriteState::Approved {
            return false;
        }
        entry.state = WriteState::Dispatched;
        true
    }

    /// Retain the backend's actual outcome and release duplicate-in-flight protection.
    pub fn finish(&mut self, id: u64, outcome: WriteFinish) -> bool {
        let Some(mut entry) = self.entries.remove(&id) else {
            return false;
        };
        if entry.state != WriteState::Dispatched {
            self.entries.insert(id, entry);
            return false;
        }
        entry.state = WriteState::Finished(outcome);
        for key in &entry.keys {
            self.inflight.remove(key);
            if outcome == WriteFinish::DeliveryUnknown && !self.uncertain.contains(key) {
                if self.uncertain.len() < MAX_UNCERTAIN_WRITES {
                    self.uncertain.insert(key.clone());
                }
                if self.uncertain.len() >= MAX_UNCERTAIN_WRITES {
                    self.uncertainty_saturated = true;
                }
            }
        }
        self.remember(id, entry.state);
        true
    }

    /// Current lifecycle state, or one of the bounded number of most recent terminal states.
    pub fn state(&self, id: u64) -> Option<WriteState> {
        self.entries.get(&id).map(|entry| entry.state).or_else(|| {
            self.recent
                .iter()
                .rev()
                .find_map(|(recent_id, state)| (*recent_id == id).then_some(*state))
        })
    }

    fn remember(&mut self, id: u64, state: WriteState) {
        self.recent.push_back((id, state));
        while self.recent.len() > MAX_RECENT_STATES {
            self.recent.pop_front();
        }
    }

    /// Whether this action is covered by the in-memory `session` confirmation policy.
    #[cfg(test)]
    pub fn is_armed(&self, session: SessionId, conversation: &str) -> bool {
        self.armed.contains(&(session, conversation.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn either_alias_blocks_inflight_and_uncertain_writes() {
        let mut gate = WriteGate::default();
        let session = SessionId::new(4);
        let aliases = |rendered: &str, source: &str| vec![rendered.to_owned(), source.to_owned()];
        let id = gate
            .register_aliases(
                session,
                "chat-1".into(),
                aliases("html-a", "source-a"),
                true,
            )
            .unwrap()
            .0;
        assert!(
            gate.register_aliases(
                session,
                "chat-1".into(),
                aliases("html-b", "source-a"),
                true
            )
            .is_err()
        );
        assert!(
            gate.register_aliases(
                session,
                "chat-1".into(),
                aliases("html-a", "source-b"),
                true
            )
            .is_err()
        );
        assert!(gate.approve(id, false));
        assert!(gate.dispatch(id));
        assert!(gate.finish(id, WriteFinish::DeliveryUnknown));
        assert!(
            gate.register_aliases(
                session,
                "chat-1".into(),
                aliases("html-b", "source-a"),
                true
            )
            .is_err()
        );
        assert!(
            gate.register_aliases(
                session,
                "chat-1".into(),
                aliases("html-a", "source-b"),
                true
            )
            .is_err()
        );
        assert!(
            gate.register_aliases(
                session,
                "chat-1".into(),
                aliases("html-b", "source-b"),
                true
            )
            .is_ok()
        );
    }

    fn register(gate: &mut WriteGate) -> u64 {
        gate.register(
            SessionId::new(4),
            "chat-1".into(),
            "same action".into(),
            true,
        )
        .unwrap()
        .0
    }

    #[test]
    fn cancellation_and_dispatch_are_mutually_exclusive() {
        let mut gate = WriteGate::default();
        let cancelled = register(&mut gate);
        assert!(gate.cancel(cancelled));
        assert!(!gate.dispatch(cancelled));

        let dispatched = register(&mut gate);
        assert!(gate.approve(dispatched, false));
        assert!(gate.dispatch(dispatched));
        assert!(!gate.cancel(dispatched));
        assert!(
            !gate.dispatch(dispatched),
            "one prepared write dispatches once"
        );
    }

    #[test]
    fn duplicate_prepared_actions_are_rejected_while_the_first_is_in_flight() {
        let mut gate = WriteGate::default();
        let first = register(&mut gate);
        assert!(
            gate.register(
                SessionId::new(4),
                "chat-1".into(),
                "same action".into(),
                true
            )
            .is_err()
        );
        assert!(gate.cancel(first));
        assert!(
            gate.register(
                SessionId::new(4),
                "chat-1".into(),
                "same action".into(),
                true
            )
            .is_ok()
        );
    }

    #[test]
    fn session_approval_arms_only_its_session_and_conversation() {
        let mut gate = WriteGate::default();
        let id = register(&mut gate);
        assert!(gate.approve(id, true));
        assert!(gate.is_armed(SessionId::new(4), "chat-1"));
        assert!(!gate.is_armed(SessionId::new(5), "chat-1"));
        assert!(!gate.is_armed(SessionId::new(4), "chat-2"));

        let (_, needs_modal) = gate
            .register(
                SessionId::new(4),
                "chat-1".into(),
                "different action".into(),
                false,
            )
            .unwrap();
        assert!(!needs_modal);
        let (_, needs_other_modal) = gate
            .register(
                SessionId::new(4),
                "chat-2".into(),
                "another action".into(),
                false,
            )
            .unwrap();
        assert!(needs_other_modal);
    }

    #[test]
    fn dispatched_unknown_delivery_is_retained_and_not_reclassified() {
        let mut gate = WriteGate::default();
        let id = register(&mut gate);
        assert!(gate.approve(id, false));
        assert!(gate.dispatch(id));
        assert!(gate.finish(id, WriteFinish::DeliveryUnknown));
        assert_eq!(
            gate.state(id),
            Some(WriteState::Finished(WriteFinish::DeliveryUnknown))
        );
        assert!(!gate.cancel(id));
        assert!(!gate.finish(id, WriteFinish::Succeeded));
    }

    #[test]
    fn finishing_a_write_retains_its_terminal_state_in_the_bounded_history() {
        let mut gate = WriteGate::default();
        let id = register(&mut gate);
        assert!(gate.approve(id, false));
        assert!(gate.dispatch(id));
        assert!(gate.finish(id, WriteFinish::Succeeded));
        assert_eq!(
            gate.state(id),
            Some(WriteState::Finished(WriteFinish::Succeeded))
        );
        assert_eq!(gate.recent.len(), 1);
    }

    #[test]
    fn active_writes_are_capped_and_cancelled_slots_are_reusable() {
        let mut gate = WriteGate::default();
        let ids = (0..MAX_ACTIVE_WRITES)
            .map(|n| {
                gate.register(
                    SessionId::new(4),
                    format!("chat-{n}"),
                    "action".into(),
                    true,
                )
                .unwrap()
                .0
            })
            .collect::<Vec<_>>();
        assert_eq!(gate.entries.len(), MAX_ACTIVE_WRITES);
        assert_eq!(gate.inflight.len(), MAX_ACTIVE_WRITES);
        assert!(
            gate.register(SessionId::new(4), "extra".into(), "action".into(), true)
                .is_err()
        );
        assert!(gate.cancel(ids[0]));
        assert!(
            gate.register(SessionId::new(4), "extra".into(), "action".into(), true)
                .is_ok()
        );
        assert!(gate.recent.len() <= MAX_RECENT_STATES);
    }

    #[test]
    fn uncertain_fingerprints_never_get_evicted_and_saturation_fails_closed() {
        let mut gate = WriteGate::default();
        for n in 0..MAX_UNCERTAIN_WRITES {
            let id = gate
                .register(
                    SessionId::new(4),
                    format!("chat-{n}"),
                    format!("action-{n}"),
                    true,
                )
                .unwrap()
                .0;
            assert!(gate.approve(id, false));
            assert!(gate.dispatch(id));
            assert!(gate.finish(id, WriteFinish::DeliveryUnknown));
        }
        assert_eq!(gate.uncertain.len(), MAX_UNCERTAIN_WRITES);
        assert!(gate.uncertainty_saturated);
        assert!(
            gate.register(SessionId::new(4), "chat-0".into(), "action-0".into(), true,)
                .is_err(),
            "the original uncertain write remains blocked"
        );
        assert!(
            gate.register(
                SessionId::new(4),
                "new-chat".into(),
                "new-action".into(),
                true,
            )
            .is_err(),
            "once uncertainty storage is full, all new writes are blocked"
        );
    }

    #[test]
    fn recent_terminal_states_and_armed_conversations_are_bounded() {
        let mut gate = WriteGate::default();
        let mut first = None;
        for n in 0..MAX_RECENT_STATES + 4 {
            let id = gate
                .register(
                    SessionId::new(4),
                    format!("chat-{n}"),
                    "action".into(),
                    true,
                )
                .unwrap()
                .0;
            first.get_or_insert(id);
            assert!(gate.cancel(id));
        }
        assert_eq!(gate.recent.len(), MAX_RECENT_STATES);
        assert_eq!(gate.state(first.unwrap()), None);

        for n in 0..MAX_ARMED_CONVERSATIONS {
            let id = gate
                .register(
                    SessionId::new(4),
                    format!("armed-{n}"),
                    "action".into(),
                    true,
                )
                .unwrap()
                .0;
            assert!(gate.approve(id, true));
            assert!(gate.cancel(id));
        }
        assert_eq!(gate.armed.len(), MAX_ARMED_CONVERSATIONS);
        assert!(!gate.is_armed(SessionId::new(4), "armed-256"));
        let (pending, _) = gate
            .register(
                SessionId::new(4),
                "armed-overflow".into(),
                "action".into(),
                true,
            )
            .unwrap();
        assert!(!gate.can_arm(pending));
        assert!(!gate.approve(pending, true));
        assert_eq!(gate.state(pending), Some(WriteState::AwaitingApproval));
        assert!(
            gate.approve(pending, false),
            "one write may still be approved"
        );
        assert!(!gate.is_armed(SessionId::new(4), "armed-overflow"));
    }
}
