//! `darm-context`: memory that runs behind the system, so prompts carry
//! `darm://ctx/<hash>` references instead of content.
//!
//! STEP 0 SKELETON. Public types and signatures follow `architecture.md`
//! section F.2 as amended by PLAN.md; behaviour is implemented by package P2.
//! Unfinished functions return [`ContextError::Unimplemented`]; nothing here
//! panics. Library rules: no network, no `unsafe`, no randomness, time is a
//! caller-supplied `now_ms`, all sizes bounded before allocation.
#![forbid(unsafe_code)]

pub mod anchor;
pub mod audit;
pub mod blob;
mod blobstore;
pub mod catalog;
pub mod embed;
pub mod engine;
pub mod error;
pub mod head;
pub mod namespace;
mod ns_state;
pub mod placement;
pub mod policy;
pub mod profile;
pub mod reference;
pub mod render;
pub mod render_sql;
pub mod scribe;
pub mod store;
pub mod sync;
pub mod util;
pub mod wire;

pub use anchor::*;
pub use audit::*;
pub use blob::*;
pub use catalog::*;
pub use embed::*;
pub use engine::*;
pub use error::*;
pub use head::*;
pub use namespace::*;
pub use placement::*;
pub use policy::*;
pub use profile::*;
pub use reference::*;
pub use render::*;
pub use scribe::*;
pub use store::*;
pub use sync::*;
pub use wire::*;
