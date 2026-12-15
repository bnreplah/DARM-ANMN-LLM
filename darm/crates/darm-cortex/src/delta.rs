//! Mergeable reinforcement state. Per `(edge, origin, epoch, cause)` a
//! grow-only counter; merge is `max`, so merges are commutative, associative
//! and idempotent and replicas converge in any order.
//!
//! Threat model: batches and observations arrive from peers and are hostile.
//! Decoding bounds the size before parsing and the entry count before
//! allocating; validation demands a canonical (strictly ascending) form;
//! verification checks the origin's signature over the canonical bytes. Time
//! is never read: epochs are carried in the data.
//!
//! Security contract: `decode` / `from_bytes` accept untrusted bytes and do NOT
//! authenticate; `SignedDeltaBatch::verify` (structure, then strict ed25519
//! over every field, namespace included) must pass before any counter is merged, and
//! `Cortex::merge` does that. Signatures bind the origin and every entry but
//! the namespace they were made for: both records carry a 32-byte `namespace`
//! inside the signed bytes, and a `Cortex` rejects any record whose namespace is
//! not its own (`Cortex::with_namespace`), so a record signed for one namespace
//! cannot be replayed into another.

use crate::error::{CortexError, Result};
use crate::graph::Observation;
use darm_core::canonical::Canonical;
use darm_core::{Hash32, NodeId, NodeIdentity, Signature};
use serde::{Deserialize, Serialize};

/// Most entries in one batch.
pub const MAX_BATCH_ENTRIES: usize = 512;
/// Ceiling for one `total_milli` in a batch (local caps are far lower).
pub const MAX_TOTAL_MILLI: u32 = 1_000_000;
/// Largest encoded signed batch accepted by the decoders.
pub const MAX_SIGNED_BATCH_BYTES: usize = 64 * 1024;

/// What a graph node identifies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    /// A catalog segment id.
    Segment,
    /// A concept id.
    Concept,
    /// A vector record id.
    VectorRecord,
}

impl NodeKind {
    fn code(self) -> u8 {
        match self {
            Self::Segment => 0,
            Self::Concept => 1,
            Self::VectorRecord => 2,
        }
    }

    fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Segment),
            1 => Some(Self::Concept),
            2 => Some(Self::VectorRecord),
            _ => None,
        }
    }
}

/// A node of the pathway graph: kind plus content id. Ordered kind first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct GraphNode {
    /// Node kind.
    pub kind: NodeKind,
    /// Content-addressed id.
    pub id: Hash32,
}

/// Undirected learned pathway; endpoints stored in ascending order.
///
/// SECURITY: fields are public and `Deserialize`, so a value from outside may
/// be non-canonical. Every entry point of this crate re-checks
/// [`EdgeKey::is_canonical`]; build keys with [`EdgeKey::new`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct EdgeKey {
    /// Lower endpoint.
    pub a: GraphNode,
    /// Higher endpoint.
    pub b: GraphNode,
}

impl EdgeKey {
    /// Canonicalises order; rejects self-loops.
    pub fn new(x: GraphNode, y: GraphNode) -> Result<Self> {
        match x.cmp(&y) {
            std::cmp::Ordering::Less => Ok(Self { a: x, b: y }),
            std::cmp::Ordering::Greater => Ok(Self { a: y, b: x }),
            std::cmp::Ordering::Equal => Err(CortexError::Rejected("self-loop edge")),
        }
    }

    /// True when `a < b` (the form `new` produces). Deserialized keys must be
    /// checked with this before use.
    pub fn is_canonical(&self) -> bool {
        self.a < self.b
    }

    pub(crate) fn encode(&self, c: &mut Canonical) {
        for n in [&self.a, &self.b] {
            c.u8(n.kind.code()).fixed32(n.id.as_bytes());
        }
    }
}

/// Why a pathway was reinforced. Outcomes reuse the existing
/// `darm_memory_outcome` / pheromone signals; nothing new is invented.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cause {
    /// Both items were retrieved for one query.
    CoRetrieved,
    /// Both items were cited together.
    CoCited,
    /// The pair was part of an answer with a positive outcome.
    PositiveOutcome,
}

