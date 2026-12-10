// Test code: long scenario tests are intentional.
#![allow(
    clippy::cognitive_complexity,
    clippy::type_complexity,
    clippy::cloned_ref_to_slice_refs,
    clippy::needless_borrow
)]
mod common;
use common::*;
use darm_context::*;
use darm_core::Hash32;

fn rich(
    text: &str,
    at: u64,
    who: &[&str],
    concepts: &[&str],
    aff: Option<(i16, i16)>,
) -> SegmentDraft {
    SegmentDraft {
        text: text.to_string(),
        start_ms: at,
        participants: who.iter().map(|s| s.to_string()).collect(),
        summary: format!("summary of {text}"),
        concepts: concepts.iter().map(|s| s.to_string()).collect(),
        affect: aff.map(|(v, a)| Affect {
            valence_milli: v,
            activation_milli: a,
        }),
    }
}

fn corpus() -> Vec<SegmentDraft> {
    vec![
        rich(
            "morning standup about the rust migration",
            1_000,
            &["ana", "bo"],
            &["rust", "migration"],
            Some((200, 300)),
        ),
        rich(
            "lunch chat about hiking trips",
            2_000,
            &["ana"],
            &["hiking", "travel"],
            Some((800, 600)),
        ),
        rich(
            "incident review: database outage",
            3_000,
            &["bo", "cy"],
            &["incident", "database"],
            Some((-700, 900)),
        ),
        rich(
            "planning the rust release",
            4_000,
            &["ana", "cy"],
            &["rust", "release"],
            Some((300, 500)),
        ),
        rich(
            "quiet notes on the database schema",
            5_000,
            &["bo"],
            &["database", "schema"],
            None,
        ),
        rich(
            "hiking gear list",
            6_000,
            &["ana"],
            &["hiking", "gear"],
            Some((700, 400)),
        ),
    ]
}

fn fill(s: &mut ContextStore, order: &[usize]) {
    let c = corpus();
    for &i in order {
        s.scribe_ingest(
            &Principal::Operator,
            &ns("mem"),
            c[i].clone(),
            node(1),
            10 + i as u64,
        )
        .unwrap();
    }
}

fn store() -> ContextStore {
    mem_store(1, ContextPolicy::closed(node(1)))
}

#[test]
fn scribe_ingest_row_blob_and_idempotence() {
    let mut s = store();
    let op = Principal::Operator;
    let d = rich(
        "hello world segment",
        77,
        &["zed", "amy", "amy"],
        &["b", "a", "a"],
        None,
    );
    let (id, src) = s
        .scribe_ingest(&op, &ns("mem"), d.clone(), node(1), 1)
        .unwrap();
    let (id2, src2) = s.scribe_ingest(&op, &ns("mem"), d, node(1), 2).unwrap();
    assert_eq!((id, src), (id2, src2));
    assert_eq!(s.segment_count(&ns("mem")), 1);
    let row = s.segment(&ns("mem"), &id).unwrap();
    assert_eq!(row.participants, ["amy", "zed"]);
    assert_eq!(row.concepts, ["a", "b"]);
    assert_eq!(row.tokens, 5);
    assert_eq!(row.id(), id);
    assert_eq!(
        s.resolve(&op, &ns("mem"), &src, 3).unwrap().bytes,
        b"hello world segment"
    );
    // No-model fallback summary.
    let (id3, _) = s
        .scribe_ingest(&op, &ns("mem"), draft("first line\nsecond", 5), node(1), 4)
        .unwrap();
    assert_eq!(s.segment(&ns("mem"), &id3).unwrap().summary, "first line");
    // Hostile drafts.
    let mut bad = draft("x", 1);
    bad.concepts = vec!["UPPER".into()];
    assert!(s.scribe_ingest(&op, &ns("mem"), bad, node(1), 5).is_err());
    let mut bad = draft("x", 1);
    bad.participants = (0..17).map(|i| format!("p{i}")).collect();
    assert!(s.scribe_ingest(&op, &ns("mem"), bad, node(1), 5).is_err());
    let mut bad = draft("x", 1);
    bad.summary = "z".repeat(1025);
    assert!(s.scribe_ingest(&op, &ns("mem"), bad, node(1), 5).is_err());
    let mut bad = draft("x", 1);
    bad.affect = Some(Affect {
        valence_milli: 5000,
        activation_milli: 0,
    });
    assert!(s.scribe_ingest(&op, &ns("mem"), bad, node(1), 5).is_err());
    assert!(
        s.scribe_ingest(&op, &ns("mem"), draft("   ", 1), node(1), 5)
            .is_err()
    );
    // Policy applies.
    assert!(
        s.scribe_ingest(
            &Principal::Api {
                allowed: vec![ns("mem")]
            },
            &ns("mem"),
            draft("y", 1),
            node(1),
            5
        )
        .is_err()
    );
}

