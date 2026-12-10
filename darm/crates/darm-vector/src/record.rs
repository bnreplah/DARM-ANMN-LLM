//! Records and their content-addressed ids.
//!
//! Float rule (architecture A.2): vectors are the one place floats appear in
//! hashed data. NaN and infinities are rejected, `-0.0` hashes as `+0.0`,
//! every other `f32` is hashed as its IEEE-754 bit pattern, big endian.
//! Search results and indexes are never hashed.

use crate::db::EffectiveSpec;
use crate::error::{Result, VectorError};
use crate::jsonguard;
use crate::limits::{MAX_ATTRS, VectorLimits};
use crate::space::{VectorValue, float_bits};
use darm_core::Hash32;
use darm_core::canonical::Canonical;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Byte cap for [`RecordBody::from_json`] (floats print longer than they pack).
pub const MAX_RECORD_JSON_BYTES: usize = 2 * 1024 * 1024;
/// Nesting cap for [`RecordBody::from_json`].
pub const MAX_RECORD_JSON_DEPTH: usize = 8;

/// Content-addressed record id (domain `vector-record` over the canonical
/// bytes, which include the key).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RecordId(pub Hash32);

/// A record as supplied by a caller. UNTRUSTED until
/// [`RecordBody::validate`] has passed against the target collection; the
/// database does this on every write path.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordBody {
    /// Unique key in the collection, 1..=128 bytes, no control characters.
    pub key: String,
    /// Optional hash of the payload blob.
    #[serde(default)]
    pub payload: Option<Hash32>,
    /// At most 16 attributes (key `[a-z0-9_.-]{1,32}`, value at most 128 bytes).
    #[serde(default)]
    pub attrs: BTreeMap<String, String>,
    /// Vectors by space name.
    #[serde(default)]
    pub vectors: BTreeMap<String, VectorValue>,
}

fn invalid(msg: &str) -> VectorError {
    VectorError::InvalidRecord(msg.to_string())
}

fn no_control(text: &str) -> bool {
    text.chars().all(|c| !c.is_control())
}

pub(crate) fn valid_attr_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 32
        && key.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
        })
}

pub(crate) fn valid_attr_value(value: &str) -> bool {
    value.len() <= 128 && no_control(value)
}

fn len32(len: usize) -> Result<u32> {
    u32::try_from(len).map_err(|_| VectorError::LimitExceeded("length"))
}

fn encode_vector(c: &mut Canonical, value: &VectorValue) -> Result<()> {
    match value {
        VectorValue::Dense(values) => {
            c.u8(1).u32(len32(values.len())?);
            for &v in values {
                c.u32(float_bits(v)?);
            }
        }
        VectorValue::Sparse { indices, values } => {
            if indices.len() != values.len() {
                return Err(invalid("sparse length"));
            }
            let mut pairs = Vec::with_capacity(indices.len());
            let mut previous: Option<u32> = None;
            for (&index, &value) in indices.iter().zip(values) {
                if previous.is_some_and(|p| index <= p) {
                    return Err(invalid("sparse indices must ascend"));
                }
                previous = Some(index);
                if float_bits(value)? != 0 {
                    pairs.push((index, float_bits(value)?));
                }
            }
            c.u8(2).u32(len32(pairs.len())?);
            for (index, bits) in pairs {
                c.u32(index).u32(bits);
            }
        }
        VectorValue::Multi(vectors) => {
            let dim = vectors.first().map_or(0, Vec::len);
            c.u8(3).u32(len32(vectors.len())?).u32(len32(dim)?);
            for vector in vectors {
                if vector.len() != dim {
                    return Err(invalid("multi-vector rows differ in length"));
                }
                for &v in vector {
                    c.u32(float_bits(v)?);
                }
            }
        }
    }
    Ok(())
}

