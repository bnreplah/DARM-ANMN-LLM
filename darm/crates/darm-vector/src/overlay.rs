//! The OPTIONAL embedding overlay API.
//!
//! The audited retrieval path of the fabric is symbolic; vectors are an
//! opt-in overlay. This module is the narrow door the context engine uses: it
//! turns text into a checked query vector, runs one bounded search, and
//! returns integer milli scores plus the facts an audit log needs to say
//! "vector assisted" (embedder id, collection commitment). Nothing here runs
//! unless the caller calls it.

use crate::db::VectorDb;
use crate::embed::TextEmbedder;
use crate::error::{Result, VectorError};
use crate::path::CollectionPath;
use crate::query::{Fusion, Query, Scope, Stage};
use crate::record::RecordId;
use crate::space::VectorValue;
use darm_core::Hash32;

/// Largest text handed to an embedder (the embedder is untrusted code too).
pub const MAX_OVERLAY_TEXT_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverlayHit {
    pub collection: CollectionPath,
    pub key: String,
    pub id: RecordId,
    /// `score * 1000`, rounded; integer, safe to hash.
    pub score_milli: i64,
    pub payload: Option<Hash32>,
}

/// What an audit event records about an overlay call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverlayAudit {
    pub collection: CollectionPath,
    pub space: String,
    pub embedder: String,
    /// `tree_root` of the queried collection at query time.
    pub tree_root: Hash32,
    pub coarse_dim: Option<u32>,
}

/// Embed `text` and check the result: right length, all finite.
///
/// Threat model: the embedder and its output are untrusted. The input text is
/// capped, the output length must equal `expected_dim`, NaN/inf are rejected.
pub fn embed_checked(
    embedder: &dyn TextEmbedder,
    text: &str,
    expected_dim: usize,
) -> Result<Vec<f32>> {
    if text.len() > MAX_OVERLAY_TEXT_BYTES {
        return Err(VectorError::LimitExceeded("overlay text"));
    }
    if embedder.dimensions() != expected_dim {
        return Err(VectorError::DimensionMismatch {
            expected: u32::try_from(expected_dim).unwrap_or(u32::MAX),
            got: u32::try_from(embedder.dimensions()).unwrap_or(u32::MAX),
        });
    }
    let vector = embedder.embed(text);
    if vector.len() != expected_dim {
        return Err(VectorError::DimensionMismatch {
            expected: u32::try_from(expected_dim).unwrap_or(u32::MAX),
            got: u32::try_from(vector.len()).unwrap_or(u32::MAX),
        });
    }
    VectorValue::Dense(vector)
        .normalised()
        .and_then(|v| match v {
            VectorValue::Dense(d) => Ok(d),
            _ => Err(VectorError::NonFinite),
        })
}

/// One overlay search over a collection subtree (`max_depth` 0 = just it).
/// The embedder id of the queried space is checked against `embedder`.
pub fn overlay_search(
    db: &VectorDb,
    collection: &CollectionPath,
    space: &str,
    embedder: &dyn TextEmbedder,
    text: &str,
    coarse_dim: Option<u32>,
    k: usize,
) -> Result<(Vec<OverlayHit>, OverlayAudit)> {
    let spec = db.effective_spec(collection)?;
    let space_spec = spec
        .spaces
        .get(space)
        .ok_or_else(|| VectorError::UnknownSpace(space.to_string()))?;
    let dim = space_spec
        .dim()
        .and_then(|d| usize::try_from(d).ok())
        .ok_or(VectorError::Unsupported("overlay needs a dense space"))?;
    if space_spec.embedder != embedder.embedder_id() {
        return Err(VectorError::EmbedderMismatch {
            space: space_spec.embedder.clone(),
            query: embedder.embedder_id().to_string(),
        });
    }
    let vector = embed_checked(embedder, text, dim)?;
    let query = Query {
        scope: Scope::Exact(collection.clone()),
        stages: vec![Stage {
            space: space.to_string(),
            vector: VectorValue::Dense(vector),
            weight_milli: 1000,
            coarse_dim,
            oversample: 4.min(db.limits().max_oversample),
            embedder: Some(embedder.embedder_id().to_string()),
        }],
        k,
        filter: Vec::new(),
        fusion: Fusion::SingleStage,
        min_score: None,
    };
    let hits = db.search(&query)?;
    let audit = OverlayAudit {
        collection: collection.clone(),
        space: space.to_string(),
        embedder: space_spec.embedder.clone(),
        tree_root: db.commitment(collection)?.tree_root,
        coarse_dim,
    };
    let out = hits
        .into_iter()
        .map(|h| OverlayHit {
            score_milli: h.score_milli(),
            collection: h.collection,
            key: h.key,
            id: h.id,
            payload: h.payload,
        })
        .collect();
    Ok((out, audit))
}
