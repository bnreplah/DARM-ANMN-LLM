//! Search: exactness, Matryoshka refinement, sparse, multi-vector, fusion, filters.
mod common;
use common::*;
use darm_vector::*;

fn brute_top(db: &VectorDb, q: &[f32], k: usize) -> Vec<String> {
    // Independent reference: cosine in f64, ties by key (keys are in id order only by chance,
    // so compare sets for recall and use the engine for exact order tests below).
    let mut all: Vec<(f64, String)> = Vec::new();
    for key in (0..)
        .map(|i| format!("k{i:05}"))
        .take_while(|k| db.get(&path("c"), k).unwrap().is_some())
    {
        let body = db.get(&path("c"), &key).unwrap().unwrap();
        let Some(VectorValue::Dense(d)) = body.vectors.get("text") else {
            continue;
        };
        let dot: f64 = q
            .iter()
            .zip(d)
            .map(|(a, b)| f64::from(*a) * f64::from(*b))
            .sum();
        let nq: f64 = q.iter().map(|a| f64::from(*a).powi(2)).sum::<f64>().sqrt();
        let nd: f64 = d.iter().map(|a| f64::from(*a).powi(2)).sum::<f64>().sqrt();
        all.push((dot / (nq * nd), key));
    }
    all.sort_by(|a, b| b.0.total_cmp(&a.0));
    all.into_iter().take(k).map(|(_, k)| k).collect()
}

#[test]
fn flat_search_matches_reference_and_is_deterministic() {
    let db = seeded_db(300, 16, vec![], 21);
    let mut rng = Rng(99);
    for _ in 0..20 {
        let q = rng.vec(16);
        let hits = db
            .search(&dense_query(Scope::Exact(path("c")), q.clone(), 10))
            .unwrap();
        let got: Vec<String> = hits.iter().map(|h| h.key.clone()).collect();
        assert_eq!(got, brute_top(&db, &q, 10));
        let again = db
            .search(&dense_query(Scope::Exact(path("c")), q, 10))
            .unwrap();
        assert_eq!(hits, again);
        assert!(hits.windows(2).all(|w| w[0].rank_key >= w[1].rank_key));
    }
}

#[test]
fn ties_break_by_record_id() {
    let mut db = mem_db();
    db.create_collection(&path("c"), spec(vec![dense("text", 2, vec![])]))
        .unwrap();
    for i in 0..20 {
        db.upsert(&path("c"), dense_rec(&format!("dup{i}"), vec![1.0, 0.0]))
            .unwrap();
    }
    let hits = db
        .search(&dense_query(Scope::Exact(path("c")), vec![1.0, 0.0], 20))
        .unwrap();
    assert_eq!(hits.len(), 20);
    assert!(
        hits.windows(2)
            .all(|w| w[0].rank_key == w[1].rank_key && w[0].id < w[1].id)
    );
}

#[test]
fn metrics_dot_and_l2() {
    let mut db = mem_db();
    let mk = |metric| SpaceSpec {
        name: "text".into(),
        embedder: "e".into(),
        kind: SpaceKind::Dense {
            dim: 2,
            metric,
            levels: vec![],
            quant: Quant::F32,
        },
    };
    db.create_collection(&path("d"), spec(vec![mk(Metric::Dot)]))
        .unwrap();
    db.create_collection(&path("l"), spec(vec![mk(Metric::L2)]))
        .unwrap();
    for p in ["d", "l"] {
        db.upsert(&path(p), dense_rec("near", vec![1.0, 1.0]))
            .unwrap();
        db.upsert(&path(p), dense_rec("big", vec![10.0, 10.0]))
            .unwrap();
    }
    let top = |p: &str| {
        db.search(&dense_query(Scope::Exact(path(p)), vec![1.0, 1.0], 1))
            .unwrap()[0]
            .key
            .clone()
    };
    assert_eq!(top("d"), "big");
    assert_eq!(top("l"), "near");
}

