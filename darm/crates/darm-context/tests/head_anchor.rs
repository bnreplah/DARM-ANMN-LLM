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
use darm_core::{Hash32, Signature};

fn filled() -> ContextStore {
    let me = node(1);
    let mut s = mem_store(1, matrix_policy(&me));
    for i in 0..7u8 {
        s.put(
            &Principal::Operator,
            &ns("shared"),
            &[i + 1; 50],
            meta(),
            me,
            10 + u64::from(i),
        )
        .unwrap();
    }
    s.scribe_ingest(
        &Principal::Operator,
        &ns("shared"),
        draft("a row", 5),
        me,
        30,
    )
    .unwrap();
    s
}

#[test]
fn head_sign_verify_and_every_field_is_bound() {
    let s = filled();
    let id = ident(1);
    let head = s.build_head(&ns("shared"), id.node_id(), 1, 100).unwrap();
    assert_eq!(head.blob_count, 8); // 7 puts + the scribe blob
    assert_eq!(head.audit_len, s.audit_len());
    let signed = SignedHead::sign(&id, head.clone()).unwrap();
    signed.verify().unwrap();
    // Wrong signer.
    assert!(SignedHead::sign(&ident(2), head.clone()).is_err());
    // Any field change invalidates the signature.
    let mut variants = Vec::new();
    let mut t = signed.clone();
    t.head.epoch += 1;
    variants.push(t);
    let mut t = signed.clone();
    t.head.blobs_root = Hash32::ZERO;
    variants.push(t);
    let mut t = signed.clone();
    t.head.catalog_root = Hash32::ZERO;
    variants.push(t);
    let mut t = signed.clone();
    t.head.audit_head = Hash32::ZERO;
    variants.push(t);
    let mut t = signed.clone();
    t.head.cortex_root = Hash32::digest("x", b"y");
    variants.push(t);
    let mut t = signed.clone();
    t.head.ns = ns("team");
    variants.push(t);
    let mut t = signed.clone();
    t.head.owner = node(2);
    variants.push(t);
    for (i, v) in variants.iter().enumerate() {
        assert!(v.verify().is_err(), "variant {i}");
    }
    // Signature bytes.
    let mut t = signed.clone();
    let Signature::Ed25519(mut b) = t.signature;
    b[3] ^= 1;
    t.signature = Signature::Ed25519(b);
    assert!(t.verify().is_err());
    // Deterministic head id.
    assert_eq!(
        head.id(),
        s.build_head(&ns("shared"), id.node_id(), 1, 100)
            .unwrap()
            .id()
    );
    assert_ne!(
        head.id(),
        s.build_head(&ns("shared"), id.node_id(), 2, 100)
            .unwrap()
            .id()
    );
}

#[test]
fn blob_proofs_bind_position_and_size_and_detect_tamper() {
    let mut s = filled();
    let me = node(1);
    let head = s.build_head(&ns("shared"), me, 1, 100).unwrap();
    let entries = s
        .list(&Principal::Operator, &ns("shared"), None, 100)
        .unwrap();
    assert_eq!(entries.len(), 8);
    for e in &entries {
        let bp = s.blob_proof(&ns("shared"), &e.id).unwrap();
        assert!(verify_blob_proof(&head, &bp));
        // Replay under another entry / index / count.
        let other = entries.iter().find(|x| x.id != e.id).unwrap();
        let mut forged = bp.clone();
        forged.entry = other.clone();
        assert!(!verify_blob_proof(&head, &forged));
        let mut idx = bp.clone();
        idx.proof.index = (idx.proof.index + 1) % 8;
        assert!(!verify_blob_proof(&head, &idx));
        let mut cnt = bp.clone();
        cnt.proof.leaf_count += 1;
        assert!(!verify_blob_proof(&head, &cnt));
        let mut ent = bp.clone();
        ent.entry.len += 1;
        assert!(!verify_blob_proof(&head, &ent));
        let mut path = bp.clone();
        path.proof.path.push(path.proof.path[0]);
        assert!(!verify_blob_proof(&head, &path));
    }
    let mut lying = head.clone();
    lying.blob_count = 9;
    let bp = s.blob_proof(&ns("shared"), &entries[0].id).unwrap();
    assert!(!verify_blob_proof(&lying, &bp));
    assert!(matches!(
        s.blob_proof(&ns("shared"), &ContextId(Hash32::ZERO)),
        Err(ContextError::NotFound)
    ));
    // Forgetting a blob changes blobs_root and catalog_root consistently.
    s.forget(&Principal::Operator, &ns("shared"), &entries[0].id, 200)
        .unwrap();
    let head2 = s.build_head(&ns("shared"), me, 2, 201).unwrap();
    assert_ne!(head2.blobs_root, head.blobs_root);
    assert_eq!(head2.blob_count, 7);
}