impl Cause {
    fn code(self) -> u8 {
        match self {
            Self::CoRetrieved => 0,
            Self::CoCited => 1,
            Self::PositiveOutcome => 2,
        }
    }

    fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::CoRetrieved),
            1 => Some(Self::CoCited),
            2 => Some(Self::PositiveOutcome),
            _ => None,
        }
    }
}

/// Fixed-point weight in milli units, saturating at [`Weight::CAP`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
pub struct Weight(pub u32);

impl Weight {
    /// Saturation ceiling for any weight.
    pub const CAP: u32 = 10_000;

    /// Clamp `v` to [`Weight::CAP`]; never fails.
    pub fn saturating(v: u64) -> Self {
        Self(u32::try_from(v.min(u64::from(Self::CAP))).unwrap_or(Self::CAP))
    }
}

/// One cumulative counter of a batch. Untrusted when decoded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeltaEntry {
    /// Canonical edge.
    pub edge: EdgeKey,
    /// Epoch the counter belongs to (`<=` the batch epoch).
    pub epoch: u64,
    /// Reinforcement cause.
    pub cause: Cause,
    /// Cumulative total this origin has contributed for (edge, epoch, cause).
    pub total_milli: u32,
}

/// What a node publishes: its own counters only, signed by its identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeltaBatch {
    /// Namespace this batch is for; inside the signed bytes.
    pub namespace: Hash32,
    /// Node whose counters these are; must equal the signer.
    pub origin: NodeId,
    /// Epoch at which the batch was cut.
    pub epoch: u64,
    /// At most [`MAX_BATCH_ENTRIES`] entries, strictly ascending by
    /// `(edge, epoch, cause)`, each `epoch <= batch.epoch`, `total_milli > 0`.
    pub entries: Vec<DeltaEntry>,
}

/// A batch plus the origin's signature over its canonical bytes. Untrusted
/// until [`SignedDeltaBatch::verify`] passes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedDeltaBatch {
    /// The signed content.
    pub batch: DeltaBatch,
    /// Signature by `batch.origin`.
    pub signature: Signature,
}

fn entry_key(e: &DeltaEntry) -> (EdgeKey, u64, Cause) {
    (e.edge, e.epoch, e.cause)
}

impl DeltaBatch {
    /// Canonical bytes, domain `cortex-delta`.
    pub fn canonical(&self) -> Vec<u8> {
        let mut c = Canonical::new("cortex-delta");
        c.fixed32(self.namespace.as_bytes())
            .fixed32(self.origin.as_bytes())
            .u64(self.epoch)
            .u32(u32::try_from(self.entries.len()).unwrap_or(u32::MAX));
        for e in &self.entries {
            e.edge.encode(&mut c);
            c.u64(e.epoch).u8(e.cause.code()).u32(e.total_milli);
        }
        c.finish()
    }

    /// Local, trusted use (before signing). Sort entries into canonical order, merging duplicates with `max`.
    pub fn normalise(&mut self) {
        self.entries.sort_by_key(entry_key);
        let mut out: Vec<DeltaEntry> = Vec::with_capacity(self.entries.len());
        for e in self.entries.drain(..) {
            match out.last_mut() {
                Some(last) if entry_key(last) == entry_key(&e) => {
                    last.total_milli = last.total_milli.max(e.total_milli);
                }
                _ => out.push(e),
            }
        }
        self.entries = out;
    }

