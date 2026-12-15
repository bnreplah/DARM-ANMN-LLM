//! Named embedding spaces and vector values.

use crate::error::{Result, VectorError};
use crate::limits::{MAX_LEVELS, VectorLimits};
use darm_core::canonical::Canonical;
use serde::{Deserialize, Serialize};

/// Dense similarity metric (all scored in f64 with a fixed order).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Metric {
    /// Cosine similarity (zero vectors score 0).
    Cosine,
    /// Dot product.
    Dot,
    /// Negative squared L2 distance.
    L2,
}

/// `I8` is accepted in specs but searched as f32 in v1 (see PLAN.md).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Quant {
    /// 32-bit float storage.
    F32,
    /// Accepted but not implemented as a separate store.
    I8,
}

/// Shape of a space.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SpaceKind {
    /// Fixed-dimension dense vectors with optional Matryoshka prefix levels.
    Dense {
        /// Dimension, `1..=max_dim`.
        dim: u32,
        /// Similarity metric.
        metric: Metric,
        /// Ascending prefix sizes ending at `dim` (at most 8), or empty.
        levels: Vec<u32>,
        /// Storage class.
        quant: Quant,
    },
    /// Sparse vectors over a vocabulary.
    Sparse {
        /// Indices must be below this.
        vocab: u32,
    },
    /// A set of equal-length token vectors.
    Multi {
        /// Dimension of each token vector.
        dim: u32,
        /// Most token vectors per value.
        max_vecs: u16,
    },
}

/// A named embedding space. Untrusted when received; call
/// [`SpaceSpec::validate`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpaceSpec {
    /// `[a-z0-9_-]{1,32}`
    pub name: String,
    /// Embedder id, at most 64 bytes, part of the spec hash.
    pub embedder: String,
    /// Shape.
    pub kind: SpaceKind,
}

/// `[a-z0-9_-]{1,32}` (space names and path segments).
pub(crate) fn valid_space_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

fn valid_embedder_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/' | b':'))
}

fn invalid(msg: &str) -> VectorError {
    VectorError::InvalidSpace(msg.to_string())
}

impl SpaceSpec {
    /// Check a spec received from an untrusted caller.
    ///
    /// Threat model: every field is hostile. Names, ids, dimensions and level
    /// lists are bounded by `limits` and the fixed ceilings before use.
    pub fn validate(&self, limits: &VectorLimits) -> Result<()> {
        if !valid_space_name(&self.name) {
            return Err(invalid("name"));
        }
        if !valid_embedder_id(&self.embedder) {
            return Err(invalid("embedder id"));
        }
        match &self.kind {
            SpaceKind::Dense { dim, levels, .. } => {
                check_dim(*dim, limits)?;
                check_levels(*dim, levels)
            }
            SpaceKind::Sparse { vocab } => {
                if *vocab == 0 {
                    return Err(invalid("sparse vocab"));
                }
                Ok(())
            }
            SpaceKind::Multi { dim, max_vecs } => {
                check_dim(*dim, limits)?;
                let max = usize::from(*max_vecs);
                if max == 0 || max > limits.max_multi_vecs {
                    return Err(VectorError::LimitExceeded("multi-vector count"));
                }
                Ok(())
            }
        }
    }

    /// Canonical bytes of the spec (hashed into `spec_hash`).
    pub fn canonical(&self) -> Vec<u8> {
        let mut c = Canonical::new("vector-space");
        c.str(&self.name).str(&self.embedder);
        match &self.kind {
            SpaceKind::Dense {
                dim,
                metric,
                levels,
                quant,
            } => {
                c.u8(1).u32(*dim);
                c.u8(match metric {
                    Metric::Cosine => 1,
                    Metric::Dot => 2,
                    Metric::L2 => 3,
                });
                c.u32(u32::try_from(levels.len()).unwrap_or(u32::MAX));
                for level in levels {
                    c.u32(*level);
                }
                c.u8(match quant {
                    Quant::F32 => 1,
                    Quant::I8 => 2,
                });
            }
            SpaceKind::Sparse { vocab } => {
                c.u8(2).u32(*vocab);
            }
            SpaceKind::Multi { dim, max_vecs } => {
                c.u8(3).u32(*dim).u16(*max_vecs);
            }
        }
        c.finish()
    }

    /// Embedding dimension for dense and multi spaces.
    pub fn dim(&self) -> Option<u32> {
        match &self.kind {
            SpaceKind::Dense { dim, .. } | SpaceKind::Multi { dim, .. } => Some(*dim),
            SpaceKind::Sparse { .. } => None,
        }
    }
}

