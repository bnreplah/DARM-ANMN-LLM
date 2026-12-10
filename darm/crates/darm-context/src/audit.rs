//! Append-only, hash-chained audit log: "what was retrieved, by which query,
//! weighted how". The head is carried by `NamespaceHead` and thereby anchored
//! through the existing signed-memory path.
//!
//! The chain proves the log was not rewritten, not that its contents are
//! true. It is bounded: at most [`MAX_AUDIT_EVENTS`] events per store; a full
//! log makes further audited operations fail (fail closed, never silent).
//!
//! SECURITY: a hash chain alone cannot detect (a) an edit of the LAST event
//! or (b) truncation of the tail, because nothing later commits to them.
//! Both are caught only by comparing the log with a head that was anchored
//! earlier: [`verify_log_against_anchor`] (and
//! `ContextStore::verify_audit_against_head`) do exactly that against the
//! `audit_head` / `audit_len` carried by a signed, anchored `NamespaceHead`.
//! Anchor heads regularly; the unanchored suffix is only as trustworthy as
//! the local disk.

use crate::error::{ContextError, Result};
use darm_core::Hash32;
use darm_core::canonical::Canonical;
use serde::{Deserialize, Serialize};

/// Most events one store keeps. There is no rotation in v1: when the log is
/// full every audited operation fails closed (see [`AuditLog::next_event`]).
pub const MAX_AUDIT_EVENTS: usize = 200_000;
/// Events at the end of the log that only non-`Deny` events may use.
///
/// SECURITY: a caller with no rights can generate `Deny` events at will.
/// Without a reserve it could fill the log and lock every legitimate
/// operation out. Denials stop being recorded `AUDIT_DENY_RESERVE` events
/// before the cap (the store counts the dropped ones).
pub const AUDIT_DENY_RESERVE: usize = 10_000;
/// Largest tail a caller may read in one call.
pub const MAX_AUDIT_TAIL: usize = 1000;

/// What happened. Every variant is hashed into the event chain (see
/// [`AuditEvent::hash`]); none carries secret material, only ids and counters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AuditKind {
    Put {
        id: Hash32,
        bytes: u64,
    },
    Ingest {
        segment: Hash32,
    },
    Query {
        profile_id: Hash32,
        result: Hash32,
        vector_assisted: bool,
        /// Pathway snapshot epoch used (0 = none).
        #[serde(default)]
        epoch: u64,
    },
    Resolve {
        id: Hash32,
    },
    Forget {
        id: Hash32,
    },
    Deny {
        op: String,
    },
    Anchor {
        epoch: u64,
    },
}

impl AuditKind {
    fn encode(&self, enc: &mut Canonical) {
        match self {
            AuditKind::Put { id, bytes } => {
                enc.u8(1).fixed32(id.as_bytes()).u64(*bytes);
            }
            AuditKind::Ingest { segment } => {
                enc.u8(2).fixed32(segment.as_bytes());
            }
            AuditKind::Query {
                profile_id,
                result,
                vector_assisted,
                epoch,
            } => {
                enc.u8(3)
                    .fixed32(profile_id.as_bytes())
                    .fixed32(result.as_bytes())
                    .bool(*vector_assisted)
                    .u64(*epoch);
            }
            AuditKind::Resolve { id } => {
                enc.u8(4).fixed32(id.as_bytes());
            }
            AuditKind::Deny { op } => {
                enc.u8(5).str(op);
            }
            AuditKind::Anchor { epoch } => {
                enc.u8(6).u64(*epoch);
            }
            AuditKind::Forget { id } => {
                enc.u8(7).fixed32(id.as_bytes());
            }
        }
    }
}

/// One link of the audit chain. Persisted events are untrusted on load: the
/// whole chain is re-verified before the store opens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEvent {
    pub seq: u64,
    pub at_ms: u64,
    /// Short principal label (never a secret).
    pub principal: String,
    pub kind: AuditKind,
    pub prev: Hash32,
}

impl AuditEvent {
    /// Chain hash, domain `ctx-audit`: covers `seq`, `at_ms`, the principal
    /// label, `prev` and every field of `kind` (variant tag included), so any
    /// edit of an event that has a successor breaks the chain. The LAST event
    /// is protected only by an anchored head, see the module docs.
    pub fn hash(&self) -> Hash32 {
        let mut enc = Canonical::new("ctx-audit");
        enc.u64(self.seq)
            .u64(self.at_ms)
            .str(&self.principal)
            .fixed32(self.prev.as_bytes());
        self.kind.encode(&mut enc);
        Hash32::digest("ctx-audit", &enc.finish())
    }
}

/// Verify `events` form an unbroken chain starting at `Hash32::ZERO`; returns
/// the head (`Hash32::ZERO` for an empty log).
pub fn verify_chain(events: &[AuditEvent]) -> Result<Hash32> {
    verify_chain_from(0, Hash32::ZERO, events)
}

