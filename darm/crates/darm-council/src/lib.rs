//! `darm-council`: many small models deciding together, and larger ones only
//! when needed.
//!
//! - [`roster`]: ranks the models on offer and forms a hierarchy that fits
//!   how many there are: solo, one chamber, nested chambers, and an upper
//!   council of higher-ranked members.
//! - [`deliberation`]: the protocol, after llm-council's three stages
//!   (propose, anonymized peer ranking, synthesis), applied level by level.
//! - [`ballot`]: the review prompt and a strict ballot parser.
//! - [`children`]: the manifest of child models nested inside `darm`.
//! - [`router`]: whether a query needs a council at all.
//! - [`exact`]: questions a program answers better than a model.
//! - [`approach`]: which way of answering has worked before.
//! - [`evidence`]: what each model has proven, so weak judges add up.
//! - [`ternary`]: a layer of ternary-weight units that learns when to
//!   escalate and which members to seat.
//! - [`learning`]: what persists between turns, and how outcomes correct it.
//!
//! Sans-IO: the library never calls a model or touches a socket, file, clock
//! or random source. It emits [`deliberation::Call`]s and is fed replies.
#![forbid(unsafe_code)]

pub mod approach;
pub mod ballot;
pub mod children;
pub mod deliberation;
pub mod evidence;
pub mod exact;
pub mod learning;
pub mod roster;
pub mod router;
pub mod ternary;