#[test]
fn anchor_record_and_parse_are_strict() {
    let s = filled();
    let id = ident(1);
    let signed = SignedHead::sign(
        &id,
        s.build_head(&ns("shared"), id.node_id(), 5, 100).unwrap(),
    )
    .unwrap();
    let rec = anchor_record(&signed, Some(Hash32::ZERO), 777).unwrap();
    assert_eq!(rec.author, id.node_id());
    assert_eq!(rec.scope, darm_memory::Scope::Mesh);
    assert_eq!(rec.importance_milli, 300);
    assert_eq!(rec.parent, Some(Hash32::ZERO));
    assert_eq!(rec.created_ms, 777);
    assert!(rec.tags.contains(&"ns:_ctx".to_string()));
    assert!(rec.tags.contains(&"ctxn:shared".to_string()));
    assert!(rec.tags.contains(&"ctxe:5".to_string()));
    rec.validate().unwrap();
    let (n, e, h) = parse_anchor(&rec.content).unwrap();
    assert_eq!((n.as_str(), e, h), ("shared", 5, signed.head.id()));
    // Forged heads are never anchored.
    let mut forged = signed.clone();
    forged.head.epoch = 6;
    assert!(anchor_record(&forged, None, 1).is_err());
    // Strictness.
    let good = rec.content.clone();
    for bad in [
        good.replace("epoch=5", "epoch=05"),
        good.replace("epoch=5", "epoch=+5"),
        good.replace("epoch=5", "epoch=5 "),
        format!("{good} extra=1"),
        good.replace(" ns=", "  ns="),
        good.replace("darm-ctx-head/1", "darm-ctx-head/2"),
        good.replace("ns=shared", "ns=_ctx"),
        good.replace("ns=shared", "ns=SHARED"),
        good.to_uppercase(),
        good[..good.len() - 1].to_string(),
        good.replace("epoch=5", "epoch=99999999999999999999999"),
        String::new(),
        "x".repeat(10_000),
    ] {
        assert!(parse_anchor(&bad).is_none(), "{bad:?}");
    }
    let hex = signed.head.id().to_hex();
    assert!(parse_anchor(&good.replace(&hex, &hex.to_uppercase())).is_none());
}

fn owner_policy() -> NamespacePolicy {
    NamespacePolicy::closed_default(node(1))
}

#[test]
fn verify_head_signature_owner_anchor_finalization() {
    let s = filled();
    let id = ident(1);
    let head = |epoch: u64, at: u64| {
        SignedHead::sign(
            &id,
            s.build_head(&ns("shared"), id.node_id(), epoch, at)
                .unwrap(),
        )
        .unwrap()
    };
    let h1 = head(1, 100);
    let mut view = FakeView::default();
    // Unanchored.
    assert_eq!(
        verify_head(&h1, &owner_policy(), &view),
        Err(ContextError::Unanchored)
    );
    view.anchor(&h1, false);
    assert_eq!(
        verify_head(&h1, &owner_policy(), &view),
        Err(ContextError::Unanchored)
    ); // not finalized
    view.anchor(&h1, true);
    let ok = verify_head(&h1, &owner_policy(), &view).unwrap();
    assert!(ok.finalized);
    assert_eq!(ok.owner, id.node_id());
    // Flip signature / owner not in policy / anchor owner mismatch.
    let mut bad = h1.clone();
    bad.head.created_ms += 1;
    assert!(matches!(
        verify_head(&bad, &owner_policy(), &view),
        Err(ContextError::Verification(_))
    ));
    let mut other = NamespacePolicy::closed_default(node(9));
    other.owners = vec![node(9)];
    assert_eq!(
        verify_head(&h1, &other, &view),
        Err(ContextError::Denied(DenyCode::Principal))
    );
    let mut wrong_owner = FakeView::default();
    wrong_owner.anchors.insert(
        h1.head.id(),
        AnchoredHead {
            owner: node(5),
            epoch: 1,
            memory_id: Hash32::ZERO,
            finalized: true,
        },
    );
    assert!(matches!(
        verify_head(&h1, &owner_policy(), &wrong_owner),
        Err(ContextError::Verification(_))
    ));
    let mut wrong_epoch = FakeView::default();
    wrong_epoch.anchors.insert(
        h1.head.id(),
        AnchoredHead {
            owner: id.node_id(),
            epoch: 2,
            memory_id: Hash32::ZERO,
            finalized: true,
        },
    );
    assert!(matches!(
        verify_head(&h1, &owner_policy(), &wrong_epoch),
        Err(ContextError::Verification(_))
    ));
}

#[test]
fn epoch_rollback_and_equivocation() {
    let s = filled();
    let id = ident(1);
    let owner = id.node_id();
    let head = |epoch: u64, at: u64| {
        SignedHead::sign(&id, s.build_head(&ns("shared"), owner, epoch, at).unwrap()).unwrap()
    };
    let (h2, h3) = (head(2, 200), head(3, 300));
    let mut view = FakeView::default();
    view.anchor(&h2, true);
    view.anchor(&h3, true);
    // Rollback: an older, genuinely anchored head presented after epoch 3 is stale.
    assert!(
        matches!(verify_head(&h2, &owner_policy(), &view), Err(ContextError::Verification(m)) if m == "epoch rollback")
    );
    verify_head(&h3, &owner_policy(), &view).unwrap();
    // Equivocation: a second head with the same (owner, ns, epoch) but different content.
    let twin = head(3, 301);
    assert_ne!(twin.head.id(), h3.head.id());
    assert_eq!(
        verify_head(&twin, &owner_policy(), &view),
        Err(ContextError::Equivocation(owner))
    );
    assert_eq!(detect_equivocation(&h3, &twin), Some(owner));
    assert_eq!(detect_equivocation(&h3, &h3), None);
    assert_eq!(detect_equivocation(&h2, &h3), None);
    // A future-epoch head that is not anchored is merely unanchored.
    assert_eq!(
        verify_head(&head(9, 900), &owner_policy(), &view),
        Err(ContextError::Unanchored)
    );
}