#[test]
fn matryoshka_two_stage_rescoring_and_recall() {
    // Records are generated so that the first 16 dims carry most of the signal.
    let dim = 64usize;
    let mut db = mem_db();
    db.create_collection(
        &path("c"),
        spec(vec![dense("text", dim as u32, vec![16, 32, 64])]),
    )
    .unwrap();
    let mut rng = Rng(2024);
    for i in 0..2000 {
        let mut v = rng.vec(dim);
        for x in v.iter_mut().skip(16) {
            *x *= 0.3;
        }
        db.upsert(&path("c"), dense_rec(&format!("k{i:05}"), v))
            .unwrap();
    }
    let (mut hit, mut total) = (0usize, 0usize);
    for _ in 0..50 {
        let mut q = rng.vec(dim);
        for x in q.iter_mut().skip(16) {
            *x *= 0.3;
        }
        let exact = db
            .search(&dense_query(Scope::Exact(path("c")), q.clone(), 10))
            .unwrap();
        let mut two = dense_query(Scope::Exact(path("c")), q, 10);
        two.stages[0].coarse_dim = Some(16);
        two.stages[0].oversample = 4;
        let approx = db.search(&two).unwrap();
        // two-stage results carry full-vector scores: each equals the exact score of that id
        for h in &approx {
            let e = exact.iter().find(|x| x.id == h.id);
            if let Some(e) = e {
                assert_eq!(e.rank_key, h.rank_key, "rescored with the full vector");
            }
        }
        assert!(approx.windows(2).all(|w| w[0].rank_key >= w[1].rank_key));
        let want: std::collections::BTreeSet<_> = exact.iter().map(|h| h.id).collect();
        hit += approx.iter().filter(|h| want.contains(&h.id)).count();
        total += exact.len();
    }
    let recall = hit as f64 / total as f64;
    println!(
        "MEASURED matryoshka recall@10 (coarse_dim=16 of 64, oversample=4, 2000 synthetic records, 50 queries, seed 2024): {recall:.3}"
    );
    assert!(
        recall > 0.5,
        "sanity floor only, not a benchmark claim: {recall}"
    );
    // coarse_dim must be a declared level
    let mut bad = dense_query(Scope::Exact(path("c")), vec![0.5; dim], 3);
    bad.stages[0].coarse_dim = Some(17);
    assert!(matches!(db.search(&bad), Err(VectorError::InvalidSpace(_))));
    // coarse_dim = full dim is the same as no coarse stage
    let q = Rng(5).vec(dim);
    let a = db
        .search(&dense_query(Scope::Exact(path("c")), q.clone(), 5))
        .unwrap();
    let mut b = dense_query(Scope::Exact(path("c")), q, 5);
    b.stages[0].coarse_dim = Some(64);
    assert_eq!(a, db.search(&b).unwrap());
}

#[test]
fn sparse_search_and_filters() {
    let mut db = mem_db();
    db.create_collection(&path("c"), spec(vec![sparse("lex", 1000)]))
        .unwrap();
    for (key, idx, val, tag) in [
        ("a", vec![1u32, 2], vec![1.0f32, 1.0], "x"),
        ("b", vec![2, 3], vec![3.0, 1.0], "y"),
        ("c", vec![9], vec![5.0], "x"),
    ] {
        let mut r = rec(
            key,
            vec![(
                "lex",
                VectorValue::Sparse {
                    indices: idx,
                    values: val,
                },
            )],
        );
        r.attrs.insert("tag".into(), tag.into());
        db.upsert(&path("c"), r).unwrap();
    }
    let mk = |filter: Vec<AttrFilter>| Query {
        scope: Scope::Exact(path("c")),
        stages: vec![Stage {
            space: "lex".into(),
            vector: VectorValue::Sparse {
                indices: vec![2, 9],
                values: vec![1.0, 0.2],
            },
            weight_milli: 1000,
            coarse_dim: None,
            oversample: 1,
            embedder: None,
        }],
        k: 5,
        filter,
        fusion: Fusion::SingleStage,
        min_score: None,
    };
    let keys = |q: Query| {
        db.search(&q)
            .unwrap()
            .into_iter()
            .map(|h| h.key)
            .collect::<Vec<_>>()
    };
    let all = keys(mk(vec![]));
    assert_eq!(all[0], "b");
    let mut rest = all[1..].to_vec();
    rest.sort();
    assert_eq!(
        rest,
        ["a", "c"],
        "a and c tie at 1.0; the id decides their order"
    );
    let mut x_only = keys(mk(vec![AttrFilter::Eq {
        key: "tag".into(),
        value: "x".into(),
    }]));
    x_only.sort();
    assert_eq!(x_only, ["a", "c"]);
    assert_eq!(
        keys(mk(vec![AttrFilter::Not {
            key: "tag".into(),
            value: "x".into()
        }])),
        ["b"]
    );
    assert_eq!(
        keys(mk(vec![AttrFilter::In {
            key: "tag".into(),
            values: vec!["y".into(), "z".into()]
        }])),
        ["b"]
    );
    let mut q = mk(vec![]);
    q.min_score = Some(2.5);
    assert_eq!(keys(q), ["b"]);
    let mut q = mk(vec![]);
    q.min_score = Some(f32::NAN);
    assert!(db.search(&q).is_err());
}