    /// Structural validation; fails closed. Checks count, canonical edges,
    /// epochs, total range and strict ascending order. Does not authenticate.
    pub fn validate(&self) -> Result<()> {
        if self.entries.len() > MAX_BATCH_ENTRIES {
            return Err(CortexError::LimitExceeded("batch entries"));
        }
        let mut prev: Option<(EdgeKey, u64, Cause)> = None;
        for e in &self.entries {
            if !e.edge.is_canonical() {
                return Err(CortexError::Rejected("edge not canonical"));
            }
            if e.epoch > self.epoch {
                return Err(CortexError::Rejected("entry epoch after batch epoch"));
            }
            if e.total_milli == 0 || e.total_milli > MAX_TOTAL_MILLI {
                return Err(CortexError::Rejected("entry total out of range"));
            }
            let k = entry_key(e);
            if prev.is_some_and(|p| p >= k) {
                return Err(CortexError::Rejected("entries not strictly ascending"));
            }
            prev = Some(k);
        }
        Ok(())
    }

    /// Decode canonical bytes (untrusted; does not validate order or
    /// authenticate; call `validate`/`verify`). Hostile input: size is checked before any
    /// parsing and the count before allocation; never panics.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let mut r = Reader::new(bytes)?;
        let batch = r.batch()?;
        r.finish()?;
        Ok(batch)
    }

    /// Digest identifying this exact batch (evidence key).
    pub fn digest(&self) -> Hash32 {
        Hash32::digest("cortex-delta-id", &self.canonical())
    }
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Result<Self> {
        if buf.len() > MAX_SIGNED_BATCH_BYTES {
            return Err(CortexError::LimitExceeded("encoded batch too large"));
        }
        Ok(Self { buf, pos: 0 })
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or(CortexError::Rejected("truncated"))?;
        let s = self
            .buf
            .get(self.pos..end)
            .ok_or(CortexError::Rejected("truncated"))?;
        self.pos = end;
        Ok(s)
    }

    fn arr<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut out = [0u8; N];
        out.copy_from_slice(self.take(N)?);
        Ok(out)
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.arr::<1>()?[0])
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.arr()?))
    }

    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_be_bytes(self.arr()?))
    }

    fn node(&mut self) -> Result<GraphNode> {
        let kind = NodeKind::from_code(self.u8()?).ok_or(CortexError::Rejected("bad node kind"))?;
        Ok(GraphNode {
            kind,
            id: Hash32(self.arr()?),
        })
    }

    fn entry(&mut self) -> Result<DeltaEntry> {
        let a = self.node()?;
        let b = self.node()?;
        let epoch = self.u64()?;
        let cause = Cause::from_code(self.u8()?).ok_or(CortexError::Rejected("bad cause"))?;
        Ok(DeltaEntry {
            edge: EdgeKey { a, b },
            epoch,
            cause,
            total_milli: self.u32()?,
        })
    }

    fn batch(&mut self) -> Result<DeltaBatch> {
        let header = Canonical::new("cortex-delta");
        let want = header.as_bytes();
        if self.take(want.len())? != want {
            return Err(CortexError::Rejected("bad domain"));
        }
        let namespace = Hash32(self.arr()?);
        let origin = NodeId(self.arr()?);
        let epoch = self.u64()?;
        let count = usize::try_from(self.u32()?).unwrap_or(usize::MAX);
        if count > MAX_BATCH_ENTRIES {
            return Err(CortexError::LimitExceeded("batch entries"));
        }
        let mut entries = Vec::with_capacity(count);
        for _ in 0..count {
            entries.push(self.entry()?);
        }
        Ok(DeltaBatch {
            namespace,
            origin,
            epoch,
            entries,
        })
    }

    fn finish(&self) -> Result<()> {
        if self.pos == self.buf.len() {
            Ok(())
        } else {
            Err(CortexError::Rejected("trailing bytes"))
        }
    }
}

impl SignedDeltaBatch {
    /// Local use only. Sign `batch` (normalised and validated first). The identity must be the origin.
    pub fn sign(identity: &NodeIdentity, mut batch: DeltaBatch) -> Result<Self> {
        if identity.node_id() != batch.origin {
            return Err(CortexError::Rejected("signer is not the batch origin"));
        }
        batch.normalise();
        batch.validate()?;
        let signature = identity.sign(&batch.canonical());
        Ok(Self { batch, signature })
    }

