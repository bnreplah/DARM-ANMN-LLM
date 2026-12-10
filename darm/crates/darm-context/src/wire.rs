//! Channel `darm.ctx.v1` messages (JSON). Adverts are deferred (PLAN.md):
//! the plugin supplies the peer list.

use crate::head::{BlobProof, SignedHead};
use crate::namespace::NamespaceName;
use crate::reference::ContextId;
use crate::store::CatalogEntry;
use darm_core::Hash32;
use darm_core::merkle::Proof;
use serde::{Deserialize, Serialize};

pub const CTX_CHANNEL: &str = "darm.ctx.v1";
pub const MAX_CTX_MESSAGE_BYTES: usize = 1024 * 1024;
pub const MAX_WANT_CHUNKS: usize = 8;
pub const MAX_HAVE_IDS: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProofWire {
    pub chunk_count: u32,
    pub proof: Proof,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobProofWire {
    pub entry: CatalogEntry,
    pub proof: Proof,
}

impl From<BlobProof> for BlobProofWire {
    fn from(value: BlobProof) -> Self {
        Self {
            entry: value.entry,
            proof: value.proof,
        }
    }
}

/// One verified-on-receipt chunk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChunkMsg {
    pub ns: NamespaceName,
    pub entry: CatalogEntry,
    pub index: u32,
    /// Base64, at most 22 KiB.
    pub data_b64: String,
    pub proof: ProofWire,
    pub head: Option<SignedHead>,
    pub blob_proof: Option<BlobProofWire>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CtxWire {
    Head {
        head: Box<SignedHead>,
    },
    /// At most 256 buckets.
    Digest {
        ns: NamespaceName,
        buckets: Vec<(u8, Hash32)>,
    },
    /// At most [`MAX_HAVE_IDS`].
    Have {
        ns: NamespaceName,
        ids: Vec<ContextId>,
    },
    /// At most [`MAX_WANT_CHUNKS`] chunks.
    Want {
        ns: NamespaceName,
        id: ContextId,
        chunks: Vec<u32>,
    },
    Chunk(Box<ChunkMsg>),
    Busy {
        retry_after_ms: u32,
    },
    Deny {
        code: u8,
    },
}

/// Nesting limit for `darm.ctx.v1` JSON (the deepest legitimate message is
/// a chunk with a blob proof, about 7 levels).
pub const MAX_CTX_JSON_DEPTH: usize = 16;
/// Base64 text of one chunk (16 KiB of data is 21 848 characters).
pub const MAX_CHUNK_B64_CHARS: usize = 22 * 1024;
/// Merkle path length accepted in a chunk proof (1024 chunks need 10).
pub const MAX_CHUNK_PROOF_PATH: usize = 16;
/// Merkle path length accepted in a catalog blob proof.
pub const MAX_BLOB_PROOF_PATH: usize = 40;
/// Digest buckets per message.
pub const MAX_DIGEST_BUCKETS: usize = 256;
/// Longest `Busy` back-off a peer may ask for.
pub const MAX_BUSY_MS: u32 = 3_600_000;

fn b64_value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Length in bytes of the standard-alphabet, padded base64 text `text`, or
/// `None` when it is not strictly well formed (no whitespace, length a
/// multiple of 4, padding only at the end, canonical trailing bits).
/// Allocation free.
pub fn base64_decoded_len(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    if bytes.len() % 4 != 0 {
        return None;
    }
    let pad = bytes.iter().rev().take_while(|b| **b == b'=').count();
    if pad > 2 {
        return None;
    }
    let data = bytes.get(..bytes.len() - pad)?;
    let mut last = 0u8;
    for &b in data {
        last = b64_value(b)?;
    }
    // Canonical encodings leave the unused low bits of the last symbol zero.
    let spare_ok = match pad {
        1 => last & 0b11 == 0,
        2 => last & 0b1111 == 0,
        _ => true,
    };
    if !spare_ok {
        return None;
    }
    (bytes.len() / 4).checked_mul(3)?.checked_sub(pad)
}

/// Strict base64 decode with a hard output cap (checked BEFORE decoding).
///
/// Threat model: `text` is a peer-supplied field. Rejects whitespace,
/// URL-safe alphabet, missing or misplaced padding, non-canonical trailing
/// bits, and anything that would decode to more than `max_bytes`.
pub fn decode_b64_capped(text: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    let len = base64_decoded_len(text).ok_or("bad base64")?;
    if len > max_bytes {
        return Err("base64 too long".to_string());
    }
    let mut out = Vec::with_capacity(len);
    let mut buffer = 0u32;
    let mut bits = 0u32;
    for &b in text.as_bytes() {
        if b == b'=' {
            break;
        }
        let v = b64_value(b).ok_or("bad base64")?;
        buffer = (buffer << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(u8::try_from((buffer >> bits) & 0xff).map_err(|_| "bad base64")?);
            buffer &= (1 << bits) - 1;
        }
    }
    Ok(out)
}

fn check_chunk(msg: &ChunkMsg) -> Result<(), &'static str> {
    if msg.data_b64.len() > MAX_CHUNK_B64_CHARS {
        return Err("chunk data too long");
    }
    match base64_decoded_len(&msg.data_b64) {
        Some(n) if n > 0 && n <= crate::blob::CHUNK_BYTES => {}
        _ => return Err("bad chunk data"),
    }
    let count = usize::try_from(msg.proof.chunk_count).map_err(|_| "chunk count")?;
    if count == 0 || count > crate::blob::MAX_CHUNKS {
        return Err("chunk count");
    }
    if msg.index >= msg.proof.chunk_count {
        return Err("chunk index");
    }
    let proof = &msg.proof.proof;
    if proof.path.len() > MAX_CHUNK_PROOF_PATH
        || proof.index != u64::from(msg.index)
        || proof.leaf_count != u64::from(msg.proof.chunk_count)
    {
        return Err("chunk proof shape");
    }
    if let Some(blob) = &msg.blob_proof {
        if blob.proof.path.len() > MAX_BLOB_PROOF_PATH {
            return Err("blob proof too long");
        }
    }
    Ok(())
}