/// Check a stored log against a head that was ANCHORED earlier
/// (`audit_head`, `audit_len` of a verified `NamespaceHead`).
///
/// Passes only when the whole log is an unbroken chain, holds at least
/// `audit_len` events, and the chain value after exactly `audit_len` events
/// equals `audit_head`. Detects an edit of any event up to `audit_len`
/// (including the last one, which the chain alone cannot protect) and any
/// truncation that drops events the head already committed to. Events
/// appended after the anchor are allowed.
///
/// Threat model: `events` is whatever was read from disk (hostile);
/// `audit_head` / `audit_len` must come from a head whose signature and
/// anchor were verified by the caller (`verify_head`). Linear, never panics,
/// fails closed with `Verification`.
pub fn verify_log_against_anchor(
    events: &[AuditEvent],
    audit_head: &Hash32,
    audit_len: u64,
) -> Result<()> {
    verify_chain(events)?;
    let n = usize::try_from(audit_len).map_err(|_| ContextError::Verification("audit length"))?;
    let committed = events
        .get(..n)
        .ok_or(ContextError::Verification("audit log truncated"))?;
    let at_anchor = verify_chain(committed)?;
    // SECURITY: both values are public hashes (no secret), so a plain
    // comparison leaks nothing.
    if at_anchor != *audit_head {
        return Err(ContextError::Verification("audit log differs from anchor"));
    }
    Ok(())
}

/// Verify a chain segment that starts at sequence `first_seq` whose first
/// event must link to `prev`. Threat model: `events` may be tampered; the
/// check is linear, bounded by the slice, and never panics.
pub fn verify_chain_from(first_seq: u64, prev: Hash32, events: &[AuditEvent]) -> Result<Hash32> {
    let mut head = prev;
    let mut seq = first_seq;
    for e in events {
        if e.seq != seq || e.prev != head {
            return Err(ContextError::Verification("audit chain"));
        }
        head = e.hash();
        seq = seq
            .checked_add(1)
            .ok_or(ContextError::Verification("audit seq"))?;
    }
    Ok(head)
}

/// In-memory chain state; the store persists each appended event.
#[derive(Debug, Clone, Default)]
pub struct AuditLog {
    events: Vec<AuditEvent>,
    head: Hash32,
}

impl AuditLog {
    /// Rebuild from stored events, verifying the whole chain (fail closed).
    pub fn from_events(events: Vec<AuditEvent>) -> Result<Self> {
        if events.len() > MAX_AUDIT_EVENTS {
            return Err(ContextError::Corrupt("audit log too long".into()));
        }
        let head = verify_chain(&events)
            .map_err(|_| ContextError::Corrupt("audit chain broken".into()))?;
        Ok(Self { events, head })
    }

    /// Chain value after the last event (`Hash32::ZERO` when empty).
    pub fn head(&self) -> Hash32 {
        self.head
    }