    /// Structure then strict signature; must pass before any counter is
    /// merged. Safe on untrusted input; cost is one ed25519 verification.
    pub fn verify(&self) -> Result<()> {
        self.batch.validate()?;
        self.batch
            .origin
            .verify(&self.batch.canonical(), &self.signature)
            .map_err(|_| CortexError::Verification("batch signature"))
    }

    /// Wire bytes (output only): canonical batch, tag 0 (ed25519), 64 signature bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = self.batch.canonical();
        let Signature::Ed25519(sig) = &self.signature;
        out.push(0);
        out.extend_from_slice(sig);
        out
    }

    /// Decode untrusted wire bytes (at most [`MAX_SIGNED_BATCH_BYTES`]; entry
    /// count checked before allocation); does NOT verify. Never panics.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let mut r = Reader::new(bytes)?;
        let batch = r.batch()?;
        if r.u8()? != 0 {
            return Err(CortexError::Rejected("unknown signature tag"));
        }
        let sig = r.arr::<64>()?;
        r.finish()?;
        Ok(Self {
            batch,
            signature: Signature::Ed25519(sig),
        })
    }

    /// Digest of the exact signed bytes (evidence key).
    pub fn digest(&self) -> Hash32 {
        Hash32::digest("cortex-signed-batch", &self.to_bytes())
    }
}

/// A reinforcement event signed by the author for one epoch. Replays are
/// rejected by digest within the epoch and by epoch afterwards.
///
/// SECURITY: the signature covers namespace, author, edge, cause and epoch,
/// with domain `cortex-observation`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedObservation {
    /// Namespace signed for; must equal the receiving cortex's namespace.
    pub namespace: Hash32,
    /// The event.
    pub observation: Observation,
    /// Epoch the author signed for; must be the open epoch when applied.
    pub epoch: u64,
    /// Signature by `observation.author`.
    pub signature: Signature,
}

impl SignedObservation {
    fn message(namespace: &Hash32, observation: &Observation, epoch: u64) -> Vec<u8> {
        let mut c = Canonical::new("cortex-observation");
        c.fixed32(namespace.as_bytes())
            .fixed32(observation.author.as_bytes());
        observation.edge.encode(&mut c);
        c.u8(observation.cause.code()).u64(epoch);
        c.finish()
    }

    /// Sign an observation for `epoch` in `namespace`; the identity must be
    /// the author.
    pub fn sign(
        identity: &NodeIdentity,
        namespace: Hash32,
        observation: Observation,
        epoch: u64,
    ) -> Result<Self> {
        if identity.node_id() != observation.author {
            return Err(CortexError::Rejected("signer is not the author"));
        }
        let signature = identity.sign(&Self::message(&namespace, &observation, epoch));
        Ok(Self {
            namespace,
            observation,
            epoch,
            signature,
        })
    }

    /// Check the edge is canonical and the author's strict signature.
    /// Safe on untrusted input.
    pub fn verify(&self) -> Result<()> {
        if !self.observation.edge.is_canonical() {
            return Err(CortexError::Rejected("edge not canonical"));
        }
        self.observation
            .author
            .verify(
                &Self::message(&self.namespace, &self.observation, self.epoch),
                &self.signature,
            )
            .map_err(|_| CortexError::Verification("observation signature"))
    }