fn all_distinct<T: Ord>(items: &[T]) -> bool {
    let set: std::collections::BTreeSet<&T> = items.iter().collect();
    set.len() == items.len()
}

impl CtxWire {
    /// Decode one `darm.ctx.v1` message from a peer.
    ///
    /// Threat model: `body` is fully hostile. The byte length is checked
    /// against [`MAX_CTX_MESSAGE_BYTES`] BEFORE any parsing; a string-aware
    /// scan then bounds JSON nesting at [`MAX_CTX_JSON_DEPTH`] before
    /// `serde_json` sees the bytes; after parsing, every list and field is
    /// capped (digest buckets, have ids, want chunks, base64 length and
    /// strictness, proof path lengths and shape, back-off). Errors are short
    /// fixed strings that never echo peer data. Does not verify signatures,
    /// proofs or policy: callers do that next.
    pub fn decode(body: &[u8]) -> Result<Self, String> {
        if body.len() > MAX_CTX_MESSAGE_BYTES {
            return Err("message too large".to_string());
        }
        let message: Self =
            darm_vector::jsonguard::parse_bounded(body, MAX_CTX_MESSAGE_BYTES, MAX_CTX_JSON_DEPTH)
                .map_err(|e| format!("malformed message: {e}"))?;
        message.check_caps().map_err(str::to_string)?;
        Ok(message)
    }

    /// Encode for sending; refuses anything [`CtxWire::decode`] would refuse.
    pub fn encode(&self) -> Result<Vec<u8>, String> {
        self.check_caps().map_err(str::to_string)?;
        let bytes = serde_json::to_vec(self).map_err(|_| "encode failed".to_string())?;
        if bytes.len() > MAX_CTX_MESSAGE_BYTES {
            return Err("message too large".to_string());
        }
        Ok(bytes)
    }

