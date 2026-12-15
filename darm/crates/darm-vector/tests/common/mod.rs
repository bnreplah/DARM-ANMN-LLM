#![allow(dead_code)]
//! Shared helpers: seeded generator and fixtures (no wall clock, no OS RNG).

use darm_vector::*;
use std::collections::BTreeMap;

/// SplitMix64: tiny, fixed-seed, portable.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }

    /// Roughly uniform in [-1, 1).
    pub fn unit(&mut self) -> f32 {
        let v = (self.next() >> 40) as f32 / (1u64 << 24) as f32;
        v * 2.0 - 1.0
    }

    pub fn vec(&mut self, dim: usize) -> Vec<f32> {
        (0..dim).map(|_| self.unit()).collect()
    }

    pub fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| (self.next() & 0xff) as u8).collect()
    }
}

pub fn path(s: &str) -> CollectionPath {
    CollectionPath::parse(s).expect("valid path")
}

pub fn dense(name: &str, dim: u32, levels: Vec<u32>) -> SpaceSpec {
    SpaceSpec {
        name: name.into(),
        embedder: "test/emb".into(),
        kind: SpaceKind::Dense {
            dim,
            metric: Metric::Cosine,
            levels,
            quant: Quant::F32,
        },
    }
}

pub fn sparse(name: &str, vocab: u32) -> SpaceSpec {
    SpaceSpec {
        name: name.into(),
        embedder: "test/lex".into(),
        kind: SpaceKind::Sparse { vocab },
    }
}

pub fn multi(name: &str, dim: u32, max_vecs: u16) -> SpaceSpec {
    SpaceSpec {
        name: name.into(),
        embedder: "test/tok".into(),
        kind: SpaceKind::Multi { dim, max_vecs },
    }
}

pub fn spec(spaces: Vec<SpaceSpec>) -> CollectionSpec {
    CollectionSpec {
        spaces,
        ..CollectionSpec::default()
    }
}

pub fn rec(key: &str, vectors: Vec<(&str, VectorValue)>) -> RecordBody {
    RecordBody {
        key: key.into(),
        payload: None,
        attrs: BTreeMap::new(),
        vectors: vectors
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
    }
}

pub fn dense_rec(key: &str, v: Vec<f32>) -> RecordBody {
    rec(key, vec![("text", VectorValue::Dense(v))])
}

pub fn mem_db() -> VectorDb {
    VectorDb::open(None, VectorLimits::default()).expect("open in-memory")
}

pub fn dense_query(scope: Scope, v: Vec<f32>, k: usize) -> Query {
    Query {
        scope,
        stages: vec![Stage {
            space: "text".into(),
            vector: VectorValue::Dense(v),
            weight_milli: 1000,
            coarse_dim: None,
            oversample: 1,
            embedder: None,
        }],
        k,
        filter: vec![],
        fusion: Fusion::SingleStage,
        min_score: None,
    }
}

/// A seeded database with `n` dense records of `dim` dims in collection `c`.
pub fn seeded_db(n: usize, dim: u32, levels: Vec<u32>, seed: u64) -> VectorDb {
    let mut db = mem_db();
    db.create_collection(&path("c"), spec(vec![dense("text", dim, levels)]))
        .expect("create");
    let mut rng = Rng(seed);
    for i in 0..n {
        db.upsert(
            &path("c"),
            dense_rec(&format!("k{i:05}"), rng.vec(dim as usize)),
        )
        .expect("upsert");
    }
    db
}