fn check_dim(dim: u32, limits: &VectorLimits) -> Result<()> {
    if dim == 0 {
        return Err(invalid("dim is zero"));
    }
    if dim > limits.max_dim {
        return Err(VectorError::LimitExceeded("dimension"));
    }
    Ok(())
}

fn check_levels(dim: u32, levels: &[u32]) -> Result<()> {
    if levels.len() > MAX_LEVELS {
        return Err(VectorError::LimitExceeded("matryoshka levels"));
    }
    let mut previous = 0u32;
    for &level in levels {
        if level <= previous || level > dim {
            return Err(invalid("levels must ascend within 1..=dim"));
        }
        previous = level;
    }
    if let Some(&last) = levels.last()
        && last != dim
    {
        return Err(invalid("last level must equal dim"));
    }
    Ok(())
}

/// A vector value. Untrusted until [`VectorValue::validate_against`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum VectorValue {
    /// Dense vector.
    Dense(Vec<f32>),
    /// Sparse vector with strictly ascending indices.
    Sparse {
        /// Non-zero positions, strictly ascending, below the vocabulary.
        indices: Vec<u32>,
        /// Values, same length as `indices`.
        values: Vec<f32>,
    },
    /// Token vectors, all of equal length.
    Multi(Vec<Vec<f32>>),
}

/// `+0.0` for any zero, the IEEE bit pattern otherwise; rejects NaN/inf.
pub(crate) fn float_bits(value: f32) -> Result<u32> {
    if !value.is_finite() {
        return Err(VectorError::NonFinite);
    }
    if value == 0.0 {
        Ok(0)
    } else {
        Ok(value.to_bits())
    }
}

fn check_finite(values: &[f32]) -> Result<()> {
    if values.iter().all(|v| v.is_finite()) {
        Ok(())
    } else {
        Err(VectorError::NonFinite)
    }
}

fn dim_mismatch(expected: u32, got: usize) -> VectorError {
    VectorError::DimensionMismatch {
        expected,
        got: u32::try_from(got).unwrap_or(u32::MAX),
    }
}

impl VectorValue {
    /// Check shape, bounds and finiteness against `spec`.
    ///
    /// Threat model: the value is hostile. Lengths are compared with the spec
    /// before any element is touched; ceilings (512 non-zeros, 64 token
    /// vectors) apply even when the caller's `VectorLimits` are looser.
    pub fn validate_against(&self, spec: &SpaceSpec) -> Result<()> {
        match (self, &spec.kind) {
            (Self::Dense(values), SpaceKind::Dense { dim, .. }) => {
                if values.len() != usize::try_from(*dim).unwrap_or(usize::MAX) {
                    return Err(dim_mismatch(*dim, values.len()));
                }
                check_finite(values)
            }
            (Self::Sparse { indices, values }, SpaceKind::Sparse { vocab }) => {
                validate_sparse(indices, values, *vocab)
            }
            (Self::Multi(vectors), SpaceKind::Multi { dim, max_vecs }) => {
                if vectors.is_empty() || vectors.len() > usize::from(*max_vecs) {
                    return Err(VectorError::LimitExceeded("multi-vector count"));
                }
                for vector in vectors {
                    if vector.len() != usize::try_from(*dim).unwrap_or(usize::MAX) {
                        return Err(dim_mismatch(*dim, vector.len()));
                    }
                    check_finite(vector)?;
                }
                Ok(())
            }
            _ => Err(VectorError::InvalidRecord(format!(
                "value kind does not match space {:?}",
                spec.name
            ))),
        }
    }

    /// `-0.0` becomes `+0.0`; NaN and infinities are rejected; explicit zero
    /// entries of a sparse vector are dropped (the canonical form has none).
    pub fn normalised(self) -> Result<Self> {
        match self {
            Self::Dense(mut values) => {
                clean(&mut values)?;
                Ok(Self::Dense(values))
            }
            Self::Sparse { indices, values } => {
                if indices.len() != values.len() {
                    return Err(VectorError::InvalidRecord("sparse length".into()));
                }
                let mut out_i = Vec::with_capacity(indices.len());
                let mut out_v = Vec::with_capacity(values.len());
                for (index, value) in indices.into_iter().zip(values) {
                    float_bits(value)?;
                    if value != 0.0 {
                        out_i.push(index);
                        out_v.push(value);
                    }
                }
                Ok(Self::Sparse {
                    indices: out_i,
                    values: out_v,
                })
            }
            Self::Multi(mut vectors) => {
                for vector in &mut vectors {
                    clean(vector)?;
                }
                Ok(Self::Multi(vectors))
            }
        }
    }
}

fn clean(values: &mut [f32]) -> Result<()> {
    for value in values {
        if !value.is_finite() {
            return Err(VectorError::NonFinite);
        }
        if *value == 0.0 {
            *value = 0.0;
        }
    }
    Ok(())
}