    fn check_caps(&self) -> Result<(), &'static str> {
        match self {
            Self::Digest { buckets, .. } => {
                let ids: Vec<u8> = buckets.iter().map(|(b, _)| *b).collect();
                if buckets.len() > MAX_DIGEST_BUCKETS || !all_distinct(&ids) {
                    return Err("digest buckets");
                }
            }
            Self::Have { ids, .. } => {
                if ids.len() > MAX_HAVE_IDS {
                    return Err("too many ids");
                }
            }
            Self::Want { chunks, .. } => {
                let in_range = chunks
                    .iter()
                    .all(|c| usize::try_from(*c).is_ok_and(|c| c < crate::blob::MAX_CHUNKS));
                if chunks.is_empty()
                    || chunks.len() > MAX_WANT_CHUNKS
                    || !in_range
                    || !all_distinct(chunks)
                {
                    return Err("want chunks");
                }
            }
            Self::Chunk(msg) => check_chunk(msg)?,
            Self::Busy { retry_after_ms } => {
                if *retry_after_ms > MAX_BUSY_MS {
                    return Err("busy too long");
                }
            }
            Self::Head { .. } | Self::Deny { .. } => {}
        }
        Ok(())
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Self::Head { .. } => "head",
            Self::Digest { .. } => "digest",
            Self::Have { .. } => "have",
            Self::Want { .. } => "want",
            Self::Chunk { .. } => "chunk",
            Self::Busy { .. } => "busy",
            Self::Deny { .. } => "deny",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use darm_core::NodeIdentity;
    use serde_json::json;

    fn hex(i: u8) -> String {
        Hash32::digest("wire-test", &[i]).to_hex()
    }

    fn author() -> String {
        NodeIdentity::from_secret_bytes(&[7u8; 32])
            .node_id()
            .to_hex()
    }

    fn chunk_json(
        data: &str,
        index: u32,
        count: u32,
        proof_index: u64,
        leaf: u64,
    ) -> serde_json::Value {
        json!({
            "type": "chunk", "ns": "docs",
            "entry": {"id": hex(1), "len": 5, "media": "text/plain", "name": null,
                      "created_ms": 1, "expires_ms": null, "author": author()},
            "index": index, "data_b64": data,
            "proof": {"chunk_count": count, "proof": {"index": proof_index, "leaf_count": leaf, "path": []}},
            "head": null, "blob_proof": null
        })
    }

    fn decode(v: &serde_json::Value) -> Result<CtxWire, String> {
        CtxWire::decode(v.to_string().as_bytes())
    }

    #[test]
    fn valid_messages_roundtrip() {
        let ids: Vec<String> = (0..3).map(hex).collect();
        let msgs = [
            json!({"type": "have", "ns": "docs", "ids": ids}),
            json!({"type": "want", "ns": "docs", "id": hex(9), "chunks": [0, 3, 7]}),
            json!({"type": "digest", "ns": "docs", "buckets": [[0, hex(1)], [255, hex(2)]]}),
            json!({"type": "busy", "retry_after_ms": 1500}),
            json!({"type": "deny", "code": 3}),
            chunk_json("aGVsbG8=", 0, 1, 0, 1),
        ];
        for m in &msgs {
            let decoded = decode(m).expect("valid message");
            let again = CtxWire::decode(&decoded.encode().expect("encode")).expect("decode again");
            assert_eq!(decoded, again);
            assert!(!decoded.kind().is_empty());
        }
    }

    #[test]
    fn oversize_body_is_rejected_before_parsing() {
        let body = vec![b'x'; MAX_CTX_MESSAGE_BYTES + 1];
        assert_eq!(CtxWire::decode(&body), Err("message too large".to_string()));
        // exactly at the cap it reaches the parser (and fails there, not on size)
        let at_cap = vec![b' '; MAX_CTX_MESSAGE_BYTES];
        let err = CtxWire::decode(&at_cap).unwrap_err();
        assert!(err.starts_with("malformed"), "{err}");
    }

