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
use darm_vector::{
    CollectionPath, CollectionSpec, Metric, Quant, RecordBody, SpaceKind, SpaceSpec, VectorValue,
};
use std::collections::BTreeMap;
use std::sync::Arc;

const DIM: u32 = 64;

fn setup() -> (ContextStore, Vec<SegmentId>) {
    let me = node(1);
    let mut s = mem_store(1, ContextPolicy::closed(me));
    let emb = Arc::new(MemoryEmbedder::new(
        Arc::new(darm_memory::HashingEmbedder::new(DIM as usize)),
        "darm-hash/64",
    ));
    s.set_embedder(emb.clone());
    let op = Principal::Operator;
    let texts = [
        "rust ownership and borrowing",
        "hiking in the alps",
        "database index tuning",
        "baking sourdough bread",
    ];
    let mut ids = Vec::new();
    for (i, t) in texts.iter().enumerate() {
        let (id, _) = s
            .scribe_ingest(&op, &ns("mem"), draft(t, 100 + i as u64), me, 1)
            .unwrap();
        ids.push(id);
    }
    let db = s.vectors_mut(&op, &ns("mem")).unwrap();
    let path = CollectionPath::parse("mem").unwrap();
    db.create_collection(
        &path,
        CollectionSpec {
            spaces: vec![SpaceSpec {
                name: "dense".into(),
                embedder: "darm-hash/64".into(),
                kind: SpaceKind::Dense {
                    dim: DIM,
                    metric: Metric::Cosine,
                    levels: vec![DIM],
                    quant: Quant::F32,
                },
            }],
            default_attrs: BTreeMap::new(),
            index: Default::default(),
        },
    )
    .unwrap();
    for (i, t) in texts.iter().enumerate() {
        let mut vectors = BTreeMap::new();
        use darm_vector::TextEmbedder;
        vectors.insert("dense".to_string(), VectorValue::Dense(emb.embed(t)));
        db.upsert(
            &path,
            RecordBody {
                key: format!("seg{i}"),
                payload: Some(ids[i].0),
                attrs: BTreeMap::new(),
                vectors,
            },
        )
        .unwrap();
    }
    (s, ids)
}

#[test]
fn overlay_absent_means_no_vector_code_and_present_is_flagged() {
    let (mut s, ids) = setup();
    let op = Principal::Operator;
    // No overlay: works even without an embedder; result and audit say not assisted.
    let mut p = profile(&ns("mem"));
    p.keywords = vec!["hiking".into()];
    let r = s.execute(&op, &p, None, 10).unwrap();
    assert!(!r.vector_assisted);
    assert!(matches!(
        &s.audit_tail(1)[0].kind,
        AuditKind::Query {
            vector_assisted: false,
            ..
        }
    ));
    // Overlay: flagged in the result and in the audit event; weight is part of the profile id.
    let mut q = profile(&ns("mem"));
    q.weights = Weights::default();
    q.vector = Some(VectorOverlay {
        collection: "mem".into(),
        space: "dense".into(),
        text: "rust ownership".into(),
        weight_milli: 800,
        coarse_dim: None,
    });
    let r = s.execute(&op, &q, None, 11).unwrap();
    assert!(r.vector_assisted);
    assert!(matches!(
        &s.audit_tail(1)[0].kind,
        AuditKind::Query {
            vector_assisted: true,
            ..
        }
    ));
    assert_eq!(r.hits[0].segment, ids[0]);
    assert!(r.hits[0].breakdown.iter().any(|(n, _)| n == "vector"));
    let mut q2 = q.clone();
    q2.vector.as_mut().unwrap().weight_milli = 500;
    assert_ne!(q.id(), q2.id());
    // Repeatable (same index state, same embedder).
    let r2 = s.execute(&op, &q, None, 12).unwrap();
    assert_eq!(r.hits, r2.hits);
    // Quantised: scores are integers within [-800, 800].
    assert!(r.hits.iter().all(|h| (-800..=800).contains(&h.score_milli)));
}

#[test]
fn overlay_without_embedder_or_collection_fails_closed() {
    let me = node(1);
    let mut s = mem_store(1, ContextPolicy::closed(me));
    let op = Principal::Operator;
    s.scribe_ingest(&op, &ns("mem"), draft("x", 1), me, 1)
        .unwrap();
    let mut q = profile(&ns("mem"));
    q.vector = Some(VectorOverlay {
        collection: "mem".into(),
        space: "dense".into(),
        text: "q".into(),
        weight_milli: 100,
        coarse_dim: None,
    });
    assert!(matches!(
        s.execute(&op, &q, None, 2),
        Err(ContextError::Unsupported(_))
    ));
    let emb = Arc::new(MemoryEmbedder::new(
        Arc::new(darm_memory::HashingEmbedder::new(64)),
        "darm-hash/64",
    ));
    s.set_embedder(emb);
    assert!(s.execute(&op, &q, None, 3).is_err()); // no such collection
    // Custom overlays are not built.
    let mut c = profile(&ns("mem"));
    c.overlays = vec!["metacalque".into()];
    assert!(matches!(
        s.execute(&op, &c, None, 4),
        Err(ContextError::Unsupported(_))
    ));
}