#[test]
fn catalog_root_is_independent_of_ingest_order() {
    let mut a = store();
    let mut b = store();
    fill(&mut a, &[0, 1, 2, 3, 4, 5]);
    fill(&mut b, &[5, 3, 1, 4, 0, 2]);
    assert_eq!(a.catalog_root(&ns("mem")), b.catalog_root(&ns("mem")));
    assert_ne!(a.catalog_root(&ns("mem")), a.catalog_root(&ns("other")));
    let mut c = store();
    fill(&mut c, &[0, 1, 2, 3, 4]);
    assert_ne!(a.catalog_root(&ns("mem")), c.catalog_root(&ns("mem")));
    // Identical queries over differently ordered ingests give identical results.
    let mut p = profile(&ns("mem"));
    p.keywords = vec!["rust".into()];
    p.concepts_any = vec!["rust".into()];
    p.expand = Some(GraphExpand {
        kind: RelationKind::CoOccurrence,
        learned: false,
        depth: 2,
    });
    p.weights.graph_milli = 300;
    let ra = a.execute(&Principal::Operator, &p, None, 99).unwrap();
    let rb = b.execute(&Principal::Operator, &p, None, 99).unwrap();
    assert_eq!(ra, rb);
    assert_eq!(ra.digest(), rb.digest());
}

#[test]
fn ranking_filters_and_breakdown() {
    let mut s = store();
    fill(&mut s, &[0, 1, 2, 3, 4, 5]);
    let op = Principal::Operator;
    let mut p = profile(&ns("mem"));
    p.concepts_any = vec!["rust".into()];
    p.keywords = vec!["release".into()];
    let r = s.execute(&op, &p, None, 100).unwrap();
    // "planning the rust release" matches both terms, "morning standup ... rust" one.
    assert_eq!(r.hits.len(), 2);
    assert!(r.hits[0].summary.contains("rust release"));
    assert_eq!(r.hits[0].score_milli, 500 + 500);
    assert_eq!(r.hits[1].score_milli, 500);
    assert!(r.hits[0].breakdown.iter().any(|(n, _)| n == "keyword"));
    assert!(!r.vector_assisted);
    assert_eq!(r.epoch, 0);
    // Hard filters.
    let mut p = profile(&ns("mem"));
    p.participants = vec!["ana".into()];
    p.concepts_all = vec!["hiking".into()];
    p.weights = Weights {
        concept_milli: 1000,
        ..Weights::default()
    };
    let r = s.execute(&op, &p, None, 101).unwrap();
    assert_eq!(r.hits.len(), 2);
    assert!(r.hits.iter().all(|h| h.summary.contains("hiking")));
    // Time window + order.
    let mut p = profile(&ns("mem"));
    p.time = Some(TimeFilter {
        from_ms: 2_000,
        to_ms: 4_000,
    });
    p.weights = Weights {
        time_milli: 1000,
        ..Weights::default()
    };
    p.order = Order::TimeAsc;
    let r = s.execute(&op, &p, None, 102).unwrap();
    assert_eq!(r.hits.len(), 3);
    let starts: Vec<u64> = r
        .hits
        .iter()
        .map(|h| s.segment(&ns("mem"), &h.segment).unwrap().start_ms)
        .collect();
    assert_eq!(starts, [2_000, 3_000, 4_000]);
    p.order = Order::TimeDesc;
    let r = s.execute(&op, &p, None, 103).unwrap();
    assert_eq!(
        s.segment(&ns("mem"), &r.hits[0].segment).unwrap().start_ms,
        4_000
    );
    // Affect box: negative valence only.
    let mut p = profile(&ns("mem"));
    p.affect = Some(AffectBox {
        valence_min: -1000,
        valence_max: -300,
        activation_min: 0,
        activation_max: 1000,
    });
    p.weights = Weights {
        affect_milli: 1000,
        ..Weights::default()
    };
    let r = s.execute(&op, &p, None, 104).unwrap();
    assert_eq!(r.hits.len(), 1);
    assert!(r.hits[0].summary.contains("outage"));
    // Pure filter (no soft terms) returns candidates with score 0, ordered by id.
    let mut p = profile(&ns("mem"));
    p.weights = Weights::default();
    p.participants = vec!["cy".into()];
    let r = s.execute(&op, &p, None, 105).unwrap();
    assert_eq!(r.hits.len(), 2);
    let ids: Vec<_> = r.hits.iter().map(|h| h.segment).collect();
    let mut sorted = ids.clone();
    sorted.sort();
    assert_eq!(ids, sorted);
    // k bounds.
    let mut p = profile(&ns("mem"));
    p.weights = Weights::default();
    p.k = 2;
    assert_eq!(s.execute(&op, &p, None, 106).unwrap().hits.len(), 2);
}