impl RecordBody {
    /// Canonical bytes, domain `vector-record` (architecture A.2).
    ///
    /// Equal logical content gives equal bytes regardless of insertion order
    /// (maps are sorted), `-0.0` equals `0.0`, sparse zeros are dropped, and
    /// NaN/inf fail with [`VectorError::NonFinite`].
    pub fn canonical(&self) -> Result<Vec<u8>> {
        let mut c = Canonical::new("vector-record");
        c.str(&self.key);
        c.opt_fixed32(self.payload.as_ref().map(Hash32::as_bytes));
        c.u32(len32(self.attrs.len())?);
        for (k, v) in &self.attrs {
            c.str(k).str(v);
        }
        c.u32(len32(self.vectors.len())?);
        for (space, value) in &self.vectors {
            c.str(space);
            encode_vector(&mut c, value)?;
        }
        Ok(c.finish())
    }

    /// Content id. Fails like [`RecordBody::canonical`] on non-finite values.
    pub fn id(&self) -> Result<RecordId> {
        Ok(RecordId(Hash32::digest(
            "vector-record",
            &self.canonical()?,
        )))
    }

    /// Rewrite into the stored form: `-0.0` to `+0.0`, sparse zeros dropped,
    /// NaN/inf rejected. The id is unchanged by this step.
    pub fn normalised(mut self) -> Result<Self> {
        let vectors = std::mem::take(&mut self.vectors);
        for (space, value) in vectors {
            self.vectors.insert(space, value.normalised()?);
        }
        Ok(self)
    }

    /// Cheap upper estimate of the canonical size, from lengths only, so
    /// oversized records are refused before anything is allocated.
    fn size_estimate(&self) -> usize {
        let mut size = 64usize.saturating_add(self.key.len());
        for (k, v) in &self.attrs {
            size = size
                .saturating_add(8)
                .saturating_add(k.len())
                .saturating_add(v.len());
        }
        for (space, value) in &self.vectors {
            let items = match value {
                VectorValue::Dense(v) => v.len(),
                VectorValue::Sparse { indices, .. } => indices.len().saturating_mul(2),
                VectorValue::Multi(vs) => vs
                    .iter()
                    .map(Vec::len)
                    .fold(vs.len(), usize::saturating_add),
            };
            size = size
                .saturating_add(16)
                .saturating_add(space.len())
                .saturating_add(items.saturating_mul(4));
        }
        size
    }

    /// Validate against the effective spec of the target collection.
    ///
    /// Threat model: the record is hostile (API caller, replayed log, remote
    /// import). Counts and lengths are bounded before any vector is walked;
    /// the canonical size is checked against `limits.max_record_bytes`.
    pub fn validate(&self, spec: &EffectiveSpec, limits: &VectorLimits) -> Result<()> {
        if self.key.is_empty() || self.key.len() > 128 || !no_control(&self.key) {
            return Err(invalid("key"));
        }
        if self.attrs.len() > MAX_ATTRS {
            return Err(VectorError::LimitExceeded("attrs per record"));
        }
        for (k, v) in &self.attrs {
            if !valid_attr_key(k) || !valid_attr_value(v) {
                return Err(invalid("attr"));
            }
        }
        if self.vectors.len() > limits.max_spaces {
            return Err(VectorError::LimitExceeded("spaces per record"));
        }
        if self.size_estimate() > limits.max_record_bytes.saturating_mul(2) {
            return Err(VectorError::LimitExceeded("record size"));
        }
        for (name, value) in &self.vectors {
            let space = spec
                .spaces
                .get(name)
                .ok_or_else(|| VectorError::UnknownSpace(name.clone()))?;
            check_value_counts(value, limits)?;
            value.validate_against(space)?;
        }
        if self.canonical()?.len() > limits.max_record_bytes {
            return Err(VectorError::LimitExceeded("record size"));
        }
        Ok(())
    }

    /// Parse a JSON record from untrusted bytes (byte cap, depth pre-scan,
    /// `deny_unknown_fields`). The result is not yet validated against a
    /// collection.
    pub fn from_json(bytes: &[u8]) -> Result<Self> {
        jsonguard::parse_bounded(bytes, MAX_RECORD_JSON_BYTES, MAX_RECORD_JSON_DEPTH)
            .map_err(VectorError::InvalidRecord)
    }

