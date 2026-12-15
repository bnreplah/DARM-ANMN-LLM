#![allow(dead_code)]
//! Shared helpers for the integration tests.

use darm_context::*;
use darm_core::{Hash32, NodeId, NodeIdentity};
use std::collections::BTreeMap;

pub fn ident(seed: u8) -> NodeIdentity {
    NodeIdentity::from_secret_bytes(&[seed; 32])
}

pub fn node(seed: u8) -> NodeId {
    ident(seed).node_id()
}

pub fn ns(name: &str) -> NamespaceName {
    NamespaceName::parse(name).unwrap()
}

pub fn vdb() -> darm_vector::VectorDb {
    darm_vector::VectorDb::open(None, darm_vector::VectorLimits::default()).unwrap()
}

pub fn mem_store(local: u8, policy: ContextPolicy) -> ContextStore {
    ContextStore::open(None, node(local), ContextLimits::default(), policy, vdb()).unwrap()
}

pub fn open_dir(dir: &std::path::Path, local: u8, policy: ContextPolicy) -> Result<ContextStore> {
    ContextStore::open(
        Some(dir.to_path_buf()),
        node(local),
        ContextLimits::default(),
        policy,
        vdb(),
    )
}

pub fn meta() -> BlobMeta {
    BlobMeta {
        media: "text/plain".into(),
        name: None,
        ttl_ms: None,
    }
}

pub fn policy_json(local: &NodeId, body: &str) -> ContextPolicy {
    let _ = local;
    ContextPolicy::from_json(body.as_bytes(), *local).unwrap()
}

/// A policy with `shared` as a Mesh namespace readable by mesh members,
/// `team` as Mesh readable by owners only, `apiread` readable by Api,
/// `local` LocalOnly.
pub fn matrix_policy(owner: &NodeId) -> ContextPolicy {
    let o = owner.to_hex();
    let mk = |readers: &str, rep: &str| {
        format!(
            r#"{{"owners":["{o}"],"readers":"{readers}","max_blob_bytes":1048576,"max_total_bytes":67108864,"default_ttl_ms":604800000,"max_ttl_ms":604800000,"replicate":{rep},"require_anchor":false,"remote_inference":false}}"#
        )
    };
    let body = format!(
        r#"{{"namespaces":{{"shared":{},"team":{},"apiread":{},"local":{}}}}}"#,
        mk("MeshMembers", r#"{"Mesh":{"factor":2}}"#),
        mk("Owners", r#"{"Mesh":{"factor":2}}"#),
        mk("Api", r#""LocalOnly""#),
        mk("Owners", r#""LocalOnly""#),
    );
    ContextPolicy::from_json(body.as_bytes(), *owner).unwrap()
}

pub fn draft(text: &str, at: u64) -> SegmentDraft {
    SegmentDraft {
        text: text.to_string(),
        start_ms: at,
        participants: vec![],
        summary: String::new(),
        concepts: vec![],
        affect: None,
    }
}

pub fn profile(ns: &NamespaceName) -> QueryProfile {
    QueryProfile {
        ns: ns.clone(),
        intent: Intent::Thematic,
        time: None,
        participants: vec![],
        concepts_any: vec![],
        concepts_all: vec![],
        affect: None,
        keywords: vec![],
        expand: None,
        weights: Weights {
            time_milli: 0,
            concept_milli: 500,
            affect_milli: 0,
            keyword_milli: 500,
            graph_milli: 0,
        },
        overlays: vec![],
        vector: None,
        order: Order::ScoreDesc,
        k: 10,
    }
}

pub struct NoAnchors;
impl AnchorView for NoAnchors {
    fn finalized_anchor(&self, _: &NamespaceName, _: &Hash32) -> Option<AnchoredHead> {
        None
    }
    fn latest_epoch(&self, _: &NamespaceName, _: &NodeId) -> Option<u64> {
        None
    }
}

/// A scripted ledger view.
#[derive(Default)]
pub struct FakeView {
    pub anchors: BTreeMap<Hash32, AnchoredHead>,
    pub latest: BTreeMap<(String, NodeId), u64>,
}

impl AnchorView for FakeView {
    fn finalized_anchor(&self, _: &NamespaceName, head_id: &Hash32) -> Option<AnchoredHead> {
        self.anchors.get(head_id).cloned()
    }
    fn latest_epoch(&self, ns: &NamespaceName, owner: &NodeId) -> Option<u64> {
        self.latest.get(&(ns.as_str().to_string(), *owner)).copied()
    }
}

impl FakeView {
    pub fn anchor(&mut self, signed: &SignedHead, finalized: bool) {
        let h = &signed.head;
        self.anchors.insert(
            h.id(),
            AnchoredHead {
                owner: h.owner,
                epoch: h.epoch,
                memory_id: Hash32::digest("test-mem", h.id().as_bytes()),
                finalized,
            },
        );
        let key = (h.ns.as_str().to_string(), h.owner);
        let e = self.latest.entry(key).or_insert(0);
        *e = (*e).max(h.epoch);
    }
}