#[test]
fn graph_expansion_depth_and_relations() {
    let mut s = store();
    fill(&mut s, &[0, 1, 2, 3, 4, 5]);
    let op = Principal::Operator;
    // Temporal adjacency: segment at 3000 neighbours 2000 and 4000.
    let mut p = profile(&ns("mem"));
    p.keywords = vec!["outage".into()];
    p.weights = Weights {
        keyword_milli: 1000,
        graph_milli: 500,
        ..Weights::default()
    };
    p.expand = Some(GraphExpand {
        kind: RelationKind::TemporalAdjacency,
        learned: false,
        depth: 1,
    });
    let r = s.execute(&op, &p, None, 1).unwrap();
    assert_eq!(r.hits.len(), 3);
    assert!(r.hits[0].summary.contains("outage"));
    assert!(r.hits[1].breakdown.iter().all(|(n, _)| n == "graph"));
    p.expand = Some(GraphExpand {
        kind: RelationKind::TemporalAdjacency,
        learned: false,
        depth: 2,
    });
    let r2 = s.execute(&op, &p, None, 2).unwrap();
    assert_eq!(r2.hits.len(), 5); // depth 2 reaches 1000 and 5000 as well
    // Relations API.
    let seg = r.hits[0].segment;
    let rel = s.relations(&ns("mem"), &seg, RelationKind::TemporalAdjacency, 10);
    assert_eq!(rel.len(), 2);
    assert!(rel[0].weight_milli >= rel[1].weight_milli);
    let co = s.relations(&ns("mem"), &seg, RelationKind::CoOccurrence, 10);
    assert!(!co.is_empty());
    let th = s.relations(&ns("mem"), &seg, RelationKind::ThematicCohesion, 10);
    assert_eq!(th.len(), 1); // shares "database" with the schema notes
    let af = s.relations(&ns("mem"), &seg, RelationKind::AffectiveResonance, 10);
    assert!(af.iter().all(|r| r.to != seg));
    assert!(
        s.relations(&ns("mem"), &seg, RelationKind::CoOccurrence, 0)
            .is_empty()
    );
}

struct Paths;
impl PathwaySource for Paths {
    fn epoch(&self) -> u64 {
        7
    }
    fn root(&self) -> Hash32 {
        Hash32::digest("t", b"snapshot-7")
    }
    fn neighbours(&self, _: &SegmentId, _: usize) -> Vec<(SegmentId, u32)> {
        Vec::new()
    }
}

struct Learned(Vec<SegmentId>);
impl PathwaySource for Learned {
    fn epoch(&self) -> u64 {
        3
    }
    fn root(&self) -> Hash32 {
        Hash32::digest("t", b"snapshot-3")
    }
    fn neighbours(&self, _: &SegmentId, limit: usize) -> Vec<(SegmentId, u32)> {
        self.0.iter().take(limit).map(|s| (*s, 900)).collect()
    }
}