fn validate_sparse(indices: &[u32], values: &[f32], vocab: u32) -> Result<()> {
    if indices.len() != values.len() {
        return Err(VectorError::InvalidRecord("sparse length".into()));
    }
    if indices.len() > crate::limits::VectorLimits::HARD.max_sparse_nnz {
        return Err(VectorError::LimitExceeded("sparse non-zeros"));
    }
    let mut previous: Option<u32> = None;
    for &index in indices {
        if index >= vocab || previous.is_some_and(|p| index <= p) {
            return Err(VectorError::InvalidRecord(
                "sparse indices must ascend below vocab".into(),
            ));
        }
        previous = Some(index);
    }
    check_finite(values)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dense_spec(dim: u32, levels: Vec<u32>) -> SpaceSpec {
        SpaceSpec {
            name: "text".into(),
            embedder: "darm-hash/512".into(),
            kind: SpaceKind::Dense {
                dim,
                metric: Metric::Cosine,
                levels,
                quant: Quant::F32,
            },
        }
    }

    #[test]
    fn level_rules() {
        let l = VectorLimits::default();
        assert!(dense_spec(8, vec![2, 4, 8]).validate(&l).is_ok());
        assert!(dense_spec(8, vec![]).validate(&l).is_ok());
        assert!(dense_spec(8, vec![4, 2, 8]).validate(&l).is_err());
        assert!(dense_spec(8, vec![2, 4]).validate(&l).is_err());
        assert!(dense_spec(8, vec![0, 8]).validate(&l).is_err());
        assert!(dense_spec(8, vec![2, 2, 8]).validate(&l).is_err());
        assert!(dense_spec(8, vec![9]).validate(&l).is_err());
        assert!(dense_spec(0, vec![]).validate(&l).is_err());
        assert_eq!(
            dense_spec(l.max_dim + 1, vec![]).validate(&l),
            Err(VectorError::LimitExceeded("dimension"))
        );
    }

    #[test]
    fn name_and_embedder_rules() {
        let l = VectorLimits::default();
        let mut s = dense_spec(4, vec![]);
        s.name = "Bad Name".into();
        assert!(s.validate(&l).is_err());
        let mut s = dense_spec(4, vec![]);
        s.embedder = "x".repeat(65);
        assert!(s.validate(&l).is_err());
        let mut s = dense_spec(4, vec![]);
        s.embedder = String::new();
        assert!(s.validate(&l).is_err());
    }

    #[test]
    fn value_validation_and_normalisation() {
        let spec = dense_spec(3, vec![]);
        assert!(
            VectorValue::Dense(vec![1.0, 2.0, 3.0])
                .validate_against(&spec)
                .is_ok()
        );
        assert!(matches!(
            VectorValue::Dense(vec![1.0]).validate_against(&spec),
            Err(VectorError::DimensionMismatch { .. })
        ));
        assert_eq!(
            VectorValue::Dense(vec![f32::NAN, 0.0, 0.0]).validate_against(&spec),
            Err(VectorError::NonFinite)
        );
        let n = VectorValue::Dense(vec![-0.0, 1.0, 2.0]).normalised();
        match n {
            Ok(VectorValue::Dense(v)) => assert_eq!(v[0].to_bits(), 0),
            other => panic!("unexpected {other:?}"),
        }
        assert!(
            VectorValue::Dense(vec![f32::INFINITY, 0.0, 0.0])
                .normalised()
                .is_err()
        );
    }

    #[test]
    fn sparse_rules() {
        let spec = SpaceSpec {
            name: "lex".into(),
            embedder: "bm/1".into(),
            kind: SpaceKind::Sparse { vocab: 10 },
        };
        let ok = VectorValue::Sparse {
            indices: vec![1, 5],
            values: vec![1.0, 2.0],
        };
        assert!(ok.validate_against(&spec).is_ok());
        for bad in [
            VectorValue::Sparse {
                indices: vec![5, 1],
                values: vec![1.0, 2.0],
            },
            VectorValue::Sparse {
                indices: vec![1, 1],
                values: vec![1.0, 2.0],
            },
            VectorValue::Sparse {
                indices: vec![10],
                values: vec![1.0],
            },
            VectorValue::Sparse {
                indices: vec![1],
                values: vec![],
            },
        ] {
            assert!(bad.validate_against(&spec).is_err());
        }
        let z = VectorValue::Sparse {
            indices: vec![1, 2],
            values: vec![0.0, 3.0],
        }
        .normalised();
        assert_eq!(
            z,
            Ok(VectorValue::Sparse {
                indices: vec![2],
                values: vec![3.0]
            })
        );
    }
}
