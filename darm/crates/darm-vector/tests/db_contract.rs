//! Contract tests: ids, commitments, limits, nesting, isolation, proofs.
mod common;
use common::*;
use darm_core::Hash32;
use darm_vector::*;
use std::collections::BTreeMap;

fn db_with_tree() -> VectorDb {
    let mut db = mem_db();
    let mut root = spec(vec![dense("text", 4, vec![2, 4])]);
    root.default_attrs.insert("tier".into(), "root".into());
    db.create_collection(&path("a"), root).unwrap();
    let mut child = spec(vec![sparse("lex", 100)]);
    child.default_attrs.insert("tier".into(), "child".into());
    db.create_collection(&path("a/b"), child).unwrap();
    db.create_collection(&path("a/c"), spec(vec![])).unwrap();
    db
}

#[test]
fn id_independent_of_map_order_and_negative_zero() {
    let mut a = dense_rec("k", vec![0.0, 1.0, 2.0, 3.0]);
    let mut b = dense_rec("k", vec![-0.0, 1.0, 2.0, 3.0]);
    for (k, v) in [("z", "1"), ("y", "2"), ("x", "3")] {
        a.attrs.insert(k.into(), v.into());
    }
    for (k, v) in [("x", "3"), ("y", "2"), ("z", "1")] {
        b.attrs.insert(k.into(), v.into());
    }
    assert_eq!(a.id().unwrap(), b.id().unwrap());
    // and through the db
    let mut db = db_with_tree();
    let oa = db.upsert(&path("a"), a).unwrap();
    let ob = db.upsert(&path("a"), b).unwrap();
    assert_eq!(oa.id, ob.id);
    assert_eq!(ob.replaced, None, "identical record is a no-op");
}

#[test]
fn nan_and_inf_rejected_at_every_door() {
    let mut db = db_with_tree();
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let r = dense_rec("k", vec![bad, 0.0, 0.0, 0.0]);
        assert!(db.upsert(&path("a"), r.clone()).is_err());
        assert!(db.import_records(&path("a"), vec![r]).is_err());
        let q = dense_query(Scope::Exact(path("a")), vec![bad, 0.0, 0.0, 0.0], 1);
        assert!(db.search(&q).is_err());
    }
    assert_eq!(db.stats().records, 0);
}

#[test]
fn insert_then_remove_restores_root() {
    let mut db = db_with_tree();
    db.upsert(&path("a"), dense_rec("one", vec![1.0, 0.0, 0.0, 0.0]))
        .unwrap();
    let before = db.commitment(&path("a")).unwrap();
    db.upsert(&path("a"), dense_rec("two", vec![0.0, 1.0, 0.0, 0.0]))
        .unwrap();
    let during = db.commitment(&path("a")).unwrap();
    assert_ne!(before.records_root, during.records_root);
    assert_ne!(before.tree_root, during.tree_root);
    assert!(db.remove(&path("a"), "two").unwrap().is_some());
    assert_eq!(db.commitment(&path("a")).unwrap(), before);
    assert_eq!(db.remove(&path("a"), "two").unwrap(), None);
}

#[test]
fn commitment_independent_of_insertion_order() {
    let mut rng = Rng(7);
    let recs: Vec<RecordBody> = (0..30)
        .map(|i| dense_rec(&format!("k{i}"), rng.vec(4)))
        .collect();
    let mut x = db_with_tree();
    let mut y = db_with_tree();
    for r in &recs {
        x.upsert(&path("a"), r.clone()).unwrap();
    }
    for r in recs.iter().rev() {
        y.upsert(&path("a"), r.clone()).unwrap();
    }
    assert_eq!(
        x.commitment(&path("a")).unwrap(),
        y.commitment(&path("a")).unwrap()
    );
}