    #[test]
    fn deep_nesting_is_rejected_without_recursion() {
        let mut body = String::from("{\"type\":\"have\",\"ns\":\"docs\",\"ids\":");
        body.push_str(&"[".repeat(200_000));
        let err = CtxWire::decode(body.as_bytes()).unwrap_err();
        assert!(err.contains("nested too deeply"), "{err}");
        let body = format!("{}{}", "{\"a\":".repeat(5000), "1");
        assert!(CtxWire::decode(body.as_bytes()).is_err());
    }

    #[test]
    fn huge_lists_are_rejected() {
        let ids = |n: usize| (0..n).map(|i| hex(i as u8)).collect::<Vec<_>>();
        assert!(decode(&json!({"type": "have", "ns": "d", "ids": ids(MAX_HAVE_IDS)})).is_ok());
        assert!(
            decode(&json!({"type": "have", "ns": "d", "ids": vec![hex(1); MAX_HAVE_IDS + 1]}))
                .is_err()
        );
        let buckets = |n: usize| (0..n).map(|i| json!([i as u8, hex(1)])).collect::<Vec<_>>();
        // u8 bucket ids wrap, so 257 entries must also repeat an id and be refused
        let mut many = buckets(256);
        many.push(json!([0, hex(2)]));
        assert!(decode(&json!({"type": "digest", "ns": "d", "buckets": many})).is_err());
        assert!(decode(&json!({"type": "digest", "ns": "d", "buckets": buckets(256)})).is_ok());
        assert!(
            decode(&json!({"type": "digest", "ns": "d", "buckets": [[1, hex(1)], [1, hex(2)]]}))
                .is_err()
        );
        let want = |c: Vec<u32>| json!({"type": "want", "ns": "d", "id": hex(1), "chunks": c});
        assert!(decode(&want((0..8).collect())).is_ok());
        assert!(decode(&want((0..9).collect())).is_err());
        assert!(decode(&want(vec![])).is_err());
        assert!(decode(&want(vec![1, 1])).is_err());
        assert!(decode(&want(vec![1024])).is_err());
        assert!(decode(&want(vec![u32::MAX])).is_err());
        assert!(decode(&json!({"type": "busy", "retry_after_ms": MAX_BUSY_MS + 1})).is_err());
    }

    #[test]
    fn bad_base64_and_chunk_shapes_are_rejected() {
        for bad in [
            "abc", "abcde", "ab=c", "====", "a b=", "aGk=\n", "aG-=", "aG_=", "QR==", "QUJD=",
            "aGk", "é===",
        ] {
            assert!(decode(&chunk_json(bad, 0, 1, 0, 1)).is_err(), "{bad:?}");
        }
        assert!(decode(&chunk_json("", 0, 1, 0, 1)).is_err(), "empty chunk");
        assert!(decode(&chunk_json("QQ==", 0, 1, 0, 1)).is_ok());
        // too long in characters, and too long once decoded
        let long = "QUJD".repeat(MAX_CHUNK_B64_CHARS / 4 + 1);
        assert!(decode(&chunk_json(&long, 0, 1, 0, 1)).is_err());
        let ok_len = "QUJD".repeat(crate::blob::CHUNK_BYTES / 3);
        assert!(
            decode(&chunk_json(&ok_len, 0, 1, 0, 1)).is_ok(),
            "exactly 16 KiB minus 1"
        );
        let over = "QUJD".repeat(crate::blob::CHUNK_BYTES / 3 + 1);
        assert!(decode(&chunk_json(&over, 0, 1, 0, 1)).is_err());
        // shape: index outside count, zero count, count over cap, proof not matching
        assert!(decode(&chunk_json("QQ==", 1, 1, 1, 1)).is_err());
        assert!(decode(&chunk_json("QQ==", 0, 0, 0, 0)).is_err());
        assert!(decode(&chunk_json("QQ==", 0, 1025, 0, 1025)).is_err());
        assert!(decode(&chunk_json("QQ==", 2, 5, 3, 5)).is_err());
        assert!(decode(&chunk_json("QQ==", 2, 5, 2, 6)).is_err());
        assert!(decode(&chunk_json("QQ==", 2, 5, 2, 5)).is_ok());
        let mut long_path = chunk_json("QQ==", 0, 1, 0, 1);
        long_path["proof"]["proof"]["path"] =
            json!(vec![json!(["left", hex(1)]); MAX_CHUNK_PROOF_PATH + 1]);
        assert!(decode(&long_path).is_err());
    }

