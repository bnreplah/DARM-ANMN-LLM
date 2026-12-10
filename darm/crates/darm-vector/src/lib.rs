//! `darm-vector`: a multidimensional, nested vector database.
//!
//! STEP 0 SKELETON. Public types, traits and signatures follow
//! `architecture.md` section F.1; behaviour is implemented by package P1.
//! Functions that are not implemented yet return
//! [`VectorError::Unimplemented`]. Nothing here panics.
//!
//! Library rules: no network, no `unsafe`, no randomness, time is always a
//! caller-supplied parameter, every size is validated before allocation.
#![forbid(unsafe_code)]

pub mod commit;
pub mod db;
pub mod embed;
pub mod error;
pub mod limits;
pub mod path;
pub mod query;
pub mod record;
pub mod space;

pub use commit::*;
pub use db::*;
pub use embed::*;
pub use error::*;
pub use limits::*;
pub use path::*;
pub use query::*;
pub use record::*;
pub use space::*;