#[test]
fn subtree_commitment_covers_children() {
    let mut db = db_with_tree();
    let before = db.commitment(&path("a")).unwrap();
    let mut r = rec(
        "w",
        vec![(
            "lex",
            VectorValue::Sparse {
                indices: vec![1],
                values: vec![1.0],
            },
        )],
    );
    r.attrs.insert("a".into(), "b".into());
    db.upsert(&path("a/b"), r).unwrap();
    let after = db.commitment(&path("a")).unwrap();
    assert_eq!(
        before.records_root, after.records_root,
        "own records unchanged"
    );
    assert_ne!(
        before.tree_root, after.tree_root,
        "child change reaches the parent root"
    );
    assert_eq!(before.spec_hash, after.spec_hash);
    assert!(db.commitment(&path("zz")).is_err());
}

#[test]
fn record_proofs_verify_and_tampering_fails() {
    let mut db = db_with_tree();
    let mut rng = Rng(11);
    for i in 0..13 {
        db.upsert(&path("a"), dense_rec(&format!("k{i}"), rng.vec(4)))
            .unwrap();
    }
    let c = db.commitment(&path("a")).unwrap();
    for i in 0..13 {
        let proof = db.prove(&path("a"), &format!("k{i}")).unwrap();
        assert!(verify_record_in(&c, &proof));
        assert!(verify_record_proof(&c.records_root, &proof));
        // tampering: wrong id, wrong index, wrong count, flipped sibling, other root
        let mut bad = proof.clone();
        bad.id = RecordId(Hash32::digest("x", b"y"));
        assert!(!verify_record_in(&c, &bad));
        let mut bad = proof.clone();
        bad.proof.index = (bad.proof.index + 1) % 13;
        assert!(!verify_record_in(&c, &bad));
        let mut bad = proof.clone();
        bad.proof.leaf_count = 14;
        assert!(!verify_record_in(&c, &bad));
        if let Some(step) = proof.proof.path.first() {
            let mut bad = proof.clone();
            bad.proof.path[0].1 = Hash32::digest("x", step.1.as_bytes());
            assert!(!verify_record_in(&c, &bad));
        }
        let mut other = c.clone();
        other.records_root = Hash32::ZERO;
        assert!(!verify_record_in(&other, &proof));
        let mut shrunk = c.clone();
        shrunk.record_count = 12;
        assert!(!verify_record_in(&shrunk, &proof));
    }
    assert!(db.prove(&path("a"), "missing").is_err());
}

#[test]
fn nested_specs_and_attrs_are_inherited() {
    let mut db = db_with_tree();
    let eff = db.effective_spec(&path("a/b")).unwrap();
    assert!(eff.spaces.contains_key("text") && eff.spaces.contains_key("lex"));
    assert_eq!(
        eff.default_attrs.get("tier").map(String::as_str),
        Some("child")
    );
    let eff_c = db.effective_spec(&path("a/c")).unwrap();
    assert!(eff_c.spaces.contains_key("text") && !eff_c.spaces.contains_key("lex"));
    assert_eq!(
        eff_c.default_attrs.get("tier").map(String::as_str),
        Some("root")
    );
    // records in the child may use inherited and own spaces
    let r = rec(
        "x",
        vec![
            ("text", VectorValue::Dense(vec![1.0, 0.0, 0.0, 0.0])),
            (
                "lex",
                VectorValue::Sparse {
                    indices: vec![3],
                    values: vec![2.0],
                },
            ),
        ],
    );
    db.upsert(&path("a/b"), r.clone()).unwrap();
    // ...but the sibling without 'lex' refuses it, and the parent too
    assert!(matches!(
        db.upsert(&path("a/c"), r.clone()),
        Err(VectorError::UnknownSpace(_))
    ));
    assert!(matches!(
        db.upsert(&path("a"), r),
        Err(VectorError::UnknownSpace(_))
    ));
    // stored bytes hold only the record's own attrs; hits show effective attrs
    let q = dense_query(Scope::Exact(path("a/b")), vec![1.0, 0.0, 0.0, 0.0], 1);
    let hits = db.search(&q).unwrap();
    assert_eq!(hits[0].attrs.get("tier").map(String::as_str), Some("child"));
    assert!(db.get(&path("a/b"), "x").unwrap().unwrap().attrs.is_empty());
}

