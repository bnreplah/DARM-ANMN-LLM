//! `darm-vector`: a multidimensional, nested vector database.
//!
//! Public types follow `architecture.md` section F.1. Spaces are dense (with
//! Matryoshka prefix levels), sparse or multi-vector; collections form a path
//! tree with inherited spaces and attributes; every record has a
//! content-addressed id and every collection a Merkle commitment. Search is
//! exact (flat) and bounded; persistence is one checksummed append-only log.
//! Hashed data contains floats only as explicit IEEE bit patterns (see
//! `record`), and results carry integer ranking keys.
//!
//! # Security contract (crate level)
//!
//! * Untrusted: every `RecordBody`, `CollectionSpec`, `Query`, imported batch,
//!   proof, JSON byte string and the contents of the data directory (checksummed,
//!   not authenticated). All of it is validated before it is stored or used.
//! * Bounded: dimensions, spaces, records, bytes, record size, `k`, stages,
//!   filters, subtree fan-out, import and export batches, log frames and search
//!   work all have hard ceilings (`VectorLimits::HARD`, `MAX_*`).
//! * Never: panics on hostile input in library code, reads a clock or random
//!   source, opens a socket, logs or prints. The only file access is the single
//!   data directory handed to `VectorDb::open` (private modes, exclusive lock,
//!   symbolic links refused).
//! * Not provided: authentication or authorisation (the caller decides who may
//!   read or write), confidentiality at rest, or multi-writer concurrency
//!   (mutation takes `&mut self`; wrap in a lock to share).
//!
//! Library rules: no network, no `unsafe`, no randomness, time is always a
//! caller-supplied parameter, every size is validated before allocation.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod commit;
pub mod db;
pub mod embed;
pub mod error;
pub mod jsonguard;
pub mod limits;
pub mod overlay;
pub mod path;
pub mod query;
pub mod record;
pub mod search;
pub mod space;
pub mod store;

pub use commit::*;
pub use db::*;
pub use embed::*;
pub use error::*;
pub use limits::*;
pub use overlay::*;
pub use path::*;
pub use query::*;
pub use record::*;
pub use space::*;
