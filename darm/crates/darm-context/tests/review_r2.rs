// Regression tests added by security review R2. Test code: long scenarios are intentional.
#![allow(
    clippy::cognitive_complexity,
    clippy::type_complexity,
    clippy::cloned_ref_to_slice_refs,
    clippy::needless_borrow
)]
mod common;
use common::*;
use darm_context::*;
use darm_core::{Hash32, NodeId};

fn api(names: &[&str]) -> Principal {
    Principal::Api {
        allowed: names.iter().map(|n| ns(n)).collect(),
    }
}

// ---------------------------------------------------------------------------
// Audit log vs an ANCHORED head: last-event edit and tail truncation.
// ---------------------------------------------------------------------------

/// Rewrite `audit.log` from `frames` (each frame is a full event JSON) with
/// VALID frame checksums, i.e. what an attacker with disk access would do.
fn rewrite_audit(dir: &std::path::Path, frames: &[Vec<u8>]) {
    let aud = dir.join("audit.log");
    std::fs::remove_file(&aud).unwrap();
    let mut f = util::open_log_append(&aud).unwrap();
    for frame in frames {
        util::append_frame(&mut f, frame).unwrap();
    }
}

fn owner_policy() -> NamespacePolicy {
    NamespacePolicy::closed_default(node(1))
}

#[test]
fn stored_audit_log_last_event_edit_and_truncation_are_detected_against_anchored_head() {
    let me = node(1);
    let id = ident(1);
    let dir = tempfile::tempdir().unwrap();
    let op = Principal::Operator;
    let (signed, view) = {
        let mut s = open_dir(dir.path(), 1, matrix_policy(&me)).unwrap();
        for i in 0..4u8 {
            s.put(
                &op,
                &ns("shared"),
                &[i + 1; 20],
                meta(),
                me,
                10 + u64::from(i),
            )
            .unwrap();
        }
        let head = s.build_head(&ns("shared"), me, 1, 100).unwrap();
        assert_eq!(head.audit_len, 4);
        let signed = SignedHead::sign(&id, head).unwrap();
        let mut view = FakeView::default();
        view.anchor(&signed, true);
        // Honest store: the anchored head matches its own log.
        verify_head(&signed, &owner_policy(), &view).unwrap();
        s.verify_audit_against_head(&signed.head).unwrap();
        (signed, view)
    };
    let aud = dir.path().join("audit.log");
    let frames = util::read_frames(&aud, 1 << 20, 1000).unwrap();
    assert_eq!(frames.len(), 4);

    // (a) Edit ONLY the last event (valid framing, nothing follows it).
    let mut ev: AuditEvent = serde_json::from_slice(&frames[3]).unwrap();
    ev.at_ms += 1;
    let mut edited = frames.clone();
    edited[3] = serde_json::to_vec(&ev).unwrap();
    rewrite_audit(dir.path(), &edited);
    // The chain cannot see it: the store opens and the head still verifies ...
    let s = open_dir(dir.path(), 1, matrix_policy(&me)).expect("chain is blind to the last event");
    verify_head(&signed, &owner_policy(), &view).unwrap();
    // ... the comparison with the anchored head does.
    assert!(matches!(
        s.verify_audit_against_head(&signed.head),
        Err(ContextError::Verification(_))
    ));
    drop(s);

    // (b) Truncate the tail by N events, for every N.
    for n in 1..=4usize {
        rewrite_audit(dir.path(), &frames[..frames.len() - n]);
        let s = open_dir(dir.path(), 1, matrix_policy(&me))
            .expect("a shorter valid chain opens (that is the weakness)");
        assert_eq!(s.audit_len(), 4 - n as u64);
        assert!(
            matches!(
                s.verify_audit_against_head(&signed.head),
                Err(ContextError::Verification(_))
            ),
            "truncation by {n} accepted"
        );
    }

    // (c) The untouched log passes again, and so does a log that kept growing
    // after the anchor.
    rewrite_audit(dir.path(), &frames);
    let mut s = open_dir(dir.path(), 1, matrix_policy(&me)).unwrap();
    s.verify_audit_against_head(&signed.head).unwrap();
    s.put(&op, &ns("shared"), &[99; 20], meta(), me, 500)
        .unwrap();
    assert!(s.audit_len() > 4);
    s.verify_audit_against_head(&signed.head).unwrap();
}