#[test]
fn redeclaring_inherited_space_must_be_identical() {
    let mut db = db_with_tree();
    assert!(
        db.create_collection(&path("a/d"), spec(vec![dense("text", 4, vec![2, 4])]))
            .is_ok()
    );
    assert!(
        db.create_collection(&path("a/e"), spec(vec![dense("text", 8, vec![])]))
            .is_err()
    );
    // idempotent re-create vs conflicting re-create
    assert!(db.create_collection(&path("a/c"), spec(vec![])).is_ok());
    assert!(
        db.create_collection(&path("a/c"), spec(vec![sparse("q", 5)]))
            .is_err()
    );
    // parent must exist
    assert!(matches!(
        db.create_collection(&path("nope/child"), spec(vec![])),
        Err(VectorError::NotFound(_))
    ));
    // duplicate names inside one spec
    assert!(
        db.create_collection(&path("a/f"), spec(vec![sparse("q", 5), sparse("q", 5)]))
            .is_err()
    );
}

#[test]
fn nested_scope_isolation() {
    let mut db = mem_db();
    db.create_collection(&path("t"), spec(vec![dense("text", 4, vec![])]))
        .unwrap();
    db.create_collection(&path("t/one"), spec(vec![])).unwrap();
    db.create_collection(&path("t/two"), spec(vec![])).unwrap();
    db.create_collection(&path("t/one/deep"), spec(vec![]))
        .unwrap();
    db.upsert(&path("t/one"), dense_rec("a", vec![1.0, 0.0, 0.0, 0.0]))
        .unwrap();
    db.upsert(&path("t/two"), dense_rec("b", vec![1.0, 0.0, 0.0, 0.0]))
        .unwrap();
    db.upsert(
        &path("t/one/deep"),
        dense_rec("c", vec![1.0, 0.0, 0.0, 0.0]),
    )
    .unwrap();
    let q = |scope| dense_query(scope, vec![1.0, 0.0, 0.0, 0.0], 10);
    let keys = |hits: Vec<Hit>| -> Vec<String> {
        let mut v: Vec<String> = hits
            .iter()
            .map(|h| format!("{}:{}", h.collection.as_str(), h.key))
            .collect();
        v.sort();
        v
    };
    assert_eq!(
        keys(db.search(&q(Scope::Exact(path("t/one")))).unwrap()),
        ["t/one:a"]
    );
    assert_eq!(
        keys(db.search(&q(Scope::Exact(path("t/two")))).unwrap()),
        ["t/two:b"]
    );
    assert_eq!(
        keys(
            db.search(&q(Scope::Subtree {
                path: path("t/one"),
                max_depth: 5
            }))
            .unwrap()
        ),
        ["t/one/deep:c", "t/one:a"]
    );
    assert_eq!(
        keys(
            db.search(&q(Scope::Subtree {
                path: path("t/one"),
                max_depth: 0
            }))
            .unwrap()
        ),
        ["t/one:a"]
    );
    assert_eq!(
        db.search(&q(Scope::Subtree {
            path: path("t"),
            max_depth: 8
        }))
        .unwrap()
        .len(),
        3
    );
    // a prefix that is not a path ancestor ("t/on") never matches "t/one"
    assert!(db.search(&q(Scope::Exact(path("t/on")))).is_err());
    // dropping a subtree leaves siblings alone
    assert_eq!(db.drop_collection(&path("t/one")).unwrap(), 2);
    assert_eq!(
        db.search(&q(Scope::Subtree {
            path: path("t"),
            max_depth: 8
        }))
        .unwrap()
        .len(),
        1
    );
    assert!(db.get(&path("t/one"), "a").is_err());
}