#[test]
fn learned_pathways_are_pinned_and_recorded() {
    let mut s = store();
    fill(&mut s, &[0, 1, 2, 3, 4, 5]);
    let op = Principal::Operator;
    let hiking = s
        .execute(
            &op,
            &{
                let mut p = profile(&ns("mem"));
                p.keywords = vec!["hiking gear".into()];
                p
            },
            None,
            1,
        )
        .unwrap()
        .hits[0]
        .segment;
    let mut p = profile(&ns("mem"));
    p.keywords = vec!["outage".into()];
    p.weights = Weights {
        keyword_milli: 1000,
        graph_milli: 400,
        ..Weights::default()
    };
    p.expand = Some(GraphExpand {
        kind: RelationKind::CoOccurrence,
        learned: true,
        depth: 1,
    });
    let plain = s.execute(&op, &p, None, 2).unwrap();
    let with = s.execute(&op, &p, Some(&Learned(vec![hiking])), 3).unwrap();
    assert_eq!(with.epoch, 3);
    assert!(with.hits.iter().any(|h| h.segment == hiking));
    assert!(plain.hits.iter().all(|h| h.segment != hiking));
    assert_ne!(with.state_root, plain.state_root); // pathway root is folded in
    // Pathways ignored when the profile does not ask for learned edges.
    p.expand = Some(GraphExpand {
        kind: RelationKind::CoOccurrence,
        learned: false,
        depth: 1,
    });
    let r = s.execute(&op, &p, Some(&Paths), 4).unwrap();
    assert_eq!(r.epoch, 0);
    let tail = s.audit_tail(1);
    assert!(matches!(&tail[0].kind, AuditKind::Query { epoch: 0, .. }));
}

#[test]
fn determinism_20_runs_and_across_restart() {
    let me = node(1);
    let dir = tempfile::tempdir().unwrap();
    let mut p = profile(&ns("mem"));
    p.keywords = vec!["rust".into(), "database".into()];
    p.concepts_any = vec!["rust".into(), "database".into()];
    p.expand = Some(GraphExpand {
        kind: RelationKind::ThematicCohesion,
        learned: false,
        depth: 2,
    });
    p.weights.graph_milli = 200;
    let mut first_hits = None;
    let mut digests = Vec::new();
    {
        let mut s = open_dir(dir.path(), 1, ContextPolicy::closed(me)).unwrap();
        fill(&mut s, &[0, 1, 2, 3, 4, 5]);
        for i in 0..20 {
            let r = s
                .execute(&Principal::Operator, &p, None, 1_000 + i)
                .unwrap();
            let bytes = format!("{:?}", r.hits);
            match &first_hits {
                None => first_hits = Some((bytes, r.state_root)),
                Some((b, root)) => {
                    assert_eq!(*b, bytes);
                    assert_eq!(*root, r.state_root);
                }
            }
            digests.push(r.digest());
        }
    }
    let mut s = open_dir(dir.path(), 1, ContextPolicy::closed(me)).unwrap();
    let r = s.execute(&Principal::Operator, &p, None, 5_000).unwrap();
    let (b, root) = first_hits.unwrap();
    assert_eq!(format!("{:?}", r.hits), b);
    assert_eq!(r.state_root, root);
    assert!(digests.iter().all(|d| *d == digests[0]));
    assert_eq!(r.digest(), digests[0]);
    // The result changes when the catalog changes.
    s.scribe_ingest(
        &Principal::Operator,
        &ns("mem"),
        rich("more rust database news", 9_000, &[], &["rust"], None),
        me,
        6_000,
    )
    .unwrap();
    let r2 = s.execute(&Principal::Operator, &p, None, 7_000).unwrap();
    assert_ne!(r2.state_root, root);
    assert_ne!(r2.digest(), digests[0]);
}

