//! Named embedding spaces and vector values.

use crate::error::{Result, VectorError};
use crate::limits::VectorLimits;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Metric {
    Cosine,
    Dot,
    L2,
}

/// `I8` is accepted in specs but searched as f32 in v1 (see PLAN.md).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Quant {
    F32,
    I8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SpaceKind {
    Dense {
        dim: u32,
        metric: Metric,
        levels: Vec<u32>,
        quant: Quant,
    },
    Sparse {
        vocab: u32,
    },
    Multi {
        dim: u32,
        max_vecs: u16,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpaceSpec {
    /// `[a-z0-9_-]{1,32}`
    pub name: String,
    /// Embedder id, at most 64 bytes, part of the spec hash.
    pub embedder: String,
    pub kind: SpaceKind,
}

impl SpaceSpec {
    pub fn validate(&self, _limits: &VectorLimits) -> Result<()> {
        Err(VectorError::Unimplemented("SpaceSpec::validate"))
    }

    /// Canonical bytes of the spec (hashed into `spec_hash`).
    pub fn canonical(&self) -> Vec<u8> {
        Vec::new()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum VectorValue {
    Dense(Vec<f32>),
    Sparse { indices: Vec<u32>, values: Vec<f32> },
    Multi(Vec<Vec<f32>>),
}

impl VectorValue {
    pub fn validate_against(&self, _spec: &SpaceSpec) -> Result<()> {
        Err(VectorError::Unimplemented("VectorValue::validate_against"))
    }

    /// `-0.0` becomes `+0.0`; NaN and infinities are rejected.
    pub fn normalised(self) -> Result<Self> {
        Err(VectorError::Unimplemented("VectorValue::normalised"))
    }
}
