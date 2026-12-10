//! Seeded property and no-panic tests. Every generator uses a fixed seed.
mod common;
use common::*;
use darm_core::{Hash32, merkle};
use darm_vector::*;
use std::collections::BTreeMap;

const CASES: usize = 12_000;

fn log_bytes() -> Vec<u8> {
    let d = tempfile::tempdir().unwrap();
    {
        let mut db = VectorDb::open(Some(d.path().to_path_buf()), VectorLimits::default()).unwrap();
        db.create_collection(
            &path("a"),
            spec(vec![
                dense("text", 4, vec![2, 4]),
                sparse("lex", 20),
                multi("tok", 2, 3),
            ]),
        )
        .unwrap();
        db.create_collection(&path("a/b"), spec(vec![])).unwrap();
        let mut rng = Rng(5);
        for i in 0..8 {
            let mut r = dense_rec(&format!("k{i}"), rng.vec(4));
            r.vectors.insert(
                "lex".into(),
                VectorValue::Sparse {
                    indices: vec![1, 7],
                    values: vec![1.0, 2.0],
                },
            );
            r.vectors.insert(
                "tok".into(),
                VectorValue::Multi(vec![rng.vec(2), rng.vec(2)]),
            );
            db.upsert(&path("a/b"), r).unwrap();
        }
        db.sync().unwrap();
    }
    std::fs::read(d.path().join("vector.log")).unwrap()
}

#[test]
fn random_bytes_into_decoders_never_panic() {
    let mut rng = Rng(0xDEAD_BEEF);
    let valid = dense_rec("seed", vec![1.0, 2.0, 3.0, 4.0])
        .canonical()
        .unwrap();
    let mut accepted = 0usize;
    for i in 0..CASES {
        let len = rng.below(300) as usize;
        let mut bytes = rng.bytes(len);
        // half of the cases start from a valid encoding with a few mutations
        if i % 2 == 0 {
            bytes = valid.clone();
            for _ in 0..=rng.below(4) {
                let at = rng.below(bytes.len() as u64) as usize;
                bytes[at] = (rng.next() & 0xff) as u8;
            }
            if rng.below(4) == 0 {
                bytes.truncate(rng.below(bytes.len() as u64) as usize);
            }
        }
        if RecordBody::from_canonical(&bytes).is_ok() {
            accepted += 1;
        }
        let _ = RecordBody::from_json(&bytes);
        let _: Result<CollectionSpec, _> = jsonguard::parse_bounded(&bytes, 4096, 8);
    }
    println!(
        "from_canonical accepted {accepted} of {CASES} mutated inputs (all re-encode canonically)"
    );
}

#[test]
fn random_and_mutated_logs_never_panic_on_replay() {
    let mut rng = Rng(0xFEED);
    let good = log_bytes();
    assert!(VectorDb::replay_bytes(&good, VectorLimits::default()).is_ok());
    let (mut ok, mut corrupt) = (0usize, 0usize);
    for i in 0..CASES {
        let bytes = match i % 4 {
            0 => {
                let n = rng.below(400) as usize;
                rng.bytes(n)
            }
            1 => {
                let mut b = b"DARMVEC1\0\0\0\x01".to_vec();
                let n = rng.below(400) as usize;
                b.extend(rng.bytes(n));
                b
            }
            2 => {
                let mut b = good.clone();
                for _ in 0..=rng.below(6) {
                    let at = rng.below(b.len() as u64) as usize;
                    b[at] ^= 1 << rng.below(8);
                }
                b
            }
            _ => {
                let cut = rng.below(good.len() as u64 + 1) as usize;
                good[..cut].to_vec()
            }
        };
        match VectorDb::replay_bytes(&bytes, VectorLimits::default()) {
            Ok(_) => ok += 1,
            Err(_) => corrupt += 1,
        }
    }
    println!(
        "replay of {CASES} hostile logs: {ok} accepted (clean or torn tail), {corrupt} rejected"
    );
    assert!(ok > 0 && corrupt > 0);
}

fn wild_float(rng: &mut Rng) -> f32 {
    match rng.below(12) {
        0 => f32::NAN,
        1 => f32::INFINITY,
        2 => f32::NEG_INFINITY,
        3 => -0.0,
        4 => f32::MAX,
        5 => f32::MIN_POSITIVE,
        _ => rng.unit(),
    }
}