#[test]
fn audit_audit_audit_one_event_per_query_and_denials() {
    let mut s = store();
    fill(&mut s, &[0, 1]);
    let op = Principal::Operator;
    let n0 = s.audit_len();
    let mut p = profile(&ns("mem"));
    p.keywords = vec!["rust".into()];
    let r = s.execute(&op, &p, None, 50).unwrap();
    assert_eq!(s.audit_len(), n0 + 1);
    let e = &s.audit_tail(1)[0];
    match &e.kind {
        AuditKind::Query {
            profile_id,
            result,
            vector_assisted,
            epoch,
        } => {
            assert_eq!(*profile_id, p.id());
            assert_eq!(*result, r.digest());
            assert!(!vector_assisted);
            assert_eq!(*epoch, 0);
        }
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(e.at_ms, 50);
    assert_eq!(e.principal, "operator");
    // Denied call is logged.
    let a = Principal::Api { allowed: vec![] };
    assert!(s.execute(&a, &p, None, 51).is_err());
    assert!(matches!(&s.audit_tail(1)[0].kind, AuditKind::Deny { .. }));
    // Invalid profile is logged and rejected.
    let mut bad = p.clone();
    bad.k = 0;
    assert!(s.execute(&op, &bad, None, 52).is_err());
    assert!(matches!(&s.audit_tail(1)[0].kind, AuditKind::Deny { op } if op == "query:invalid"));
    // Whole chain verifies; any tamper breaks it.
    let events = s.audit_tail(1000);
    let head = verify_chain(&events).unwrap();
    assert_eq!(head, s.audit_head());
    for i in 0..events.len() {
        let mut t = events.clone();
        t[i].at_ms ^= 1;
        match verify_chain(&t) {
            Err(_) => {}
            // The last event has no successor to expose the edit; the head
            // (which NamespaceHead carries and the ledger anchors) differs.
            Ok(h) => {
                assert_eq!(i, events.len() - 1);
                assert_ne!(h, s.audit_head());
            }
        }
    }
    let mut t = events.clone();
    if let AuditKind::Query {
        vector_assisted, ..
    } = &mut t[events.len() - 3].kind
    {
        *vector_assisted = true;
        assert!(verify_chain(&t).is_err());
    }
}

#[test]
fn profile_validation_rejects_hostile_input() {
    let base = profile(&ns("mem"));
    assert!(base.validate().is_ok());
    let mut cases: Vec<Box<dyn Fn(&mut QueryProfile)>> = vec![
        Box::new(|p| p.k = 0),
        Box::new(|p| p.k = 51),
        Box::new(|p| p.keywords = vec!["x".repeat(10_000)]),
        Box::new(|p| p.keywords = (0..17).map(|i| format!("k{i}")).collect()),
        Box::new(|p| p.keywords = vec!["bad\u{0}nul".into()]),
        Box::new(|p| p.keywords = vec!["bell\u{7}".into()]),
        Box::new(|p| p.keywords = vec!["   ".into()]),
        Box::new(|p| p.participants = vec!["line\nbreak".into()]),
        Box::new(|p| p.participants = (0..17).map(|i| format!("p{i}")).collect()),
        Box::new(|p| p.concepts_any = vec!["Has Space".into()]),
        Box::new(|p| p.concepts_all = vec!["ünï".into()]),
        Box::new(|p| p.concepts_any = (0..17).map(|i| format!("c{i}")).collect()),
        Box::new(|p| {
            p.time = Some(TimeFilter {
                from_ms: 9,
                to_ms: 1,
            })
        }),
        Box::new(|p| p.weights.time_milli = 1001),
        Box::new(|p| {
            p.expand = Some(GraphExpand {
                kind: RelationKind::CoOccurrence,
                learned: false,
                depth: 3,
            })
        }),
        Box::new(|p| {
            p.expand = Some(GraphExpand {
                kind: RelationKind::CoOccurrence,
                learned: false,
                depth: 0,
            })
        }),
        Box::new(|p| {
            p.affect = Some(AffectBox {
                valence_min: 5,
                valence_max: 1,
                activation_min: 0,
                activation_max: 1,
            })
        }),
        Box::new(|p| {
            p.affect = Some(AffectBox {
                valence_min: -2000,
                valence_max: 1,
                activation_min: 0,
                activation_max: 1,
            })
        }),
        Box::new(|p| p.overlays = (0..5).map(|i| format!("o{i}")).collect()),
        Box::new(|p| p.overlays = vec!["Bad Name".into()]),
        Box::new(|p| {
            p.vector = Some(VectorOverlay {
                collection: "other/c".into(),
                space: "dense".into(),
                text: "q".into(),
                weight_milli: 5,
                coarse_dim: None,
            })
        }),
        Box::new(|p| {
            p.vector = Some(VectorOverlay {
                collection: "mem/c".into(),
                space: "Bad Space".into(),
                text: "q".into(),
                weight_milli: 5,
                coarse_dim: None,
            })
        }),
        Box::new(|p| {
            p.vector = Some(VectorOverlay {
                collection: "mem/c".into(),
                space: "dense".into(),
                text: "t".repeat(3000),
                weight_milli: 5,
                coarse_dim: None,
            })
        }),
        Box::new(|p| {
            p.vector = Some(VectorOverlay {
                collection: "mem/c".into(),
                space: "dense".into(),
                text: "q".into(),
                weight_milli: 5000,
                coarse_dim: None,
            })
        }),
        Box::new(|p| {
            p.vector = Some(VectorOverlay {
                collection: "mem/c".into(),
                space: "dense".into(),
                text: "q".into(),
                weight_milli: 5,
                coarse_dim: Some(0),
            })
        }),
    ];
    for (i, f) in cases.drain(..).enumerate() {
        let mut p = base.clone();
        f(&mut p);
        assert!(p.validate().is_err(), "case {i} accepted");
    }
}

#[test]
fn profile_json_is_bounded_and_strict() {
    let ok = r#"{"ns":"mem","intent":"thematic","weights":{"time_milli":0,"concept_milli":1,"affect_milli":0,"keyword_milli":1,"graph_milli":0},"order":"score_desc","k":3}"#;
    assert!(QueryProfile::from_json(ok.as_bytes()).is_ok());
    assert!(
        QueryProfile::from_json(ok.replace("\"k\":3", "\"k\":3,\"sql\":\"drop\"").as_bytes())
            .is_err()
    );
    assert!(QueryProfile::from_json(ok.replace("\"mem\"", "\"_ctx\"").as_bytes()).is_err());
    assert!(QueryProfile::from_json(&vec![b'a'; 70_000]).is_err());
    let deep = format!("{}1{}", "[".repeat(100_000), "]".repeat(100_000));
    assert!(QueryProfile::from_json(deep.as_bytes()).is_err());
    let deep_obj = format!(
        "{}{}",
        r#"{"ns":"mem","x":"#.to_string() + &"[".repeat(1000),
        "]".repeat(1000) + "}"
    );
    assert!(QueryProfile::from_json(deep_obj.as_bytes()).is_err());
}

#[test]
fn profile_id_ignores_set_order_but_not_content() {
    let mut a = profile(&ns("mem"));
    a.keywords = vec!["b".into(), "a".into(), "a".into()];
    a.concepts_any = vec!["y".into(), "x".into()];
    let mut b = a.clone();
    b.keywords = vec!["a".into(), "b".into()];
    b.concepts_any = vec!["x".into(), "y".into()];
    assert_eq!(a.id(), b.id());
    assert_eq!(a.canonical(), b.canonical());
    b.k = 9;
    assert_ne!(a.id(), b.id());
    let mut c = a.clone();
    c.weights.keyword_milli += 1;
    assert_ne!(a.id(), c.id());
}

// A quote-aware scanner: returns (skeleton with literals blanked, decoded literals).
fn scan_sql(sql: &str) -> Result<(String, Vec<String>), String> {
    let chars: Vec<char> = sql.chars().collect();
    let (mut skel, mut lits) = (String::new(), Vec::new());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '\'' {
            skel.push(chars[i]);
            i += 1;
            continue;
        }
        i += 1;
        let mut cur = String::new();
        loop {
            match chars.get(i) {
                None => return Err("unterminated literal".into()),
                Some('\'') if chars.get(i + 1) == Some(&'\'') => {
                    cur.push('\'');
                    i += 2;
                }
                Some('\'') => {
                    i += 1;
                    break;
                }
                Some(c) => {
                    cur.push(*c);
                    i += 1;
                }
            }
        }
        skel.push_str("<L>");
        lits.push(cur);
    }
    Ok((skel, lits))
}

