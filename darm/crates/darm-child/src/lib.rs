//! Child models: converted, checksummed, and nested in the council's tree.
//!
//! - [`studio`]: the browser interface, on loopback.
//! - [`calibration`]: what each model is good for, as author and as judge.
//! - [`training`]: practice questions that teach the council whom to trust.
//! - [`gateway`]: the children's endpoint, where an abandoned call stops.
//! - [`node_api`]: the running node, as the studio talks to it.
//! - [`staging`]: the only files of a downloaded model the converter sees.
//! - [`library`]: the child directory: manifest, model files, server preset.
#![forbid(unsafe_code)]

pub mod calibration;
pub mod gateway;
pub mod library;
pub mod node_api;
pub mod staging;
pub mod studio;
pub mod training;