#[test]
fn record_and_space_limits_return_limit_exceeded() {
    // dimension
    let mut db = mem_db();
    let err = db.create_collection(&path("d"), spec(vec![dense("t", 4097, vec![])]));
    assert_eq!(err, Err(VectorError::LimitExceeded("dimension")));
    // spaces per collection (limit 4 by default)
    let five: Vec<SpaceSpec> = (0..5).map(|i| sparse(&format!("s{i}"), 10)).collect();
    assert!(matches!(
        db.create_collection(&path("sp"), spec(five)),
        Err(VectorError::LimitExceeded(_))
    ));
    // sparse non-zeros
    db.create_collection(
        &path("x"),
        spec(vec![sparse("lex", 100_000), multi("tok", 2, 4)]),
    )
    .unwrap();
    let nnz = 257usize;
    let big = rec(
        "k",
        vec![(
            "lex",
            VectorValue::Sparse {
                indices: (0..nnz as u32).collect(),
                values: vec![1.0; nnz],
            },
        )],
    );
    assert_eq!(
        db.upsert(&path("x"), big),
        Err(VectorError::LimitExceeded("sparse non-zeros"))
    );
    // multi-vector count (space max_vecs = 4, so 5 is over the spec; limit 32 over limit)
    let five_vecs = rec(
        "k",
        vec![("tok", VectorValue::Multi(vec![vec![1.0, 0.0]; 5]))],
    );
    assert!(matches!(
        db.upsert(&path("x"), five_vecs),
        Err(VectorError::LimitExceeded(_))
    ));
    assert!(
        db.create_collection(&path("m"), spec(vec![multi("tok", 2, 65)]))
            .is_err()
    );
    // attrs per record
    let mut many = rec("k", vec![]);
    for i in 0..17 {
        many.attrs.insert(format!("a{i}"), "v".into());
    }
    assert_eq!(
        db.upsert(&path("x"), many),
        Err(VectorError::LimitExceeded("attrs per record"))
    );
}

#[test]
fn size_and_count_limits_return_limit_exceeded() {
    let lim = |f: fn(&mut VectorLimits)| {
        let mut l = VectorLimits::default();
        f(&mut l);
        l
    };
    // record size (tiny cap)
    let mut small = VectorDb::open(None, lim(|l| l.max_record_bytes = 200)).unwrap();
    small
        .create_collection(&path("c"), spec(vec![dense("text", 64, vec![])]))
        .unwrap();
    assert_eq!(
        small.upsert(&path("c"), dense_rec("k", vec![0.5; 64])),
        Err(VectorError::LimitExceeded("record size"))
    );
    // records per collection
    let mut few = VectorDb::open(None, lim(|l| l.max_records_per_collection = 2)).unwrap();
    few.create_collection(&path("c"), spec(vec![dense("text", 2, vec![])]))
        .unwrap();
    few.upsert(&path("c"), dense_rec("a", vec![1.0, 0.0]))
        .unwrap();
    few.upsert(&path("c"), dense_rec("b", vec![0.0, 1.0]))
        .unwrap();
    assert_eq!(
        few.upsert(&path("c"), dense_rec("c", vec![1.0, 1.0])),
        Err(VectorError::LimitExceeded("records per collection"))
    );
    assert!(
        few.upsert(&path("c"), dense_rec("a", vec![2.0, 0.0]))
            .is_ok(),
        "replace still fits"
    );
    // total bytes
    let mut tiny = VectorDb::open(None, lim(|l| l.max_total_bytes = 400)).unwrap();
    tiny.create_collection(&path("c"), spec(vec![dense("text", 16, vec![])]))
        .unwrap();
    let mut hit = None;
    for i in 0..10 {
        if let Err(e) = tiny.upsert(&path("c"), dense_rec(&format!("k{i}"), vec![1.0; 16])) {
            hit = Some(e);
            break;
        }
    }
    assert_eq!(hit, Some(VectorError::LimitExceeded("total vector bytes")));
}