    /// Digest identifying this exact signed event (evidence key).
    pub fn digest(&self) -> Hash32 {
        let mut m = Self::message(&self.namespace, &self.observation, self.epoch);
        let Signature::Ed25519(sig) = &self.signature;
        m.extend_from_slice(sig);
        Hash32::digest("cortex-observation-id", &m)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(n: u8) -> GraphNode {
        GraphNode {
            kind: NodeKind::Segment,
            id: Hash32::digest("t", &[n]),
        }
    }

    fn batch(origin: NodeId) -> DeltaBatch {
        let mut b = DeltaBatch {
            namespace: Hash32::ZERO,
            origin,
            epoch: 5,
            entries: vec![
                DeltaEntry {
                    edge: EdgeKey::new(node(2), node(1)).unwrap(),
                    epoch: 5,
                    cause: Cause::CoCited,
                    total_milli: 300,
                },
                DeltaEntry {
                    edge: EdgeKey::new(node(3), node(1)).unwrap(),
                    epoch: 4,
                    cause: Cause::CoRetrieved,
                    total_milli: 100,
                },
            ],
        };
        b.normalise();
        b
    }

    #[test]
    fn edge_key_canonicalises_and_rejects_loops() {
        assert_eq!(
            EdgeKey::new(node(1), node(2)).unwrap(),
            EdgeKey::new(node(2), node(1)).unwrap()
        );
        assert!(EdgeKey::new(node(1), node(1)).is_err());
    }

    #[test]
    fn sign_verify_and_bytes_roundtrip() {
        let id = NodeIdentity::from_secret_bytes(&[7; 32]);
        let signed = SignedDeltaBatch::sign(&id, batch(id.node_id())).unwrap();
        signed.verify().unwrap();
        let bytes = signed.to_bytes();
        let back = SignedDeltaBatch::from_bytes(&bytes).unwrap();
        assert_eq!(back, signed);
        back.verify().unwrap();
        assert_eq!(
            DeltaBatch::decode(&signed.batch.canonical()).unwrap(),
            signed.batch
        );
        // Any flipped byte either fails to decode or fails verification.
        for i in 0..bytes.len() {
            let mut t = bytes.clone();
            t[i] ^= 1;
            if let Ok(s) = SignedDeltaBatch::from_bytes(&t) {
                assert!(s.verify().is_err(), "byte {i}");
            }
        }
    }

    #[test]
    fn wrong_signer_and_noncanonical_rejected() {
        let a = NodeIdentity::from_secret_bytes(&[1; 32]);
        let b = NodeIdentity::from_secret_bytes(&[2; 32]);
        assert!(SignedDeltaBatch::sign(&a, batch(b.node_id())).is_err());
        let mut bad = batch(a.node_id());
        bad.entries.reverse();
        assert!(bad.validate().is_err());
        let mut bad = batch(a.node_id());
        bad.entries[0].epoch = 99;
        assert!(bad.validate().is_err());
        let mut bad = batch(a.node_id());
        bad.entries[0].total_milli = 0;
        assert!(bad.validate().is_err());
        let mut bad = batch(a.node_id());
        bad.entries.push(bad.entries[0].clone());
        assert!(bad.validate().is_err());
    }

    #[test]
    fn decoder_never_panics_on_garbage() {
        let id = NodeIdentity::from_secret_bytes(&[3; 32]);
        let good = SignedDeltaBatch::sign(&id, batch(id.node_id()))
            .unwrap()
            .to_bytes();
        let mut seed = Hash32::digest("seed", b"cortex");
        for round in 0..20_000u32 {
            seed = Hash32::digest("seed", seed.as_bytes());
            let s = seed.as_bytes();
            let len = usize::from(s[0]) * 3 + usize::from(s[1] % 7);
            let mut v: Vec<u8> = (0..len).map(|i| s[i % 32] ^ (i as u8)).collect();
            if round % 2 == 0 {
                // mutate a valid frame instead of pure noise
                v = good.clone();
                let at = usize::from(s[2]) % v.len();
                v[at] = s[3];
                v.truncate(usize::from(s[4]) % (v.len() + 1));
            }
            let _ = DeltaBatch::decode(&v);
            let _ = SignedDeltaBatch::from_bytes(&v);
        }
        // A count field claiming a huge list fails before allocating.
        let mut huge = batch(id.node_id());
        huge.entries.clear();
        let mut bytes = huge.canonical();
        let n = bytes.len();
        bytes[n - 4..].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(matches!(
            DeltaBatch::decode(&bytes),
            Err(CortexError::LimitExceeded(_))
        ));
        assert!(DeltaBatch::decode(&vec![0u8; MAX_SIGNED_BATCH_BYTES + 1]).is_err());
    }
}
