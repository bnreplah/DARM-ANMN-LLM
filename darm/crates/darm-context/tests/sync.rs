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
use darm_core::NodeIdentity;
use std::collections::VecDeque;

fn pol(owner: &darm_core::NodeId, require_anchor: bool) -> ContextPolicy {
    let o = owner.to_hex();
    let mk = |readers: &str, rep: &str, anchor: bool| {
        format!(
            r#"{{"owners":["{o}"],"readers":"{readers}","max_blob_bytes":1048576,"max_total_bytes":67108864,"default_ttl_ms":604800000,"max_ttl_ms":604800000,"replicate":{rep},"require_anchor":{anchor},"remote_inference":false}}"#
        )
    };
    let body = format!(
        r#"{{"namespaces":{{"shared":{},"team":{},"local":{}}}}}"#,
        mk("MeshMembers", r#"{"Mesh":{"factor":2}}"#, require_anchor),
        mk("Owners", r#"{"Mesh":{"factor":2}}"#, require_anchor),
        mk("Owners", r#""LocalOnly""#, false),
    );
    ContextPolicy::from_json(body.as_bytes(), *owner).unwrap()
}

struct Peer {
    store: ContextStore,
    sync: CtxSync,
    info: PeerInfo,
    id: NodeIdentity,
}

fn info(i: usize, proven: bool) -> PeerInfo {
    PeerInfo {
        peer: format!("p{i}"),
        node: proven.then(|| node(i as u8 + 1)),
        rtt_ms: None,
        trust: 0.5,
        session: proven,
    }
}

fn net(n: usize, anchor: bool) -> Vec<Peer> {
    (0..n)
        .map(|i| {
            let me = node(i as u8 + 1);
            // Every node's policy lists node(1) as the namespace owner.
            Peer {
                store: mem_store(i as u8 + 1, pol(&node(1), anchor)),
                sync: CtxSync::new(SyncConfig::default(), me),
                info: info(i, true),
                id: ident(i as u8 + 1),
            }
        })
        .collect()
}

fn index_of(peers: &[Peer], name: &str) -> Option<usize> {
    peers.iter().position(|p| p.info.peer == name)
}

/// Run gossip rounds until quiet. Returns rounds used.
fn run(peers: &mut [Peer], view: &dyn AnchorView, rounds: usize, mut now: u64) -> u64 {
    for _ in 0..rounds {
        now += 100;
        let infos: Vec<PeerInfo> = peers.iter().map(|p| p.info.clone()).collect();
        let mut queue: VecDeque<(usize, CtxOut)> = VecDeque::new();
        for (i, p) in peers.iter_mut().enumerate() {
            let others: Vec<PeerInfo> = infos
                .iter()
                .filter(|x| x.peer != p.info.peer)
                .cloned()
                .collect();
            for o in p.sync.tick(&mut p.store, &others, now) {
                queue.push_back((i, o));
            }
        }
        let mut budget = 100_000;
        while let Some((from, out)) = queue.pop_front() {
            budget -= 1;
            assert!(budget > 0, "message storm");
            let Some(to) = index_of(peers, &out.target) else {
                continue;
            };
            let from_info = peers[from].info.clone();
            let p = &mut peers[to];
            for o in p
                .sync
                .handle(&mut p.store, view, &from_info, out.message, now)
            {
                queue.push_back((to, o));
            }
        }
    }
    now
}

fn put(p: &mut Peer, ns_name: &str, data: &[u8]) -> ContextRef {
    let me = p.id.node_id();
    p.store
        .put(&Principal::Operator, &ns(ns_name), data, meta(), me, 1_000)
        .unwrap()
        .0
}

fn big(seed: u8, n: usize) -> Vec<u8> {
    (0..n)
        .map(|i| (i as u8).wrapping_mul(seed).wrapping_add(seed))
        .collect()
}

#[test]
fn five_peers_converge_on_a_blob_set() {
    let mut peers = net(5, false);
    let mut expected = Vec::new();
    for (i, size) in [
        (0usize, 100usize),
        (0, 40_000),
        (3, 70_000),
        (3, 5),
        (4, 16_384),
    ] {
        let data = big(i as u8 + 3, size);
        let r = put(&mut peers[i], "shared", &data);
        expected.push((r, data));
    }
    run(&mut peers, &NoAnchors, 12, 1_000);
    for (i, p) in peers.iter_mut().enumerate() {
        for (r, data) in &expected {
            let got = p
                .store
                .resolve(&Principal::Operator, &ns("shared"), r, 2_000);
            assert_eq!(got.as_ref().map(|g| &g.bytes), Ok(data), "peer {i}");
            let g = got.unwrap();
            if p.id.node_id() == node(1) && r == &expected[0].0 {
                assert_eq!(g.origin, Origin::Local);
            }
        }
        assert_eq!(p.store.stats().blobs, 5, "peer {i}");
        assert_eq!(p.sync.pending_fetches(), 0);
    }
    // Peer-origin data is marked as peer-origin and (anchors not required) unanchored.
    let r = &expected[1].0;
    let g = peers[2]
        .store
        .resolve(&Principal::Operator, &ns("shared"), r, 2_000)
        .unwrap();
    assert!(matches!(g.origin, Origin::Peer(_)));
    assert!(!g.anchored);
    // Replicas agree on the namespace blob set.
    let d0 = peers[0].store.bucket_digests(&ns("shared"));
    assert!(
        peers
            .iter()
            .all(|p| p.store.bucket_digests(&ns("shared")) == d0)
    );
    // LocalOnly namespaces never replicate.
    let mut peers = net(3, false);
    put(&mut peers[0], "local", b"private");
    run(&mut peers, &NoAnchors, 8, 1_000);
    assert_eq!(peers[1].store.stats().blobs, 0);
    assert_eq!(peers[2].store.stats().blobs, 0);
}

/// Produce the Chunk message peer `a` would send for (ns, id, index).
fn chunk_from(a: &mut Peer, b_info: &PeerInfo, id: ContextId, index: u32) -> ChunkMsg {
    let me = info(0, true);
    let _ = me;
    let outs = a.sync.handle(
        &mut a.store,
        &NoAnchors,
        b_info,
        CtxWire::Want {
            ns: ns("shared"),
            id,
            chunks: vec![index],
        },
        5_000,
    );
    match outs.into_iter().next().map(|o| o.message) {
        Some(CtxWire::Chunk(c)) => *c,
        other => panic!("expected chunk, got {other:?}"),
    }
}

#[test]
fn flipped_chunk_wrong_proof_and_unsolicited_chunks_are_rejected() {
    let mut peers = net(2, false);
    let data = big(9, 50_000);
    let r = put(&mut peers[0], "shared", &data);
    let (mut a, rest) = peers.split_first_mut().unwrap();
    let b = &mut rest[0];
    let (a_info, b_info) = (a.info.clone(), b.info.clone());
    // B starts a fetch from A.
    let want = b
        .sync
        .request(&ns("shared"), r.id, &[a_info.clone()], 5_000);
    assert_eq!(want.len(), 1);
    assert_eq!(
        b.sync.fetch_state(&r.id),
        FetchState::Pending { attempts: 1 }
    );
    // Unsolicited chunk (index 2 was never requested): ignored.
    let c2 = chunk_from(&mut a, &b_info, r.id, 2);
    assert!(
        b.sync
            .handle(
                &mut b.store,
                &NoAnchors,
                &a_info,
                CtxWire::Chunk(Box::new(c2.clone())),
                5_001
            )
            .is_empty()
    );
    assert_eq!(b.store.stats().pending_fetch, 0);
    // Flip one byte of the requested chunk 0.
    let mut c0 = chunk_from(&mut a, &b_info, r.id, 0);
    let mut raw = darm_context::util::b64_decode(&c0.data_b64, 30_000).unwrap();
    raw[7] ^= 1;
    c0.data_b64 = darm_context::util::b64_encode(&raw);
    b.sync.handle(
        &mut b.store,
        &NoAnchors,
        &a_info,
        CtxWire::Chunk(Box::new(c0)),
        5_002,
    );
    assert!(matches!(b.sync.fetch_state(&r.id), FetchState::Failed(_)));
    assert!(!b.store.contains(&ns("shared"), &r.id));
    // Wrong proof: take chunk 1's proof for chunk 0's data.
    b.sync
        .request(&ns("shared"), r.id, &[a_info.clone()], 5_100);
    let mut c0 = chunk_from(&mut a, &b_info, r.id, 0);
    let c1 = chunk_from(&mut a, &b_info, r.id, 1);
    c0.proof = c1.proof;
    b.sync.handle(
        &mut b.store,
        &NoAnchors,
        &a_info,
        CtxWire::Chunk(Box::new(c0)),
        5_101,
    );
    assert!(matches!(b.sync.fetch_state(&r.id), FetchState::Failed(_)));
    // Entry swapped to another blob's id: rejected.
    b.sync
        .request(&ns("shared"), r.id, &[a_info.clone()], 5_200);
    let mut c0 = chunk_from(&mut a, &b_info, r.id, 0);
    c0.entry.len += 1;
    b.sync.handle(
        &mut b.store,
        &NoAnchors,
        &a_info,
        CtxWire::Chunk(Box::new(c0)),
        5_201,
    );
    assert!(matches!(b.sync.fetch_state(&r.id), FetchState::Failed(_)));
    // Garbage base64 is rejected, never panics.
    b.sync
        .request(&ns("shared"), r.id, &[a_info.clone()], 5_300);
    let mut c0 = chunk_from(&mut a, &b_info, r.id, 0);
    c0.data_b64 = "!!!!".into();
    b.sync.handle(
        &mut b.store,
        &NoAnchors,
        &a_info,
        CtxWire::Chunk(Box::new(c0)),
        5_301,
    );
    assert!(matches!(b.sync.fetch_state(&r.id), FetchState::Failed(_)));
    // After all that, an honest fetch still completes.
    b.sync
        .request(&ns("shared"), r.id, &[a_info.clone()], 5_400);
    let mut pending = vec![chunk_from(&mut a, &b_info, r.id, 0)];
    let mut guard = 0;
    while let Some(c) = pending.pop() {
        guard += 1;
        assert!(guard < 20);
        for o in b.sync.handle(
            &mut b.store,
            &NoAnchors,
            &a_info,
            CtxWire::Chunk(Box::new(c)),
            5_401,
        ) {
            if let CtxWire::Want { id, chunks, .. } = o.message {
                for i in chunks {
                    pending.push(chunk_from(&mut a, &b_info, id, i));
                }
            }
        }
    }
    assert_eq!(b.sync.fetch_state(&r.id), FetchState::Done);
    assert_eq!(
        b.store
            .resolve(&Principal::Operator, &ns("shared"), &r, 6_000)
            .unwrap()
            .bytes,
        data
    );
}

#[test]
fn require_anchor_needs_finalized_head_and_matching_blob_proof() {
    let mut peers = net(2, true);
    let data = big(5, 20_000);
    let r = put(&mut peers[0], "shared", &data);
    let owner = peers[0].id.node_id(); // node(1) is the namespace owner in every policy
    let head = peers[0]
        .store
        .build_head(&ns("shared"), owner, 1, 2_000)
        .unwrap();
    let signed = SignedHead::sign(&peers[0].id, head).unwrap();
    peers[0].sync.set_own_head(signed.clone()).unwrap();
    // 1) The head exists but no finalized anchor: B rejects the data.
    run(&mut peers, &NoAnchors, 10, 3_000);
    assert!(!peers[1].store.contains(&ns("shared"), &r.id));
    assert!(matches!(
        peers[1].sync.fetch_state(&r.id),
        FetchState::Failed(_)
    ));
    // 2) Anchor finalized: B accepts and marks the blob anchored.
    let mut view = FakeView::default();
    view.anchor(&signed, true);
    let mut peers_b = net(2, true);
    peers_b[0].store = std::mem::replace(&mut peers[0].store, mem_store(1, pol(&node(1), true)));
    peers_b[0].sync.set_own_head(signed.clone()).unwrap();
    run(&mut peers_b, &view, 10, 3_000);
    let got = peers_b[1]
        .store
        .resolve(&Principal::Operator, &ns("shared"), &r, 4_000)
        .unwrap();
    assert_eq!(got.bytes, data);
    assert!(got.anchored);
    // 3) Anchor exists but not finalized.
    let mut peers_c = net(2, true);
    let mut weak = FakeView::default();
    weak.anchor(&signed, false);
    peers_c[0]
        .store
        .put(
            &Principal::Operator,
            &ns("shared"),
            &data,
            meta(),
            owner,
            1_000,
        )
        .unwrap();
    let head_c = peers_c[0]
        .store
        .build_head(&ns("shared"), owner, 1, 2_000)
        .unwrap();
    let signed_c = SignedHead::sign(&peers_c[0].id, head_c).unwrap();
    peers_c[0].sync.set_own_head(signed_c.clone()).unwrap();
    weak.anchor(&signed_c, false);
    run(&mut peers_c, &weak, 10, 3_000);
    assert!(!peers_c[1].store.contains(&ns("shared"), &r.id));
    // 4) A head that does not cover the blob (built before it existed) fails the blob proof.
    let mut peers_d = net(2, true);
    let stale_head = peers_d[0]
        .store
        .build_head(&ns("shared"), owner, 1, 2_000)
        .unwrap();
    let stale = SignedHead::sign(&peers_d[0].id, stale_head).unwrap();
    peers_d[0]
        .store
        .put(
            &Principal::Operator,
            &ns("shared"),
            &data,
            meta(),
            owner,
            1_000,
        )
        .unwrap();
    peers_d[0].sync.set_own_head(stale.clone()).unwrap();
    let mut v = FakeView::default();
    v.anchor(&stale, true);
    run(&mut peers_d, &v, 10, 3_000);
    assert!(!peers_d[1].store.contains(&ns("shared"), &r.id));
}

#[test]
fn anchored_head_signed_by_a_non_owner_is_refused() {
    let mut peers = net(2, true);
    let data = big(6, 3_000);
    let r = put(&mut peers[0], "shared", &data);
    // peer 0 is NOT the policy owner here: rebuild policies so only node(9) owns.
    let policy = pol(&node(9), true);
    peers[1].store = mem_store(2, policy);
    let mine = peers[0].id.node_id();
    let signed = SignedHead::sign(
        &peers[0].id,
        peers[0]
            .store
            .build_head(&ns("shared"), mine, 1, 1)
            .unwrap(),
    )
    .unwrap();
    peers[0].sync.set_own_head(signed.clone()).unwrap();
    let mut view = FakeView::default();
    view.anchor(&signed, true);
    run(&mut peers, &view, 10, 3_000);
    assert!(!peers[1].store.contains(&ns("shared"), &r.id));
}

#[test]
fn over_budget_peer_gets_busy_and_recovers() {
    let cfg = SyncConfig {
        bucket_burst: 5,
        bucket_per_sec: 2,
        ..SyncConfig::default()
    };
    let mut s = mem_store(1, pol(&node(1), false));
    let mut sync = CtxSync::new(cfg, node(1));
    let r = s
        .put(
            &Principal::Operator,
            &ns("shared"),
            b"data",
            meta(),
            node(1),
            1,
        )
        .unwrap()
        .0;
    let stranger = info(7, true);
    let want = || CtxWire::Want {
        ns: ns("shared"),
        id: r.id,
        chunks: vec![0],
    };
    let (mut served, mut busy) = (0, 0);
    for _ in 0..50 {
        for o in sync.handle(&mut s, &NoAnchors, &stranger, want(), 10) {
            match o.message {
                CtxWire::Chunk(_) => served += 1,
                CtxWire::Busy { .. } => busy += 1,
                other => panic!("{other:?}"),
            }
        }
    }
    assert_eq!((served, busy), (5, 45));
    // Tokens refill with time: 2/s => 3 s later 5 more (capped at burst).
    let mut later = 0;
    for _ in 0..20 {
        later += sync
            .handle(&mut s, &NoAnchors, &stranger, want(), 3_010)
            .iter()
            .filter(|o| matches!(o.message, CtxWire::Chunk(_)))
            .count();
    }
    assert_eq!(later, 5);
    // A different peer has its own bucket.
    let other = info(8, true);
    assert!(matches!(
        sync.handle(&mut s, &NoAnchors, &other, want(), 3_010)[0].message,
        CtxWire::Chunk(_)
    ));
}

#[test]
fn want_for_local_only_or_unauthorised_peer_is_denied() {
    let mut s = mem_store(1, pol(&node(1), false));
    let mut sync = CtxSync::new(SyncConfig::default(), node(1));
    let local = s
        .put(
            &Principal::Operator,
            &ns("local"),
            b"private",
            meta(),
            node(1),
            1,
        )
        .unwrap()
        .0;
    let team = s
        .put(
            &Principal::Operator,
            &ns("team"),
            b"owners only",
            meta(),
            node(1),
            1,
        )
        .unwrap()
        .0;
    let shared = s
        .put(
            &Principal::Operator,
            &ns("shared"),
            b"for members",
            meta(),
            node(1),
            1,
        )
        .unwrap()
        .0;
    let want = |n: &str, id| CtxWire::Want {
        ns: ns(n),
        id,
        chunks: vec![0],
    };
    let first = |o: Vec<CtxOut>| o.into_iter().next().unwrap().message;
    let stranger = info(5, true);
    assert_eq!(
        first(sync.handle(&mut s, &NoAnchors, &stranger, want("local", local.id), 1)),
        CtxWire::Deny {
            code: deny_wire_code(DenyCode::Remote)
        }
    );
    assert_eq!(
        first(sync.handle(&mut s, &NoAnchors, &stranger, want("team", team.id), 2)),
        CtxWire::Deny {
            code: deny_wire_code(DenyCode::Principal)
        }
    );
    assert!(matches!(
        first(sync.handle(&mut s, &NoAnchors, &stranger, want("shared", shared.id), 3)),
        CtxWire::Chunk(_)
    ));
    // The owner node may read the Owners-readable mesh namespace.
    let owner = info(0, true);
    assert!(matches!(
        first(sync.handle(&mut s, &NoAnchors, &owner, want("team", team.id), 4)),
        CtxWire::Chunk(_)
    ));
    // An unproven peer is served only MeshMembers namespaces.
    let anon = info(6, false);
    assert!(matches!(
        first(sync.handle(&mut s, &NoAnchors, &anon, want("shared", shared.id), 5)),
        CtxWire::Chunk(_)
    ));
    assert!(matches!(
        first(sync.handle(&mut s, &NoAnchors, &anon, want("team", team.id), 6)),
        CtxWire::Deny { .. }
    ));
    // Knowing the id of something not in that namespace gives NotFound-style deny, no data.
    assert!(matches!(
        first(sync.handle(&mut s, &NoAnchors, &stranger, want("shared", team.id), 7)),
        CtxWire::Deny { .. }
    ));
    // Oversized Want and Have lists are denied.
    let many = CtxWire::Want {
        ns: ns("shared"),
        id: shared.id,
        chunks: (0..9).collect(),
    };
    assert!(matches!(
        first(sync.handle(&mut s, &NoAnchors, &stranger, many, 8)),
        CtxWire::Deny { .. }
    ));
    let ids = vec![shared.id; MAX_HAVE_IDS + 1];
    assert!(matches!(
        first(sync.handle(
            &mut s,
            &NoAnchors,
            &stranger,
            CtxWire::Have {
                ns: ns("shared"),
                ids
            },
            9
        )),
        CtxWire::Deny { .. }
    ));
}

#[test]
fn flood_of_wants_and_haves_keeps_memory_bounded() {
    let mut s = mem_store(1, pol(&node(1), false));
    let mut sync = CtxSync::new(SyncConfig::default(), node(1));
    let shared = s
        .put(
            &Principal::Operator,
            &ns("shared"),
            &vec![3u8; 100_000],
            meta(),
            node(1),
            1,
        )
        .unwrap()
        .0;
    let mut max_out = 0;
    for i in 0..5_000u64 {
        let p = PeerInfo {
            peer: format!("flood-{i}"),
            node: None,
            rtt_ms: None,
            trust: 0.0,
            session: false,
        };
        let outs = sync.handle(
            &mut s,
            &NoAnchors,
            &p,
            CtxWire::Want {
                ns: ns("shared"),
                id: shared.id,
                chunks: vec![0, 1, 2, 3, 4, 5, 6, 7],
            },
            i,
        );
        max_out = max_out.max(outs.len());
    }
    assert!(max_out <= MAX_WANT_CHUNKS);
    assert!(sync.tracked_peers() <= MAX_PEERS);
    // Hostile peer name length is ignored entirely.
    let long = PeerInfo {
        peer: "x".repeat(10_000),
        node: None,
        rtt_ms: None,
        trust: 0.0,
        session: false,
    };
    let outs = sync.handle(
        &mut s,
        &NoAnchors,
        &long,
        CtxWire::Want {
            ns: ns("shared"),
            id: shared.id,
            chunks: vec![0],
        },
        1,
    );
    assert!(outs.iter().all(|o| !matches!(o.message, CtxWire::Chunk(_))));
    // Haves from many peers: pending fetches stay under the configured cap.
    let mut receiver = mem_store(2, pol(&node(1), false));
    let mut rs = CtxSync::new(SyncConfig::default(), node(2));
    for i in 0..300u64 {
        let p = PeerInfo {
            peer: format!("h-{i}"),
            node: Some(node(3)),
            rtt_ms: None,
            trust: 0.0,
            session: true,
        };
        let ids: Vec<ContextId> = (0..MAX_HAVE_IDS as u64)
            .map(|j| {
                ContextId(darm_core::Hash32::digest(
                    "flood",
                    &(i * 1000 + j).to_be_bytes(),
                ))
            })
            .collect();
        rs.handle(
            &mut receiver,
            &NoAnchors,
            &p,
            CtxWire::Have {
                ns: ns("shared"),
                ids,
            },
            10,
        );
        assert!(rs.pending_fetches() <= SyncConfig::default().max_pending_fetch);
    }
    assert_eq!(
        rs.pending_fetches(),
        SyncConfig::default().max_pending_fetch
    );
    // The store's partial-blob table stays within its cap too.
    assert!(receiver.stats().pending_fetch <= MAX_PARTIALS);
}

#[test]
fn silent_peers_time_out_after_bounded_retries() {
    let mut s = mem_store(2, pol(&node(1), false));
    let mut sync = CtxSync::new(SyncConfig::default(), node(2));
    let id = ContextId(darm_core::Hash32::digest("x", b"y"));
    let peers = [info(0, true), info(1, true)];
    assert_eq!(sync.request(&ns("shared"), id, &peers, 0).len(), 1);
    assert_eq!(sync.request(&ns("shared"), id, &peers, 1).len(), 0); // already pending
    let mut t = 0;
    for _ in 0..6 {
        t += 3_500;
        sync.tick(&mut s, &peers, t);
    }
    assert!(matches!(sync.fetch_state(&id), FetchState::Failed(_)));
    assert_eq!(sync.pending_fetches(), 0);
    assert_eq!(
        sync.fetch_state(&ContextId(darm_core::Hash32::ZERO)),
        FetchState::Unknown
    );
    assert!(sync.request(&ns("shared"), id, &[], 0).is_empty());
}

#[test]
fn equivocating_head_gossip_distrusts_the_owner() {
    let mut peers = net(2, true);
    let owner = peers[0].id.node_id();
    let a = SignedHead::sign(
        &peers[0].id,
        peers[0]
            .store
            .build_head(&ns("shared"), owner, 4, 10)
            .unwrap(),
    )
    .unwrap();
    let b = SignedHead::sign(
        &peers[0].id,
        peers[0]
            .store
            .build_head(&ns("shared"), owner, 4, 11)
            .unwrap(),
    )
    .unwrap();
    let from = peers[0].info.clone();
    let p = &mut peers[1];
    p.sync.handle(
        &mut p.store,
        &NoAnchors,
        &from,
        CtxWire::Head { head: Box::new(a) },
        1,
    );
    assert!(!p.sync.is_distrusted(&ns("shared"), &owner));
    p.sync.handle(
        &mut p.store,
        &NoAnchors,
        &from,
        CtxWire::Head { head: Box::new(b) },
        2,
    );
    assert!(p.sync.is_distrusted(&ns("shared"), &owner));
}

#[test]
fn missing_blob_file_reports_missing() {
    let me = node(1);
    let dir = tempfile::tempdir().unwrap();
    let mut s = open_dir(dir.path(), 1, pol(&me, false)).unwrap();
    let r = s
        .put(
            &Principal::Operator,
            &ns("shared"),
            b"will be lost",
            meta(),
            me,
            1,
        )
        .unwrap()
        .0;
    let hex = r.id.0.to_hex();
    std::fs::remove_file(
        dir.path()
            .join("blobs")
            .join(&hex[..2])
            .join(&hex[2..4])
            .join(&hex),
    )
    .unwrap();
    let (out, rep) = expand_text(
        &r.to_string(),
        &mut s,
        &Principal::Operator,
        &ExpandOptions {
            namespaces: vec![ns("shared")],
            budget_chars: 1000,
            max_refs: 4,
            remote_inference: false,
            require_all: true,
        },
        5,
    );
    assert!(out.contains("unavailable: missing"));
    assert_eq!(rep.missing, vec![r.id]);
    assert!(rep.failed);
}