#[test]
fn multi_vector_rescoring_and_scan_rules() {
    let mut db = mem_db();
    db.create_collection(
        &path("c"),
        spec(vec![dense("text", 2, vec![]), multi("tok", 2, 4)]),
    )
    .unwrap();
    // text says all three are equally close to the query; tokens decide.
    let rows = [
        ("a", vec![vec![1.0, 0.0], vec![0.0, 1.0]]),
        ("b", vec![vec![1.0, 0.0]]),
        ("c", vec![vec![0.0, 1.0]]),
    ];
    for (key, toks) in rows {
        db.upsert(
            &path("c"),
            rec(
                key,
                vec![
                    ("text", VectorValue::Dense(vec![1.0, 1.0])),
                    ("tok", VectorValue::Multi(toks)),
                ],
            ),
        )
        .unwrap();
    }
    let stage_text = Stage {
        space: "text".into(),
        vector: VectorValue::Dense(vec![1.0, 1.0]),
        weight_milli: 1,
        coarse_dim: None,
        oversample: 4,
        embedder: None,
    };
    let stage_tok = Stage {
        space: "tok".into(),
        vector: VectorValue::Multi(vec![vec![1.0, 0.0], vec![0.0, 1.0]]),
        weight_milli: 1000,
        coarse_dim: None,
        oversample: 4,
        embedder: None,
    };
    let q = Query {
        scope: Scope::Exact(path("c")),
        stages: vec![stage_text, stage_tok.clone()],
        k: 3,
        filter: vec![],
        fusion: Fusion::Rrf { k: 60 },
        min_score: None,
    };
    let hits = db.search(&q).unwrap();
    assert_eq!(hits[0].key, "a", "MaxSim of a is 2, others 1");
    assert_eq!(hits[0].stage_scores.len(), 2);
    // multi alone: allowed while the scope is within flat_max
    let alone = Query {
        stages: vec![stage_tok],
        fusion: Fusion::SingleStage,
        ..q.clone()
    };
    assert_eq!(db.search(&alone).unwrap()[0].key, "a");
    // above flat_max: unsupported
    let mut small = mem_db();
    let mut cs = spec(vec![multi("tok", 2, 4)]);
    cs.index.flat_max = 2;
    small.create_collection(&path("c"), cs).unwrap();
    for i in 0..3 {
        small
            .upsert(
                &path("c"),
                rec(
                    &format!("k{i}"),
                    vec![("tok", VectorValue::Multi(vec![vec![1.0, 0.0]]))],
                ),
            )
            .unwrap();
    }
    assert!(matches!(
        small.search(&alone),
        Err(VectorError::Unsupported(_))
    ));
}

#[test]
fn rrf_weights_are_integer_and_stable() {
    let mut db = mem_db();
    db.create_collection(
        &path("c"),
        spec(vec![dense("text", 2, vec![]), sparse("lex", 10)]),
    )
    .unwrap();
    // x wins on dense, y wins on sparse.
    db.upsert(
        &path("c"),
        rec(
            "x",
            vec![
                ("text", VectorValue::Dense(vec![1.0, 0.0])),
                (
                    "lex",
                    VectorValue::Sparse {
                        indices: vec![1],
                        values: vec![1.0],
                    },
                ),
            ],
        ),
    )
    .unwrap();
    db.upsert(
        &path("c"),
        rec(
            "y",
            vec![
                ("text", VectorValue::Dense(vec![0.0, 1.0])),
                (
                    "lex",
                    VectorValue::Sparse {
                        indices: vec![0],
                        values: vec![9.0],
                    },
                ),
            ],
        ),
    )
    .unwrap();
    let mk = |w_dense: u16, w_lex: u16| Query {
        scope: Scope::Exact(path("c")),
        stages: vec![
            Stage {
                space: "text".into(),
                vector: VectorValue::Dense(vec![1.0, 0.0]),
                weight_milli: w_dense,
                coarse_dim: None,
                oversample: 2,
                embedder: None,
            },
            Stage {
                space: "lex".into(),
                vector: VectorValue::Sparse {
                    indices: vec![0, 1],
                    values: vec![1.0, 0.5],
                },
                weight_milli: w_lex,
                coarse_dim: None,
                oversample: 2,
                embedder: None,
            },
        ],
        k: 2,
        filter: vec![],
        fusion: Fusion::Rrf { k: 60 },
        min_score: None,
    };
    assert_eq!(db.search(&mk(900, 100)).unwrap()[0].key, "x");
    assert_eq!(db.search(&mk(100, 900)).unwrap()[0].key, "y");
    let a = db.search(&mk(500, 500)).unwrap();
    assert_eq!(a, db.search(&mk(500, 500)).unwrap());
    // exact integer arithmetic: weight 500 at rank 1 and rank 2, k=60
    let expected = 500i64 * 1_000_000_000 / 61 + 500i64 * 1_000_000_000 / 62;
    assert_eq!(a[0].rank_key, expected);
    assert_eq!(
        a[0].score_milli(),
        (expected + 500_000).div_euclid(1_000_000)
    );
}

