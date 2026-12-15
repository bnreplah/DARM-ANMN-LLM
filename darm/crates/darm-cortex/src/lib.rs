//! `darm-cortex`: tiered, nested memory that grows and reinforces pathways.
//!
//! This is an engineering structure that borrows the vocabulary of
//! reinforcement; it stores weights, counts and hashes. Tiers:
//! 0 working window (bounded list), 1 episodic hash-chained segment logs,
//! 2 weighted pathway graph over segments, concepts and vector records,
//! 3 ledger checkpoints (roots only, via the existing signed-memory path).
//! Each tier commits to the one below. Learning state is a grow-only,
//! mergeable set of per-origin counters (CRDT style); weights, decay and
//! pruning are pure functions of that state and an epoch number.
//! Library rules: no network, no `unsafe`, no randomness, caller-supplied time.
//!
//! # Security contract (crate level)
//!
//! * Untrusted input: signed delta batches and signed observations from peers
//!   ([`delta::SignedDeltaBatch`], [`delta::SignedObservation`]), links read
//!   from disk or peers ([`chain::SegmentChain::verify`]), and any bytes given
//!   to a `decode` or `from_bytes` function. Everything else (parameters,
//!   [`graph::Observation`] given to the unsigned `observe`, the
//!   [`policy::ReputationView`], window items) comes from trusted local code.
//! * Every decoder bounds size and count before allocating and never panics;
//!   every table, counter, queue and history has a hard ceiling.
//! * Nothing here reads a clock, a random source, the network or the file
//!   system, and nothing prints or logs. `Debug` output never contains key
//!   material and is size-bounded for the large types.
//! * Lock order is fixed (see [`graph`]); a poisoned lock yields
//!   [`error::CortexError::Corrupt`], never a panic.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod chain;
pub mod checkpoint;
pub mod delta;
pub mod error;
pub mod graph;
pub mod policy;
pub mod snapshot;
pub mod window;

pub use chain::*;
pub use checkpoint::*;
pub use delta::*;
pub use error::*;
pub use graph::*;
pub use policy::*;
pub use snapshot::{Contribution, Snapshot};
pub use window::*;
