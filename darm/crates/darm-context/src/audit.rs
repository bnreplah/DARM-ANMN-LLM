//! Append-only, hash-chained audit log: "what was retrieved, by which query,
//! weighted how". The head is carried by `NamespaceHead` and thereby anchored
//! through the existing signed-memory path.
//!
//! The chain proves the log was not rewritten, not that its contents are
//! true. It is bounded: at most [`MAX_AUDIT_EVENTS`] events per store; a full
//! log makes further audited operations fail (fail closed, never silent).

use crate::error::{ContextError, Result};
use darm_core::Hash32;
use darm_core::canonical::Canonical;
use serde::{Deserialize, Serialize};

pub const MAX_AUDIT_EVENTS: usize = 200_000;
pub const MAX_AUDIT_TAIL: usize = 1000;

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
    /// Chain hash, domain `ctx-audit`: covers `prev`, so any edit breaks the chain.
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

    pub fn head(&self) -> Hash32 {
        self.head
    }

    pub fn len(&self) -> u64 {
        self.events.len() as u64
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
        self.events.get(self.events.len() - n..).unwrap_or(&[])
    }

    /// Build the next event without storing it.
    pub fn next_event(&self, at_ms: u64, principal: String, kind: AuditKind) -> Result<AuditEvent> {
        if self.events.len() >= MAX_AUDIT_EVENTS {
            return Err(ContextError::LimitExceeded("audit log full"));
        }
        Ok(AuditEvent {
            seq: self.events.len() as u64,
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
    fn tail_is_bounded() {
        let events = log(5);
        let l = AuditLog::from_events(events).unwrap();
        assert_eq!(l.tail(2).len(), 2);
        assert_eq!(l.tail(10_000).len(), 5);
    }
}