// ---------------------------------------------------------------------------
// Audit growth: a caller with no rights cannot lock the store out.
// ---------------------------------------------------------------------------

#[test]
fn denied_flood_cannot_fill_the_audit_log() {
    let me = node(1);
    let mut s = mem_store(1, matrix_policy(&me));
    let nobody = api(&[]);
    let r = ContextRef {
        id: ContextId(Hash32::ZERO),
        range: None,
    };
    let mut guard = 0u64;
    while s.dropped_denials() == 0 {
        assert!(s.resolve(&nobody, &ns("shared"), &r, 1).is_err());
        guard += 1;
        assert!(guard < 250_000, "deny budget never engaged");
    }
    // Room is left for real work, and denials are still refused.
    assert!(s.audit_len() < MAX_AUDIT_EVENTS as u64);
    assert!(s.resolve(&nobody, &ns("shared"), &r, 2).is_err());
    s.put(
        &Principal::Operator,
        &ns("shared"),
        b"still works",
        meta(),
        me,
        3,
    )
    .unwrap();
}

// ---------------------------------------------------------------------------
// Failed queries are audited (also when the vector overlay was requested).
// ---------------------------------------------------------------------------

#[test]
fn failed_queries_are_audited() {
    let me = node(1);
    let mut s = mem_store(1, matrix_policy(&me));
    let op = Principal::Operator;
    s.scribe_ingest(&op, &ns("shared"), draft("alpha", 1), me, 1)
        .unwrap();
    let mut p = profile(&ns("shared"));
    p.overlays = vec!["custom".into()];
    let n0 = s.audit_len();
    assert!(matches!(
        s.execute(&op, &p, None, 2),
        Err(ContextError::Unsupported(_))
    ));
    assert_eq!(s.audit_len(), n0 + 1);
    assert!(matches!(&s.audit_tail(1)[0].kind, AuditKind::Deny { op } if op == "query:failed"));

    let mut q = profile(&ns("shared"));
    q.vector = Some(VectorOverlay {
        collection: "shared".into(),
        space: "dense".into(),
        text: "q".into(),
        weight_milli: 100,
        coarse_dim: None,
    });
    assert!(s.execute(&op, &q, None, 3).is_err()); // no embedder installed
    assert!(
        matches!(&s.audit_tail(1)[0].kind, AuditKind::Deny { op } if op == "query:failed:vector")
    );
}

// ---------------------------------------------------------------------------
// Expansion: no existence oracle, budget includes the fence.
// ---------------------------------------------------------------------------

fn opts(names: &[&str], remote: bool, budget: usize) -> ExpandOptions {
    ExpandOptions {
        namespaces: names.iter().map(|n| ns(n)).collect(),
        budget_chars: budget,
        max_refs: 16,
        remote_inference: remote,
        require_all: false,
    }
}

#[test]
fn remote_inference_denial_is_not_an_existence_oracle() {
    let me = node(1);
    let mut s = mem_store(1, matrix_policy(&me));
    let (real, _) = s
        .put(
            &Principal::Operator,
            &ns("local"),
            b"secret text",
            meta(),
            me,
            1,
        )
        .unwrap();
    let ghost = ContextRef {
        id: ContextId(Hash32::digest("t", b"ghost")),
        range: None,
    };
    // A principal with NO access to `local`, turn may go to a remote model.
    let who = api(&["shared"]);
    let o = opts(&["local"], true, 24_000);
    let (a, _) = expand_text(&real.to_string(), &mut s, &who, &o, 5);
    let (b, _) = expand_text(&ghost.to_string(), &mut s, &who, &o, 5);
    let code = |t: &str| t.rsplit_once(": ").map(|(_, c)| c.to_string());
    assert_eq!(code(&a), Some("denied]".to_string()));
    assert_eq!(
        code(&a),
        code(&b),
        "existing and absent ids must look the same"
    );
    assert!(!a.contains("secret text"));
}