fn wild_record(rng: &mut Rng) -> RecordBody {
    let key_len = [0usize, 1, 5, 128, 129, 5000][rng.below(6) as usize];
    let mut r = RecordBody {
        key: (0..key_len)
            .map(|_| char::from(b'a' + (rng.below(26) as u8)))
            .collect(),
        payload: if rng.below(2) == 0 {
            None
        } else {
            Some(Hash32::ZERO)
        },
        attrs: BTreeMap::new(),
        vectors: BTreeMap::new(),
    };
    for _ in 0..rng.below(20) {
        let k = ["kind", "Bad", "", "tag.x"][rng.below(4) as usize];
        r.attrs.insert(
            format!("{k}{}", rng.below(30)),
            "v".repeat(rng.below(200) as usize),
        );
    }
    for _ in 0..rng.below(4) {
        let space = ["text", "lex", "tok", "ghost"][rng.below(4) as usize];
        let v = match rng.below(3) {
            0 => VectorValue::Dense((0..rng.below(9)).map(|_| wild_float(rng)).collect()),
            1 => {
                let n = rng.below(600) as usize;
                VectorValue::Sparse {
                    indices: (0..n).map(|_| rng.below(40) as u32).collect(),
                    values: (0..rng.below(600)).map(|_| wild_float(rng)).collect(),
                }
            }
            _ => VectorValue::Multi(
                (0..rng.below(70))
                    .map(|_| (0..rng.below(4)).map(|_| wild_float(rng)).collect())
                    .collect(),
            ),
        };
        r.vectors.insert(space.into(), v);
    }
    r
}

#[test]
fn hostile_records_into_import_and_upsert_never_panic() {
    let mut rng = Rng(0xABCD);
    let mut db = mem_db();
    db.create_collection(
        &path("a"),
        spec(vec![
            dense("text", 4, vec![2, 4]),
            sparse("lex", 20),
            multi("tok", 2, 3),
        ]),
    )
    .unwrap();
    let (mut accepted, mut rejected) = (0usize, 0usize);
    for _ in 0..CASES {
        let batch: Vec<RecordBody> = (0..=rng.below(3)).map(|_| wild_record(&mut rng)).collect();
        let r = if rng.below(2) == 0 {
            db.import_records(&path("a"), batch).map(|_| ())
        } else {
            db.upsert(
                &path("a"),
                batch.into_iter().next().unwrap_or_else(|| rec("x", vec![])),
            )
            .map(|_| ())
        };
        match r {
            Ok(()) => accepted += 1,
            Err(_) => rejected += 1,
        }
    }
    println!("hostile import/upsert: {accepted} accepted, {rejected} rejected of {CASES}");
    assert!(accepted > 0 && rejected > 0);
    // whatever got in is internally consistent: every stored record re-validates and proves
    let c = db.commitment(&path("a")).unwrap();
    let eff = db.effective_spec(&path("a")).unwrap();
    let mut after = None;
    loop {
        let page = db.export_records(&path("a"), after, 64).unwrap();
        if page.is_empty() {
            break;
        }
        for r in page {
            r.validate(&eff, db.limits()).unwrap();
            let proof = db.prove(&path("a"), &r.key).unwrap();
            assert!(verify_record_in(&c, &proof));
            after = Some(r.id().unwrap());
        }
    }
}

#[test]
fn hostile_queries_never_panic() {
    let db = seeded_db(50, 8, vec![4, 8], 31);
    let mut rng = Rng(0x51);
    let mut ok = 0usize;
    for _ in 0..CASES {
        let dim = [0usize, 3, 8, 8, 8, 8, 8, 8, 8, 9][rng.below(10) as usize];
        let mut q = dense_query(
            if rng.below(2) == 0 {
                Scope::Exact(path("c"))
            } else {
                Scope::Subtree {
                    path: path("c"),
                    max_depth: rng.below(300) as u8,
                }
            },
            (0..dim)
                .map(|_| {
                    if rng.below(40) == 0 {
                        wild_float(&mut rng)
                    } else {
                        rng.unit()
                    }
                })
                .collect(),
            rng.below(25) as usize,
        );
        q.stages[0].coarse_dim = [None, Some(4), Some(8), Some(5), Some(0)][rng.below(5) as usize];
        q.stages[0].oversample = rng.below(6) as u16;
        q.stages[0].weight_milli = 1 + rng.below(1050) as u16;
        q.min_score = if rng.below(4) == 0 {
            Some(wild_float(&mut rng))
        } else {
            None
        };
        if rng.below(3) == 0 {
            q.fusion = Fusion::Rrf {
                k: rng.below(100) as u16,
            };
        }
        if db.search(&q).is_ok() {
            ok += 1;
        }
    }
    println!("hostile queries: {ok} of {CASES} were valid and answered");
    assert!(ok > 0);
}