    #[test]
    fn base64_helpers_agree_with_each_other() {
        assert_eq!(base64_decoded_len("aGVsbG8="), Some(5));
        assert_eq!(
            decode_b64_capped("aGVsbG8=", 5).as_deref(),
            Ok(&b"hello"[..])
        );
        assert!(decode_b64_capped("aGVsbG8=", 4).is_err());
        assert_eq!(decode_b64_capped("", 4).as_deref(), Ok(&b""[..]));
        for len in 0..40usize {
            let data: Vec<u8> = (0..len as u8).map(|b| b.wrapping_mul(37)).collect();
            let text = encode_for_test(&data);
            assert_eq!(base64_decoded_len(&text), Some(len));
            assert_eq!(decode_b64_capped(&text, len), Ok(data));
        }
    }

    fn encode_for_test(data: &[u8]) -> String {
        const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in data.chunks(3) {
            let b = [
                chunk[0],
                *chunk.get(1).unwrap_or(&0),
                *chunk.get(2).unwrap_or(&0),
            ];
            let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
            for i in 0..4 {
                if i <= chunk.len() {
                    out.push(char::from(A[((n >> (18 - 6 * i)) & 63) as usize]));
                } else {
                    out.push('=');
                }
            }
        }
        out
    }

    #[test]
    fn unknown_types_fields_and_garbage_are_errors() {
        assert!(CtxWire::decode(b"").is_err());
        assert!(CtxWire::decode(b"null").is_err());
        assert!(CtxWire::decode(b"{\"type\":\"nope\"}").is_err());
        assert!(CtxWire::decode(b"{\"type\":\"head\",\"head\":{}}").is_err());
        assert!(CtxWire::decode(&[0xff, 0xfe, 0x00]).is_err());
        // error text never echoes peer data
        let err = CtxWire::decode(b"{\"type\":\"SECRET-MARKER\"}").unwrap_err();
        assert!(!err.contains("SECRET-MARKER"), "{err}");
    }

    #[test]
    fn random_and_mutated_bytes_never_panic() {
        let mut state = 0x1234_5678_9ABC_DEF0u64;
        let mut next = move || {
            state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        };
        let seeds: Vec<Vec<u8>> = [
            json!({"type": "have", "ns": "docs", "ids": [hex(1), hex(2)]}),
            json!({"type": "want", "ns": "docs", "id": hex(9), "chunks": [0, 3]}),
            chunk_json("aGVsbG8=", 0, 1, 0, 1),
            json!({"type": "digest", "ns": "docs", "buckets": [[0, hex(1)]]}),
        ]
        .iter()
        .map(|v| v.to_string().into_bytes())
        .collect();
        let (mut accepted, total) = (0usize, 12_000usize);
        for i in 0..total {
            let bytes: Vec<u8> = if i % 3 == 0 {
                let n = (next() % 200) as usize;
                (0..n).map(|_| (next() & 0xff) as u8).collect()
            } else {
                let mut b = seeds[(next() % 4) as usize].clone();
                for _ in 0..=(next() % 4) {
                    let at = (next() % b.len() as u64) as usize;
                    b[at] = (next() & 0xff) as u8;
                }
                if next() % 5 == 0 {
                    b.truncate((next() % b.len() as u64) as usize);
                }
                b
            };
            if CtxWire::decode(&bytes).is_ok() {
                accepted += 1;
            }
        }
        println!(
            "CtxWire::decode: {total} random/mutated inputs, {accepted} accepted, none panicked"
        );
    }
}