#[test]
fn expansion_budget_counts_the_fence() {
    let me = node(1);
    let mut s = mem_store(1, matrix_policy(&me));
    let text = "x".repeat(5000);
    let (r, _) = s
        .put(
            &Principal::Operator,
            &ns("shared"),
            text.as_bytes(),
            meta(),
            me,
            1,
        )
        .unwrap();
    let (out, rep) = expand_text(
        &r.to_string(),
        &mut s,
        &Principal::Operator,
        &opts(&["shared"], false, 300),
        5,
    );
    assert_eq!(rep.resolved, 1);
    let block_chars = out
        .split_once("\n\n")
        .map_or(out.chars().count(), |(_, b)| b.chars().count());
    assert!(block_chars <= 300, "block used {block_chars} of 300");
    // A budget smaller than the fence itself yields a placeholder, not a block.
    let (out, rep) = expand_text(
        &r.to_string(),
        &mut s,
        &Principal::Operator,
        &opts(&["shared"], false, 20),
        6,
    );
    assert_eq!(rep.resolved, 0);
    assert!(out.contains("unavailable: budget"));
}

// ---------------------------------------------------------------------------
// Peer chunk intake: memory bounds.
// ---------------------------------------------------------------------------

fn entry_for(bytes: &[u8], author: NodeId) -> (CatalogEntry, ChunkedBlob) {
    let blob = chunk(bytes, MAX_CHUNKS).unwrap();
    (
        CatalogEntry {
            id: blob.id,
            len: blob.len,
            media: "text/plain".into(),
            name: None,
            created_ms: 1,
            expires_ms: Some(1 + 604_800_000),
            author,
        },
        blob,
    )
}

fn ingest_first(s: &mut ContextStore, name: &str, bytes: &[u8]) -> Result<bool, ContextError> {
    let (entry, blob) = entry_for(bytes, node(2));
    let proof = prove_chunk(&blob, 0).unwrap();
    let data = &bytes[..CHUNK_BYTES.min(bytes.len())];
    s.ingest_chunk(
        &ns(name),
        &IngestChunk {
            entry: &entry,
            index: 0,
            data,
            proof: &proof,
            origin: Origin::Peer(node(2)),
            anchored: false,
        },
        10,
    )
}

#[test]
fn oversize_peer_blob_is_refused_on_the_first_chunk() {
    let me = node(1);
    let mut s = mem_store(1, matrix_policy(&me)); // `shared`: 1 MiB per blob
    let big = vec![7u8; 2 * 1024 * 1024];
    assert!(matches!(
        ingest_first(&mut s, "shared", &big),
        Err(ContextError::LimitExceeded(_))
    ));
    assert_eq!(s.stats().pending_fetch, 0, "nothing may be buffered");
}

#[test]
fn partial_blobs_reserve_their_declared_length() {
    let me = node(1);
    let o = me.to_hex();
    let body = format!(
        r#"{{"namespaces":{{"big":{{"owners":["{o}"],"readers":"MeshMembers","max_blob_bytes":16777216,"max_total_bytes":1073741824,"default_ttl_ms":604800000,"max_ttl_ms":604800000,"replicate":{{"Mesh":{{"factor":2}}}},"require_anchor":false,"remote_inference":false}}}}}}"#
    );
    let policy = ContextPolicy::from_json(body.as_bytes(), me).unwrap();
    let limits = ContextLimits {
        max_blob_bytes: 16 * 1024 * 1024,
        ..ContextLimits::default()
    };
    let mut s = ContextStore::open(None, me, limits, policy, vdb()).unwrap();
    // MAX_PARTIAL_BYTES is 64 MiB: four 16 MiB blobs reserve it all, however
    // little of each has arrived.
    for i in 0..4u8 {
        let mut b = vec![i + 1; 16 * 1024 * 1024];
        b[0] = i;
        assert_eq!(ingest_first(&mut s, "big", &b), Ok(false));
    }
    let mut b = vec![9u8; 16 * 1024 * 1024];
    b[0] = 77;
    assert!(matches!(
        ingest_first(&mut s, "big", &b),
        Err(ContextError::LimitExceeded("partial blobs"))
    ));
}