#[test]
fn query_limits_return_limit_exceeded() {
    // k, oversample, stages, filters, subtree fan-out
    let db = seeded_db(5, 4, vec![], 3);
    let mut q = dense_query(Scope::Exact(path("c")), vec![1.0; 4], 21);
    assert_eq!(db.search(&q), Err(VectorError::LimitExceeded("k")));
    q.k = 0;
    assert!(db.search(&q).is_err());
    q.k = 1;
    q.stages[0].oversample = 5;
    assert_eq!(db.search(&q), Err(VectorError::LimitExceeded("oversample")));
    q.stages[0].oversample = 1;
    q.stages = vec![q.stages[0].clone(); 5];
    q.fusion = Fusion::Rrf { k: 60 };
    assert_eq!(db.search(&q), Err(VectorError::LimitExceeded("stages")));
    q.stages.truncate(1);
    q.filter = vec![
        AttrFilter::Eq {
            key: "a".into(),
            value: "b".into()
        };
        9
    ];
    assert_eq!(db.search(&q), Err(VectorError::LimitExceeded("filters")));
    q.filter.clear();
    q.stages[0].weight_milli = 1001;
    assert_eq!(
        db.search(&q),
        Err(VectorError::LimitExceeded("stage weight"))
    );
    // export batch and import batch
    assert!(db.export_records(&path("c"), None, 257).is_err());
    let mut db2 = mem_db();
    db2.create_collection(&path("c"), spec(vec![])).unwrap();
    let many: Vec<RecordBody> = (0..10_001).map(|i| rec(&format!("k{i}"), vec![])).collect();
    assert_eq!(
        db2.import_records(&path("c"), many),
        Err(VectorError::LimitExceeded("import batch"))
    );
}

#[test]
fn depth_children_and_fanout_limits() {
    let mut db = mem_db();
    let mut p = String::from("l0");
    db.create_collection(&path(&p), spec(vec![])).unwrap();
    for i in 1..8 {
        p.push_str(&format!("/l{i}"));
        db.create_collection(&path(&p), spec(vec![])).unwrap();
    }
    assert!(
        CollectionPath::parse(&format!("{p}/l8")).is_err(),
        "depth 9 refused"
    );
    // children per node
    db.create_collection(&path("r"), spec(vec![])).unwrap();
    for i in 0..CollectionPath::MAX_CHILDREN {
        db.create_collection(&path(&format!("r/c{i}")), spec(vec![]))
            .unwrap();
    }
    assert_eq!(
        db.create_collection(&path("r/extra"), spec(vec![])),
        Err(VectorError::LimitExceeded("children per collection"))
    );
    // subtree fan-out: 65 collections visited with default cap 64
    let mut db = VectorDb::open(
        None,
        VectorLimits {
            max_subtree_collections: 10,
            ..VectorLimits::default()
        },
    )
    .unwrap();
    db.create_collection(&path("r"), spec(vec![dense("text", 2, vec![])]))
        .unwrap();
    for i in 0..12 {
        db.create_collection(&path(&format!("r/c{i}")), spec(vec![]))
            .unwrap();
    }
    let q = dense_query(
        Scope::Subtree {
            path: path("r"),
            max_depth: 3,
        },
        vec![1.0, 0.0],
        3,
    );
    assert_eq!(
        db.search(&q),
        Err(VectorError::LimitExceeded("subtree collections"))
    );
    let q = dense_query(
        Scope::Subtree {
            path: path("r"),
            max_depth: 0,
        },
        vec![1.0, 0.0],
        3,
    );
    assert!(db.search(&q).is_ok());
}

