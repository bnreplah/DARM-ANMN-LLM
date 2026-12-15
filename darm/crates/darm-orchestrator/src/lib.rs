//! `darm-orchestrator`: built-in agentic orchestration as a sans-IO library.
//!
//! STEP 0 SKELETON (architecture F.3 as amended by PLAN.md). The library never
//! calls a model, a tool or the network: it returns [`Effect`]s and receives
//! [`EffectResult`]s from the plugin. Nothing here panics on untrusted input.
#![forbid(unsafe_code)]

pub mod budget;
pub mod engine;
pub mod error;
pub mod journal;
pub mod jsonguard;
pub mod mcp;
pub mod plan;
pub mod policy;
pub mod recall;
mod run;
mod splice;
pub mod tools;

pub use budget::*;
pub use engine::*;
pub use error::*;
pub use journal::*;
pub use jsonguard::{MAX_JSON_DEPTH, parse_bounded};
pub use mcp::*;
pub use plan::*;
pub use policy::*;
pub use recall::*;
pub use run::backoff_ms;
pub use tools::*;