// ---------------------------------------------------------------------------
// Sync: amplification, credit accounting, origin attribution.
// ---------------------------------------------------------------------------

fn pol_shared(owner: &NodeId) -> ContextPolicy {
    matrix_policy(owner)
}

fn pinfo(i: usize, proven: bool) -> PeerInfo {
    PeerInfo {
        peer: format!("p{i}"),
        node: proven.then(|| node(i as u8 + 1)),
        rtt_ms: None,
        trust: 0.5,
        session: proven,
    }
}

#[test]
fn want_with_repeated_indexes_costs_one_read_and_one_chunk() {
    let me = node(1);
    let mut s = mem_store(1, pol_shared(&me));
    let data: Vec<u8> = (0..CHUNK_BYTES * 3).map(|i| (i % 251) as u8).collect();
    let (r, _) = s
        .put(&Principal::Operator, &ns("shared"), &data, meta(), me, 1)
        .unwrap();
    let got = s
        .read_chunks(&ns("shared"), &r.id, &[0, 0, 2, 0, 2])
        .unwrap();
    assert_eq!(got.len(), 2);
    assert!(s.read_chunks(&ns("shared"), &r.id, &[0, 9]).is_err());
    let mut sync = CtxSync::new(SyncConfig::default(), me);
    let outs = sync.handle(
        &mut s,
        &NoAnchors,
        &pinfo(1, true),
        CtxWire::Want {
            ns: ns("shared"),
            id: r.id,
            chunks: vec![1; MAX_WANT_CHUNKS],
        },
        5,
    );
    assert_eq!(outs.len(), 1, "eight identical indexes, one chunk");
}

#[test]
fn credit_is_returned_when_a_fetch_times_out() {
    let mut s = mem_store(2, pol_shared(&node(1)));
    let cfg = SyncConfig {
        max_inflight_per_peer: 2,
        ..SyncConfig::default()
    };
    let mut sync = CtxSync::new(cfg, node(2));
    let pa = pinfo(0, true);
    let id = |n: u8| ContextId(Hash32::digest("t", &[n]));
    let have = |a: u8, b: u8| CtxWire::Have {
        ns: ns("shared"),
        ids: vec![id(a), id(b)],
    };
    let first = sync.handle(&mut s, &NoAnchors, &pa, have(1, 2), 1_000);
    assert_eq!(first.len(), 2);
    // Window exhausted: nothing more is requested from this peer.
    assert!(
        sync.handle(&mut s, &NoAnchors, &pa, have(3, 4), 1_001)
            .is_empty()
    );
    // The peer never answers; after the bounded retries both fetches fail.
    let mut t = 1_000;
    for _ in 0..6 {
        t += 3_500;
        sync.tick(&mut s, &[pa.clone()], t);
    }
    assert!(matches!(sync.fetch_state(&id(1)), FetchState::Failed(_)));
    // The credit came back: the peer can be used again.
    let again = sync.handle(&mut s, &NoAnchors, &pa, have(3, 4), t + 10);
    assert_eq!(again.len(), 2, "credit leaked after timeout");
}