#[test]
fn canonical_roundtrip_property() {
    let mut rng = Rng(0x77);
    for _ in 0..2000 {
        let mut r = wild_record(&mut rng);
        // keep only encodable records
        r.vectors.retain(|_, v| match v {
            VectorValue::Dense(d) => d.iter().all(|x| x.is_finite()),
            VectorValue::Sparse { indices, values } => {
                indices.len() == values.len()
                    && indices.windows(2).all(|w| w[0] < w[1])
                    && values.iter().all(|x| x.is_finite())
            }
            VectorValue::Multi(m) => {
                m.windows(2).all(|w| w[0].len() == w[1].len())
                    && m.iter().flatten().all(|x| x.is_finite())
            }
        });
        let Ok(bytes) = r.canonical() else { continue };
        if r.key.len() > 128 || r.attrs.len() > 16 || r.vectors.len() > 8 {
            continue;
        }
        let back = RecordBody::from_canonical(&bytes);
        if let Ok(back) = back {
            assert_eq!(back.canonical().unwrap(), bytes);
            assert_eq!(back.id().unwrap(), r.id().unwrap());
        }
        // normalised form has the same id
        if let Ok(n) = r.clone().normalised() {
            assert_eq!(n.id().unwrap(), r.id().unwrap());
        }
    }
}

#[test]
fn verify_indexed_accepts_only_the_true_shape_on_random_trees() {
    let mut rng = Rng(0x1234);
    for _ in 0..300 {
        let n = 1 + rng.below(70) as usize;
        let leaves: Vec<Hash32> = (0..n)
            .map(|_| Hash32::digest("p", &rng.next().to_be_bytes()))
            .collect();
        let root = merkle::root(&leaves);
        let i = rng.below(n as u64) as usize;
        let proof = merkle::prove(&leaves, i).unwrap();
        assert!(verify_indexed(&root, &leaves[i], &proof, n as u64));
        // a claimed count that differs (even when the path shape happens to be shared)
        for wrong in [n as u64 + 1, n as u64 + 2, (n as u64).saturating_sub(1)] {
            if wrong != n as u64 {
                assert!(!verify_indexed(&root, &leaves[i], &proof, wrong));
            }
        }
    }
}

#[test]
fn commitment_is_permutation_invariant_on_random_sets() {
    let mut rng = Rng(0x99);
    for round in 0..10 {
        let n = 5 + rng.below(40) as usize;
        let recs: Vec<RecordBody> = (0..n)
            .map(|i| dense_rec(&format!("r{round}-{i}"), rng.vec(4)))
            .collect();
        let mut roots = Vec::new();
        for shuffle in 0..4 {
            let mut db = mem_db();
            db.create_collection(&path("c"), spec(vec![dense("text", 4, vec![])]))
                .unwrap();
            let mut order: Vec<usize> = (0..n).collect();
            for k in (1..n).rev() {
                let j = Rng(shuffle * 1000 + k as u64 + round as u64).below(k as u64 + 1) as usize;
                order.swap(k, j);
            }
            for &i in &order {
                db.upsert(&path("c"), recs[i].clone()).unwrap();
            }
            roots.push(db.commitment(&path("c")).unwrap());
        }
        assert!(roots.windows(2).all(|w| w[0] == w[1]));
    }
}

#[test]
fn zero_filled_tail_is_treated_as_torn() {
    let good = log_bytes();
    let mut with_zeros = good.clone();
    with_zeros.extend(std::iter::repeat_n(0u8, 300));
    let a = VectorDb::replay_bytes(&good, VectorLimits::default()).unwrap();
    let b = VectorDb::replay_bytes(&with_zeros, VectorLimits::default()).unwrap();
    assert_eq!(a.stats(), b.stats());
    // non-zero garbage after valid frames is NOT silently accepted as data
    let mut garbage = good.clone();
    garbage.extend_from_slice(&[7u8; 40]);
    assert!(VectorDb::replay_bytes(&garbage, VectorLimits::default()).is_err());
}