#[test]
fn embedder_and_space_errors() {
    let db = seeded_db(3, 4, vec![], 1);
    let mut q = dense_query(Scope::Exact(path("c")), vec![1.0; 4], 1);
    q.stages[0].embedder = Some("other/emb".into());
    assert!(matches!(
        db.search(&q),
        Err(VectorError::EmbedderMismatch { .. })
    ));
    q.stages[0].embedder = Some("test/emb".into());
    assert!(db.search(&q).is_ok());
    q.stages[0].space = "nope".into();
    assert!(matches!(db.search(&q), Err(VectorError::UnknownSpace(_))));
    let mut q = dense_query(Scope::Exact(path("c")), vec![1.0; 3], 1);
    assert!(matches!(
        db.search(&q),
        Err(VectorError::DimensionMismatch { .. })
    ));
    q.stages[0].vector = VectorValue::Sparse {
        indices: vec![],
        values: vec![],
    };
    assert!(db.search(&q).is_err());
    assert!(
        db.search(&dense_query(Scope::Exact(path("missing")), vec![1.0; 4], 1))
            .is_err()
    );
    // SingleStage with two stages is refused
    let mut q = dense_query(Scope::Exact(path("c")), vec![1.0; 4], 1);
    q.stages.push(q.stages[0].clone());
    assert!(matches!(db.search(&q), Err(VectorError::Unsupported(_))));
}

#[test]
fn subtree_search_merges_deterministically_across_collections() {
    let mut db = mem_db();
    db.create_collection(&path("r"), spec(vec![dense("text", 3, vec![])]))
        .unwrap();
    let mut rng = Rng(8);
    for c in ["r/a", "r/b", "r/c"] {
        db.create_collection(&path(c), spec(vec![])).unwrap();
        for i in 0..30 {
            db.upsert(&path(c), dense_rec(&format!("k{i}"), rng.vec(3)))
                .unwrap();
        }
    }
    // identical record in two collections: both appear, ordered by collection path
    db.upsert(&path("r/a"), dense_rec("same", vec![5.0, 5.0, 5.0]))
        .unwrap();
    db.upsert(&path("r/b"), dense_rec("same", vec![5.0, 5.0, 5.0]))
        .unwrap();
    let q = dense_query(
        Scope::Subtree {
            path: path("r"),
            max_depth: 2,
        },
        vec![5.0, 5.0, 5.0],
        5,
    );
    let hits = db.search(&q).unwrap();
    assert_eq!(hits[0].collection, path("r/a"));
    assert_eq!(hits[1].collection, path("r/b"));
    assert_eq!(hits[0].id, hits[1].id);
    assert_eq!(hits, db.search(&q).unwrap());
}

#[test]
fn overlay_returns_integer_scores_and_audit_facts() {
    struct E;
    impl TextEmbedder for E {
        fn embedder_id(&self) -> &str {
            "test/emb"
        }
        fn dimensions(&self) -> usize {
            4
        }
        fn embed(&self, text: &str) -> Vec<f32> {
            let mut v = vec![0.0; 4];
            if let Some(slot) = v.get_mut(text.len() % 4) {
                *slot = 1.0;
            }
            v
        }
    }
    let mut db = mem_db();
    db.create_collection(&path("c"), spec(vec![dense("text", 4, vec![])]))
        .unwrap();
    db.upsert(&path("c"), dense_rec("k1", vec![0.0, 1.0, 0.0, 0.0]))
        .unwrap();
    db.upsert(&path("c"), dense_rec("k0", vec![1.0, 0.0, 0.0, 0.0]))
        .unwrap();
    let (hits, audit) = overlay_search(&db, &path("c"), "text", &E, "a", None, 2).unwrap();
    assert_eq!(hits[0].key, "k1");
    assert_eq!(hits[0].score_milli, 1000);
    assert_eq!(audit.embedder, "test/emb");
    assert_eq!(
        audit.tree_root,
        db.commitment(&path("c")).unwrap().tree_root
    );
    // wrong embedder id, bad text size, unknown space
    struct Other;
    impl TextEmbedder for Other {
        fn embedder_id(&self) -> &str {
            "other"
        }
        fn dimensions(&self) -> usize {
            4
        }
        fn embed(&self, _: &str) -> Vec<f32> {
            vec![f32::NAN; 4]
        }
    }
    assert!(matches!(
        overlay_search(&db, &path("c"), "text", &Other, "a", None, 1),
        Err(VectorError::EmbedderMismatch { .. })
    ));
    assert!(
        overlay_search(
            &db,
            &path("c"),
            "text",
            &E,
            &"x".repeat(MAX_OVERLAY_TEXT_BYTES + 1),
            None,
            1
        )
        .is_err()
    );
    assert!(overlay_search(&db, &path("c"), "zzz", &E, "a", None, 1).is_err());
    assert!(embed_checked(&Other, "a", 4).is_err());
}