#[test]
fn export_import_roundtrip_is_ascending_and_paged() {
    let src = seeded_db(40, 4, vec![], 5);
    let mut dst = mem_db();
    dst.create_collection(&path("c"), spec(vec![dense("text", 4, vec![])]))
        .unwrap();
    let mut after = None;
    let mut seen: Vec<RecordId> = Vec::new();
    loop {
        let page = src.export_records(&path("c"), after, 16).unwrap();
        if page.is_empty() {
            break;
        }
        for r in &page {
            seen.push(r.id().unwrap());
        }
        after = seen.last().copied();
        let rep = dst.import_records(&path("c"), page).unwrap();
        assert_eq!(rep.skipped, 0);
    }
    assert_eq!(seen.len(), 40);
    assert!(seen.windows(2).all(|w| w[0] < w[1]));
    assert_eq!(
        src.commitment(&path("c")).unwrap(),
        dst.commitment(&path("c")).unwrap()
    );
    // importing the same page again changes nothing and is counted as skipped
    let page = src.export_records(&path("c"), None, 16).unwrap();
    let rep = dst.import_records(&path("c"), page).unwrap();
    assert_eq!((rep.added, rep.replaced, rep.skipped), (0, 0, 16));
    // duplicate keys inside one import: the last one wins
    let mut d3 = mem_db();
    d3.create_collection(&path("c"), spec(vec![dense("text", 2, vec![])]))
        .unwrap();
    let rep = d3
        .import_records(
            &path("c"),
            vec![
                dense_rec("k", vec![1.0, 0.0]),
                dense_rec("k", vec![0.0, 1.0]),
            ],
        )
        .unwrap();
    assert_eq!((rep.added, rep.replaced), (1, 1));
    let got = d3.get(&path("c"), "k").unwrap().unwrap();
    assert_eq!(
        got.vectors.get("text"),
        Some(&VectorValue::Dense(vec![0.0, 1.0]))
    );
    // a single invalid record rejects the whole batch
    let bad = vec![dense_rec("ok", vec![1.0, 0.0]), dense_rec("bad", vec![1.0])];
    assert!(d3.import_records(&path("c"), bad).is_err());
    assert!(d3.get(&path("c"), "ok").unwrap().is_none());
}

#[test]
fn key_and_attr_hygiene() {
    let mut db = db_with_tree();
    for key in ["", &"k".repeat(129), "a\nb", "a\u{7}b"] {
        assert!(
            db.upsert(&path("a"), rec(key, vec![])).is_err(),
            "key {key:?}"
        );
    }
    let mut r = rec("k", vec![]);
    r.attrs = BTreeMap::from([("Bad Key".to_string(), "v".to_string())]);
    assert!(db.upsert(&path("a"), r).is_err());
    let mut r = rec("k", vec![]);
    r.attrs = BTreeMap::from([("ok".to_string(), "x".repeat(129))]);
    assert!(db.upsert(&path("a"), r).is_err());
    assert!(db.upsert(&path("a"), rec("fine", vec![])).is_ok());
}

#[test]
fn limits_clamp_to_hard_ceilings() {
    let l = VectorLimits {
        max_dim: u32::MAX,
        max_spaces: usize::MAX,
        max_records_per_collection: usize::MAX,
        max_total_bytes: u64::MAX,
        max_record_bytes: usize::MAX,
        max_k: usize::MAX,
        max_oversample: u16::MAX,
        max_subtree_collections: usize::MAX,
        max_sparse_nnz: usize::MAX,
        max_multi_vecs: usize::MAX,
    }
    .clamped();
    assert_eq!(l, VectorLimits::HARD);
    let z = VectorLimits {
        max_dim: 0,
        max_spaces: 0,
        max_records_per_collection: 0,
        max_total_bytes: 0,
        max_record_bytes: 0,
        max_k: 0,
        max_oversample: 0,
        max_subtree_collections: 0,
        max_sparse_nnz: 0,
        max_multi_vecs: 0,
    }
    .clamped();
    assert!(z.max_k >= 1 && z.max_dim >= 1);
}