    /// Number of events.
    pub fn len(&self) -> u64 {
        u64::try_from(self.events.len()).unwrap_or(u64::MAX)
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    pub fn events(&self) -> &[AuditEvent] {
        &self.events
    }

    /// The last `n` events (n <= [`MAX_AUDIT_TAIL`]), oldest first.
    pub fn tail(&self, n: usize) -> &[AuditEvent] {
        let n = n.min(MAX_AUDIT_TAIL).min(self.events.len());
        self.events
            .get(self.events.len().saturating_sub(n)..)
            .unwrap_or(&[])
    }

    /// True when no further event of any kind can be appended.
    pub fn is_full(&self) -> bool {
        self.events.len() >= MAX_AUDIT_EVENTS
    }

    /// Build the next event without storing it. Fails closed with
    /// `LimitExceeded` when the log is full; `Deny` events are refused
    /// [`AUDIT_DENY_RESERVE`] events earlier (see that constant).
    pub fn next_event(&self, at_ms: u64, principal: String, kind: AuditKind) -> Result<AuditEvent> {
        if self.is_full() {
            return Err(ContextError::LimitExceeded("audit log full"));
        }
        let denial = matches!(kind, AuditKind::Deny { .. });
        if denial && self.events.len() >= MAX_AUDIT_EVENTS.saturating_sub(AUDIT_DENY_RESERVE) {
            return Err(ContextError::LimitExceeded("audit deny budget"));
        }
        Ok(AuditEvent {
            seq: self.len(),
            at_ms,
            principal,
            kind,
            prev: self.head,
        })
    }

    /// Commit an event produced by [`AuditLog::next_event`] after it was persisted.
    pub fn commit(&mut self, event: AuditEvent) {
        self.head = event.hash();
        self.events.push(event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log(n: u64) -> Vec<AuditEvent> {
        let mut l = AuditLog::default();
        for i in 0..n {
            let e = l
                .next_event(
                    i,
                    "operator".into(),
                    AuditKind::Resolve { id: Hash32::ZERO },
                )
                .unwrap();
            l.commit(e);
        }
        l.events().to_vec()
    }

    #[test]
    fn chain_verifies_and_detects_any_edit() {
        let events = log(6);
        let head = verify_chain(&events).unwrap();
        assert_eq!(head, events.last().unwrap().hash());
        for i in 0..events.len() {
            let mut t = events.clone();
            t[i].at_ms += 1;
            let last = i + 1 == events.len();
            // The last event has no successor to expose an edit; the head differs.
            if last {
                assert_ne!(verify_chain(&t).unwrap(), head);
            } else {
                assert!(verify_chain(&t).is_err(), "edit {i}");
            }
            let mut t = events.clone();
            t[i].principal = "api".into();
            if last {
                assert_ne!(verify_chain(&t).unwrap(), head);
            } else {
                assert!(verify_chain(&t).is_err());
            }
        }
        let mut t = events.clone();
        t.remove(2);
        assert!(verify_chain(&t).is_err());
        let mut t = events.clone();
        t.swap(1, 2);
        assert!(verify_chain(&t).is_err());
        let mut t = events;
        t.pop();
        assert!(verify_chain(&t).is_ok()); // truncation is caught by the anchored head
    }

    #[test]
    fn last_event_edit_and_tail_truncation_are_caught_by_an_anchored_head() {
        let events = log(6);
        // The head the owner anchored after event 6.
        let anchored = verify_chain(&events).unwrap();
        let anchored_len = events.len() as u64;
        verify_log_against_anchor(&events, &anchored, anchored_len).unwrap();

        // (a) Edit ONLY the last event, in every field the hash covers. The
        // chain itself still verifies (nothing follows it) ...
        let mut edits: Vec<AuditEvent> = Vec::new();
        let mut t = events.clone();
        t.last_mut().unwrap().at_ms += 1;
        edits.push(t.last().unwrap().clone());
        let mut u = events.clone();
        u.last_mut().unwrap().principal = "api".into();
        let mut v = events.clone();
        v.last_mut().unwrap().kind = AuditKind::Resolve {
            id: Hash32([9; 32]),
        };
        for tampered in [t, u, v] {
            assert!(verify_chain(&tampered).is_ok(), "premise: chain is blind");
            // ... but the anchored head is not.
            assert!(verify_log_against_anchor(&tampered, &anchored, anchored_len).is_err());
        }

        // (b) Drop the last N events, for every N: the shorter log is a valid
        // chain, but it no longer reaches the anchored length.
        for n in 1..=events.len() {
            let cut = &events[..events.len() - n];
            assert!(verify_chain(cut).is_ok(), "premise: chain is blind");
            assert!(
                verify_log_against_anchor(cut, &anchored, anchored_len).is_err(),
                "truncation by {n} accepted"
            );
        }

        // (c) Anchored in the middle: later appends are fine, an edit of the
        // anchored event is not, and a wrong length is not.
        let mid = verify_chain(&events[..4]).unwrap();
        verify_log_against_anchor(&events, &mid, 4).unwrap();
        let mut t = events.clone();
        t[3].at_ms += 1; // the anchored (4th) event, which HAS successors here
        assert!(verify_log_against_anchor(&t, &mid, 4).is_err());
        assert!(verify_log_against_anchor(&events, &mid, 5).is_err());
        assert!(verify_log_against_anchor(&events, &mid, u64::MAX).is_err());
        // Empty anchor: only the zero head matches length 0.
        verify_log_against_anchor(&events, &Hash32::ZERO, 0).unwrap();
        assert!(verify_log_against_anchor(&events, &mid, 0).is_err());
    }

    #[test]
    fn deny_budget_keeps_room_for_real_events() {
        let mut l = AuditLog::default();
        let deny = |l: &AuditLog| l.next_event(0, "api".into(), AuditKind::Deny { op: "x".into() });
        let other = |l: &AuditLog| {
            l.next_event(
                0,
                "operator".into(),
                AuditKind::Resolve { id: Hash32::ZERO },
            )
        };
        // Fill to the deny budget with events cheaply (bypass persistence).
        let fill = MAX_AUDIT_EVENTS - AUDIT_DENY_RESERVE;
        while (l.len() as usize) < fill {
            let e = other(&l).unwrap();
            l.commit(e);
        }
        assert!(matches!(
            deny(&l),
            Err(ContextError::LimitExceeded("audit deny budget"))
        ));
        assert!(other(&l).is_ok());
        while !l.is_full() {
            let e = other(&l).unwrap();
            l.commit(e);
        }
        assert!(matches!(
            other(&l),
            Err(ContextError::LimitExceeded("audit log full"))
        ));
    }

    #[test]
    fn tail_is_bounded() {
        let events = log(5);
        let l = AuditLog::from_events(events).unwrap();
        assert_eq!(l.tail(2).len(), 2);
        assert_eq!(l.tail(10_000).len(), 5);
    }
}