    /// Strict inverse of [`RecordBody::canonical`] (used by log replay).
    ///
    /// Threat model: bytes are hostile. Counts are checked against the bytes
    /// that remain before allocating, keys must be strictly ascending,
    /// trailing bytes are refused, and the decoded record must re-encode to
    /// exactly the input, so non-canonical forms cannot alias one id.
    pub fn from_canonical(bytes: &[u8]) -> Result<Self> {
        let prefix = Canonical::new("vector-record").finish();
        let rest = bytes
            .strip_prefix(prefix.as_slice())
            .ok_or_else(|| invalid("domain"))?;
        let mut reader = Reader { bytes: rest };
        let body = reader.record()?;
        if !reader.bytes.is_empty() {
            return Err(invalid("trailing bytes"));
        }
        if body.canonical()? != bytes {
            return Err(invalid("not canonical"));
        }
        Ok(body)
    }
}

fn check_value_counts(value: &VectorValue, limits: &VectorLimits) -> Result<()> {
    match value {
        VectorValue::Sparse { indices, .. } if indices.len() > limits.max_sparse_nnz => {
            Err(VectorError::LimitExceeded("sparse non-zeros"))
        }
        VectorValue::Multi(vectors) if vectors.len() > limits.max_multi_vecs => {
            Err(VectorError::LimitExceeded("multi-vector count"))
        }
        _ => Ok(()),
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if n > self.bytes.len() {
            return Err(invalid("truncated"));
        }
        let (head, tail) = self.bytes.split_at(n);
        self.bytes = tail;
        Ok(head)
    }

    fn u8(&mut self) -> Result<u8> {
        self.take(1)?
            .first()
            .copied()
            .ok_or_else(|| invalid("truncated"))
    }

    fn u32(&mut self) -> Result<u32> {
        let raw: [u8; 4] = self.take(4)?.try_into().map_err(|_| invalid("truncated"))?;
        Ok(u32::from_be_bytes(raw))
    }

    fn count(&mut self, max: usize, item_bytes: usize) -> Result<usize> {
        let n = usize::try_from(self.u32()?).unwrap_or(usize::MAX);
        if n > max || n.saturating_mul(item_bytes) > self.bytes.len() {
            return Err(invalid("count"));
        }
        Ok(n)
    }

    fn string(&mut self, max: usize) -> Result<String> {
        let n = self.count(max, 1)?;
        String::from_utf8(self.take(n)?.to_vec()).map_err(|_| invalid("utf8"))
    }

    fn floats(&mut self, n: usize) -> Result<Vec<f32>> {
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            let v = f32::from_bits(self.u32()?);
            if !v.is_finite() {
                return Err(VectorError::NonFinite);
            }
            out.push(v);
        }
        Ok(out)
    }

    fn record(&mut self) -> Result<RecordBody> {
        let key = self.string(128)?;
        let payload = match self.u8()? {
            0 => None,
            1 => {
                let raw: [u8; 32] = self
                    .take(32)?
                    .try_into()
                    .map_err(|_| invalid("truncated"))?;
                Some(Hash32(raw))
            }
            _ => return Err(invalid("payload tag")),
        };
        let mut attrs = BTreeMap::new();
        let n_attrs = self.count(MAX_ATTRS, 8)?;
        for _ in 0..n_attrs {
            let k = self.string(32)?;
            let v = self.string(128)?;
            if attrs.insert(k, v).is_some() {
                return Err(invalid("duplicate attr"));
            }
        }
        let mut vectors = BTreeMap::new();
        let n_vectors = self.count(VectorLimits::HARD.max_spaces, 5)?;
        for _ in 0..n_vectors {
            let space = self.string(32)?;
            let value = self.vector()?;
            if vectors.insert(space, value).is_some() {
                return Err(invalid("duplicate space"));
            }
        }
        Ok(RecordBody {
            key,
            payload,
            attrs,
            vectors,
        })
    }

    fn vector(&mut self) -> Result<VectorValue> {
        match self.u8()? {
            1 => {
                let n = self.count(VectorLimits::HARD.max_dim as usize, 4)?;
                Ok(VectorValue::Dense(self.floats(n)?))
            }
            2 => {
                let n = self.count(VectorLimits::HARD.max_sparse_nnz, 8)?;
                let mut indices = Vec::with_capacity(n);
                let mut values = Vec::with_capacity(n);
                for _ in 0..n {
                    indices.push(self.u32()?);
                    values.extend(self.floats(1)?);
                }
                Ok(VectorValue::Sparse { indices, values })
            }
            3 => {
                let rows = self.count(VectorLimits::HARD.max_multi_vecs, 0)?;
                let dim = self.count(VectorLimits::HARD.max_dim as usize, 0)?;
                if rows.saturating_mul(dim).saturating_mul(4) > self.bytes.len() {
                    return Err(invalid("count"));
                }
                let mut out = Vec::with_capacity(rows);
                for _ in 0..rows {
                    out.push(self.floats(dim)?);
                }
                Ok(VectorValue::Multi(out))
            }
            _ => Err(invalid("vector tag")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(key: &str) -> RecordBody {
        RecordBody {
            key: key.into(),
            payload: Some(Hash32::digest("t", b"p")),
            attrs: BTreeMap::from([("kind".to_string(), "note".to_string())]),
            vectors: BTreeMap::from([
                ("text".to_string(), VectorValue::Dense(vec![1.0, 2.0, 3.0])),
                (
                    "lex".to_string(),
                    VectorValue::Sparse {
                        indices: vec![2, 9],
                        values: vec![0.5, 1.5],
                    },
                ),
                (
                    "tok".to_string(),
                    VectorValue::Multi(vec![vec![1.0, 0.0], vec![0.0, 1.0]]),
                ),
            ]),
        }
    }

    #[test]
    fn id_ignores_insertion_order_and_negative_zero() {
        let a = body("k");
        let mut b = RecordBody {
            key: "k".into(),
            payload: a.payload,
            attrs: BTreeMap::new(),
            vectors: BTreeMap::new(),
        };
        for (k, v) in a.vectors.iter().rev() {
            b.vectors.insert(k.clone(), v.clone());
        }
        for (k, v) in a.attrs.iter().rev() {
            b.attrs.insert(k.clone(), v.clone());
        }
        assert_eq!(a.id(), b.id());
        let mut z1 = body("z");
        let mut z2 = body("z");
        z1.vectors
            .insert("text".into(), VectorValue::Dense(vec![0.0, 1.0, 1.0]));
        z2.vectors
            .insert("text".into(), VectorValue::Dense(vec![-0.0, 1.0, 1.0]));
        assert_eq!(z1.id(), z2.id());
        assert_ne!(body("a").id(), body("b").id());
    }

    #[test]
    fn non_finite_rejected() {
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut r = body("k");
            r.vectors
                .insert("text".into(), VectorValue::Dense(vec![bad, 0.0, 0.0]));
            assert_eq!(r.canonical(), Err(VectorError::NonFinite));
            assert!(r.id().is_err());
        }
    }

    #[test]
    fn sparse_zero_entries_do_not_change_id() {
        let mut a = body("k");
        let mut b = body("k");
        a.vectors.insert(
            "lex".into(),
            VectorValue::Sparse {
                indices: vec![2, 5, 9],
                values: vec![0.5, 0.0, 1.5],
            },
        );
        b.vectors.insert(
            "lex".into(),
            VectorValue::Sparse {
                indices: vec![2, 9],
                values: vec![0.5, 1.5],
            },
        );
        assert_eq!(a.id(), b.id());
    }

    #[test]
    fn canonical_roundtrip_and_strictness() {
        let r = body("k");
        let bytes = r.canonical().expect("canonical");
        assert_eq!(RecordBody::from_canonical(&bytes), Ok(r));
        let mut extra = bytes.clone();
        extra.push(0);
        assert!(RecordBody::from_canonical(&extra).is_err());
        for cut in 0..bytes.len() {
            assert!(RecordBody::from_canonical(&bytes[..cut]).is_err());
        }
    }

    #[test]
    fn json_is_bounded() {
        assert!(RecordBody::from_json(b"{\"key\":\"a\"}").is_ok());
        assert!(RecordBody::from_json(b"{\"key\":\"a\",\"zzz\":1}").is_err());
        let deep = format!("{{\"key\":{}}}", "[".repeat(10_000));
        assert!(RecordBody::from_json(deep.as_bytes()).is_err());
        assert!(RecordBody::from_json(&vec![b' '; MAX_RECORD_JSON_BYTES + 1]).is_err());
    }
}