#[test]
fn unproven_peer_cannot_attribute_a_blob_to_another_author() {
    let mut a = (
        mem_store(1, pol_shared(&node(1))),
        CtxSync::new(SyncConfig::default(), node(1)),
    );
    let mut b = (
        mem_store(2, pol_shared(&node(1))),
        CtxSync::new(SyncConfig::default(), node(2)),
    );
    // The serving store records node(2) as author.
    let (r, _) =
        b.0.put(
            &Principal::Operator,
            &ns("shared"),
            b"hello peer",
            meta(),
            node(2),
            1,
        )
        .unwrap();
    let unproven = pinfo(1, false);
    let wants = a.1.handle(
        &mut a.0,
        &NoAnchors,
        &unproven,
        CtxWire::Have {
            ns: ns("shared"),
            ids: vec![r.id],
        },
        10,
    );
    assert_eq!(wants.len(), 1);
    let chunks = b.1.handle(
        &mut b.0,
        &NoAnchors,
        &pinfo(0, true),
        wants[0].message.clone(),
        11,
    );
    assert_eq!(chunks.len(), 1);
    for o in chunks {
        a.1.handle(&mut a.0, &NoAnchors, &unproven, o.message, 12);
    }
    let got =
        a.0.resolve(&Principal::Operator, &ns("shared"), &r, 13)
            .unwrap();
    // Not attributed to the author the unproven peer claimed.
    assert_eq!(got.origin, Origin::Peer(node(1)));
    assert!(!got.anchored);
}

// ---------------------------------------------------------------------------
// Persistence: one handle per directory, symbolic links refused.
// ---------------------------------------------------------------------------

#[test]
fn second_handle_on_one_store_directory_is_refused() {
    let me = node(1);
    let dir = tempfile::tempdir().unwrap();
    let first = open_dir(dir.path(), 1, matrix_policy(&me)).unwrap();
    assert!(matches!(
        open_dir(dir.path(), 1, matrix_policy(&me)),
        Err(ContextError::Io(_))
    ));
    drop(first);
    open_dir(dir.path(), 1, matrix_policy(&me)).unwrap();
}

#[cfg(unix)]
#[test]
fn symlinked_logs_and_blobs_are_refused() {
    let me = node(1);
    let dir = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let target = elsewhere.path().join("stolen.log");
    std::fs::write(&target, b"").unwrap();
    std::os::unix::fs::symlink(&target, dir.path().join("audit.log")).unwrap();
    assert!(open_dir(dir.path(), 1, matrix_policy(&me)).is_err());

    // A blob replaced by a link is treated as missing, never followed.
    let dir = tempfile::tempdir().unwrap();
    let mut s = open_dir(dir.path(), 1, matrix_policy(&me)).unwrap();
    let (r, _) = s
        .put(
            &Principal::Operator,
            &ns("shared"),
            b"payload",
            meta(),
            me,
            1,
        )
        .unwrap();
    let hex = r.id.0.to_hex();
    let path = dir
        .path()
        .join("blobs")
        .join(&hex[..2])
        .join(&hex[2..4])
        .join(&hex);
    let secret = elsewhere.path().join("secret");
    std::fs::write(&secret, b"payload").unwrap();
    std::fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(&secret, &path).unwrap();
    assert_eq!(
        s.resolve(&Principal::Operator, &ns("shared"), &r, 2),
        Err(ContextError::Missing(r.id))
    );
}

#[test]
fn full_audit_log_fails_closed_before_any_side_effect() {
    let me = node(1);
    let mut s = mem_store(1, matrix_policy(&me));
    let op = Principal::Operator;
    let q = profile(&ns("shared"));
    let mut n = 0u64;
    loop {
        match s.execute(&op, &q, None, 1) {
            Ok(_) => n += 1,
            Err(e) => {
                assert_eq!(e, ContextError::LimitExceeded("audit log full"));
                break;
            }
        }
        assert!(n <= MAX_AUDIT_EVENTS as u64, "log never filled");
    }
    assert_eq!(s.audit_len(), MAX_AUDIT_EVENTS as u64);
    // Every audited operation now refuses up front: nothing is stored.
    let err = s
        .put(&op, &ns("shared"), b"late", meta(), me, 2)
        .unwrap_err();
    assert_eq!(err, ContextError::LimitExceeded("audit log full"));
    assert!(s.list(&op, &ns("shared"), None, 10).unwrap().is_empty());
    assert_eq!(s.stats().blobs, 0);
}