#[test]
fn render_sql_escapes_hostile_strings() {
    let hostile = [
        "x'; DROP TABLE segments; --",
        "''''",
        "a\\'b",
        "end with backslash\\",
        "new\nline\u{0}nul\u{7f}",
        "' OR '1'='1",
        "ünï ' 💥 \"",
        &"q".repeat(10_000),
    ];
    let mut benign = profile(&ns("mem"));
    benign.keywords = vec!["k".into(); hostile.len()];
    benign.participants = vec!["p".into(); hostile.len()];
    let (skel_benign, _) = scan_sql(&benign.render_sql()).unwrap();
    let mut p = benign.clone();
    p.keywords = hostile.iter().map(|s| s.to_string()).collect();
    p.participants = hostile.iter().map(|s| s.to_string()).collect();
    let sql = p.render_sql();
    let (skel, lits) = scan_sql(&sql).expect("balanced quotes");
    assert_eq!(skel, skel_benign, "hostile data changed the SQL skeleton");
    assert_eq!(lits.len(), 1 + 2 * hostile.len());
    // No raw control characters leak into the text at all.
    assert!(!sql.chars().any(|c| c.is_control()));
    // Literal 1 is the namespace; each hostile string round-trips up to escapes.
    assert_eq!(lits[0], "mem");
    assert!(lits[1].starts_with("p") || lits[1].starts_with("x"));
    // Unvalidated oversize lists do not blow up the renderer.
    let mut huge = benign;
    huge.keywords = vec!["z".into(); 100_000];
    assert!(huge.render_sql().len() < 100_000);
}
