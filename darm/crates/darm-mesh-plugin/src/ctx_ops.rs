//! Context tools: `darm_context_{put,resolve,list,forget,ingest,query,audit,
//! anchor,status}`. They run with the operator's authority (the host's
//! management surface). The logic lives in plain functions over
//! [`CtxRuntime`] so it is testable without a plugin context.

use crate::ctx_glue::{Fabric, bad, ctx_err, parse_ns};
use crate::ctx_runtime::{CtxRuntime, LocalReputation};
use crate::node::DarmNode;
use crate::wire::Outbound;
use base64::Engine as _;
use darm_context::{
    Affect, BlobMeta, ContextId, ContextRef, Op, Principal, QueryProfile, SegmentDraft, SignedHead,
    anchor_record,
};
use darm_core::Hash32;
use darm_cortex::{Cause, EdgeKey, GraphNode, NodeKind, Observation};
use mesh_llm_plugin::{
    ManifestEntry, OperationRouter, PluginError, json_schema_operation, operation,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::str::FromStr;

const MAX_CONTENT_BYTES: usize = 16 * 1024 * 1024;
const DEFAULT_RESOLVE_BYTES: usize = 64 * 1024;
const MAX_AUDIT: usize = 200;
const MAX_OBSERVED_HITS: usize = 4;
const CHUNK_BYTES: u64 = 16 * 1024;
/// Most entries accepted in a list argument before the store validates them.
const MAX_LIST_ARGS: usize = 64;
const MAX_TEXT_FIELD: usize = 64 * 1024;

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PutArgs {
    /// Namespace to store into (required; there is no default).
    pub namespace: String,
    /// UTF-8 text. Exactly one of `content` and `content_b64`.
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub content_b64: Option<String>,
    /// Media type (default text/plain, or application/octet-stream for base64).
    #[serde(default)]
    pub media: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    /// Time to live in seconds (capped by the namespace policy).
    #[serde(default)]
    pub ttl_s: Option<u64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResolveArgs {
    /// A `darm://ctx/<hash>[#range]` reference.
    #[serde(rename = "ref")]
    pub reference: String,
    pub namespace: String,
    #[serde(default)]
    pub max_bytes: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListArgs {
    pub namespace: String,
    /// Continue after this id (hex).
    #[serde(default)]
    pub after: Option<String>,
    /// 1..=200 (default 50).
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgetArgs {
    pub namespace: String,
    #[serde(rename = "ref")]
    pub reference: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IngestArgs {
    pub namespace: String,
    /// The text to archive as a segment.
    pub text: String,
    #[serde(default)]
    pub start_ms: Option<u64>,
    #[serde(default)]
    pub participants: Vec<String>,
    /// Optional; the first line is used when empty.
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub concepts: Vec<String>,
    /// Valence -1000..=1000 and activation 0..=1000.
    #[serde(default)]
    pub valence_milli: Option<i16>,
    #[serde(default)]
    pub activation_milli: Option<i16>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QueryArgs {
    /// A `QueryProfile` (strict JSON, unknown fields rejected).
    pub profile: Value,
}

#[derive(Debug, Deserialize, JsonSchema, Default)]
#[serde(deny_unknown_fields)]
pub struct AuditArgs {
    /// Most recent events, 1..=200 (default 50).
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AnchorArgs {
    pub namespace: String,
}

#[derive(Debug, Deserialize, JsonSchema, Default)]
pub struct CtxStatusArgs {}

const DESC_PUT: &str =
    "Store text or bytes as an immutable context blob and return its darm://ctx reference";
const DESC_RESOLVE: &str = "Resolve a darm://ctx reference to its content (policy-checked)";
const DESC_LIST: &str = "List the blobs of a context namespace";
const DESC_FORGET: &str = "Forget a blob in a namespace on this node";
const DESC_INGEST: &str = "Archive text as a catalogued segment (scribe); works without a model";
const DESC_QUERY: &str = "Run a typed query profile through the deterministic engine; returns hits, profile id and result digest";
const DESC_AUDIT: &str = "Bounded tail of the hash-chained audit log";
const DESC_ANCHOR: &str =
    "Sign the namespace head and anchor it through a signed memory (Mesh namespaces only)";
const DESC_STATUS: &str = "Context store, replication and learning status";

pub fn manifest_entries() -> Vec<ManifestEntry> {
    vec![
        operation::<PutArgs>("darm_context_put", DESC_PUT).into(),
        operation::<ResolveArgs>("darm_context_resolve", DESC_RESOLVE).into(),
        operation::<ListArgs>("darm_context_list", DESC_LIST).into(),
        operation::<ForgetArgs>("darm_context_forget", DESC_FORGET).into(),
        operation::<IngestArgs>("darm_context_ingest", DESC_INGEST).into(),
        operation::<QueryArgs>("darm_context_query", DESC_QUERY).into(),
        operation::<AuditArgs>("darm_context_audit", DESC_AUDIT).into(),
        operation::<AnchorArgs>("darm_context_anchor", DESC_ANCHOR).into(),
        operation::<CtxStatusArgs>("darm_context_status", DESC_STATUS).into(),
    ]
}

fn parse_ref(text: &str) -> Result<ContextRef, PluginError> {
    ContextRef::from_str(text).map_err(|_| bad("malformed darm://ctx reference"))
}

fn operator() -> Principal {
    Principal::Operator
}

/// `darm_context_put`.
///
/// Threat model: every field is hostile. The namespace must parse (never
/// `_ctx`), exactly one content form is accepted, content is 1 byte to 16 MiB
/// (base64 length checked before decoding), and the store enforces the
/// namespace policy, quota and blob cap. Runs with the operator's authority:
/// the three layers for agents are in `orch_ops::FabricTools::invoke`.
pub fn put(
    rt: &mut CtxRuntime,
    node: &DarmNode,
    args: PutArgs,
    now_ms: u64,
) -> Result<Value, PluginError> {
    rt.ensure_audit_ok()?;
    let ns = parse_ns(&args.namespace)?;
    let (bytes, default_media) = match (args.content, args.content_b64) {
        (Some(text), None) => (text.into_bytes(), "text/plain"),
        (None, Some(b64)) => {
            if b64.len() > MAX_CONTENT_BYTES.saturating_mul(4) / 3 + 8 {
                return Err(bad("content_b64 is too large"));
            }
            let raw = base64::engine::general_purpose::STANDARD
                .decode(b64.as_bytes())
                .map_err(|_| bad("content_b64 is not valid base64"))?;
            (raw, "application/octet-stream")
        }
        _ => return Err(bad("give exactly one of content and content_b64")),
    };
    if bytes.is_empty() || bytes.len() > MAX_CONTENT_BYTES {
        return Err(bad("content must be 1 byte to 16 MiB"));
    }
    let meta = BlobMeta {
        media: args.media.unwrap_or_else(|| default_media.to_string()),
        name: args.name,
        ttl_ms: args.ttl_s.map(|s| s.saturating_mul(1000)),
    };
    let (reference, entry) = rt
        .store
        .put(&operator(), &ns, &bytes, meta, node.node_id(), now_ms)
        .map_err(ctx_err)?;
    Ok(json!({
        "ref": reference.to_string(),
        "id": entry.id.to_string(),
        "bytes": entry.len,
        "chunks": entry.len.div_ceil(CHUNK_BYTES),
        "expires_ms": entry.expires_ms,
    }))
}

/// `darm_context_resolve`.
pub fn resolve(rt: &mut CtxRuntime, args: ResolveArgs, now_ms: u64) -> Result<Value, PluginError> {
    rt.ensure_audit_ok()?;
    let ns = parse_ns(&args.namespace)?;
    let reference = parse_ref(&args.reference)?;
    let cap = args
        .max_bytes
        .unwrap_or(DEFAULT_RESOLVE_BYTES)
        .clamp(1, rt.store.limits().max_range_bytes);
    match rt.store.resolve(&operator(), &ns, &reference, now_ms) {
        Ok(resolved) => {
            let truncated = resolved.truncated || resolved.bytes.len() > cap;
            let bytes: Vec<u8> = resolved.bytes.into_iter().take(cap).collect();
            let origin = match resolved.origin {
                darm_context::Origin::Local => "local",
                darm_context::Origin::Peer(_) => "peer",
            };
            let mut out = json!({
                "bytes": bytes.len(),
                "truncated": truncated,
                "anchored": resolved.anchored,
                "origin": origin,
                "media": resolved.media,
            });
            match String::from_utf8(bytes) {
                Ok(text) => out["content"] = Value::String(text),
                Err(error) => {
                    out["content_b64"] = Value::String(
                        base64::engine::general_purpose::STANDARD.encode(error.into_bytes()),
                    );
                }
            }
            Ok(out)
        }
        Err(darm_context::ContextError::Missing(id)) => {
            let fetching = matches!(
                rt.sync.fetch_state(&id),
                darm_context::FetchState::Pending { .. }
            );
            Ok(json!({"status": "missing", "fetching": fetching}))
        }
        Err(other) => Err(ctx_err(other)),
    }
}

/// `darm_context_list`.
pub fn list(rt: &mut CtxRuntime, args: ListArgs) -> Result<Value, PluginError> {
    let ns = parse_ns(&args.namespace)?;
    let limit = args.limit.unwrap_or(50).clamp(1, 200);
    let after = match args.after {
        Some(hex) => Some(ContextId(
            Hash32::from_hex(&hex).map_err(|_| bad("after must be 64 hex characters"))?,
        )),
        None => None,
    };
    let entries = rt
        .store
        .list(&operator(), &ns, after, limit)
        .map_err(ctx_err)?;
    let next = (entries.len() == limit)
        .then(|| entries.last().map(|e| e.id.to_string()))
        .flatten();
    let rows: Vec<Value> = entries
        .iter()
        .map(|e| {
            json!({
                "ref": ContextRef { id: e.id, range: None }.to_string(),
                "bytes": e.len,
                "media": e.media,
                "name": e.name,
                "created_ms": e.created_ms,
                "expires_ms": e.expires_ms,
            })
        })
        .collect();
    Ok(json!({"entries": rows, "next": next}))
}

/// `darm_context_forget`.
pub fn forget(rt: &mut CtxRuntime, args: ForgetArgs, now_ms: u64) -> Result<Value, PluginError> {
    rt.ensure_audit_ok()?;
    let ns = parse_ns(&args.namespace)?;
    let reference = parse_ref(&args.reference)?;
    let removed = rt
        .store
        .forget(&operator(), &ns, &reference.id, now_ms)
        .map_err(ctx_err)?;
    Ok(json!({"removed": removed}))
}

/// `darm_context_ingest`: the scribe, no model needed.
pub fn ingest(
    rt: &mut CtxRuntime,
    node: &DarmNode,
    args: IngestArgs,
    now_ms: u64,
) -> Result<Value, PluginError> {
    rt.ensure_audit_ok()?;
    let ns = parse_ns(&args.namespace)?;
    // Bound the work before the store validates in depth (the store enforces
    // the exact per-field limits; these only stop oversized requests early).
    if args.text.len() > MAX_CONTENT_BYTES
        || args.participants.len() > MAX_LIST_ARGS
        || args.concepts.len() > MAX_LIST_ARGS
        || args
            .summary
            .as_deref()
            .is_some_and(|s| s.len() > MAX_TEXT_FIELD)
    {
        return Err(bad("ingest arguments are too large"));
    }
    let affect = match (args.valence_milli, args.activation_milli) {
        (Some(valence_milli), Some(activation_milli)) => Some(Affect {
            valence_milli,
            activation_milli,
        }),
        (None, None) => None,
        _ => {
            return Err(bad(
                "give both valence_milli and activation_milli, or neither",
            ));
        }
    };
    let draft = SegmentDraft {
        text: args.text,
        start_ms: args.start_ms.unwrap_or(now_ms),
        participants: args.participants,
        summary: args.summary.unwrap_or_default(),
        concepts: args.concepts,
        affect,
    };
    let (segment, source) = rt
        .store
        .scribe_ingest(&operator(), &ns, draft, node.node_id(), now_ms)
        .map_err(ctx_err)?;
    Ok(json!({"segment": segment.0.to_hex(), "ref": source.to_string()}))
}

/// Reinforce pathways between the top hits (co-retrieval). Best effort:
/// a rate limit or a full table is not an error for the query.
fn observe_hits(
    rt: &mut CtxRuntime,
    ns: &darm_context::NamespaceName,
    segments: &[darm_context::SegmentId],
) {
    let local = rt.local;
    let Some(cortex) = rt.cortex_for(ns) else {
        return;
    };
    let reputation = LocalReputation(local);
    let top: Vec<GraphNode> = segments
        .iter()
        .take(MAX_OBSERVED_HITS)
        .map(|s| GraphNode {
            kind: NodeKind::Segment,
            id: s.0,
        })
        .collect();
    for (i, a) in top.iter().enumerate() {
        for b in top.iter().skip(i + 1) {
            if let Ok(edge) = EdgeKey::new(*a, *b) {
                let _ = cortex.observe(
                    &Observation {
                        edge,
                        cause: Cause::CoRetrieved,
                        author: local,
                    },
                    &reputation,
                );
            }
        }
    }
}

/// Run a validated profile as `who`; shared with the orchestrator executor.
pub fn run_query(
    rt: &mut CtxRuntime,
    who: &Principal,
    profile: &QueryProfile,
    now_ms: u64,
) -> Result<darm_context::QueryResult, PluginError> {
    let snapshot = rt
        .cortex_for(&profile.ns)
        .and_then(darm_cortex::Cortex::snapshot);
    let source = snapshot
        .as_deref()
        .map(|s| s as &dyn darm_context::PathwaySource);
    let result = rt
        .store
        .execute(who, profile, source, now_ms)
        .map_err(ctx_err)?;
    let segments: Vec<_> = result.hits.iter().map(|h| h.segment).collect();
    observe_hits(rt, &profile.ns, &segments);
    Ok(result)
}

/// `darm_context_query`.
pub fn query(rt: &mut CtxRuntime, args: QueryArgs, now_ms: u64) -> Result<Value, PluginError> {
    rt.ensure_audit_ok()?;
    let bytes = serde_json::to_vec(&args.profile).map_err(|_| bad("profile is not JSON"))?;
    let profile =
        QueryProfile::from_json(&bytes).map_err(|_| bad("profile is not a valid query profile"))?;
    let result = run_query(rt, &operator(), &profile, now_ms)?;
    let hits: Vec<Value> = result
        .hits
        .iter()
        .map(|h| {
            json!({
                "segment": h.segment.0.to_hex(),
                "ref": h.source.to_string(),
                "score_milli": h.score_milli,
                "summary": h.summary,
                "breakdown": h.breakdown,
            })
        })
        .collect();
    Ok(json!({
        "hits": hits,
        "profile_id": result.profile_id.to_hex(),
        "result_digest": result.digest().to_hex(),
        "epoch": result.epoch,
        "state_root": result.state_root.to_hex(),
        "vector_assisted": result.vector_assisted,
    }))
}

/// `darm_context_audit`.
///
/// SECURITY: the audit log spans every namespace, so this tool takes no
/// namespace and is operator-only. It is deliberately NOT in the orchestrator
/// tool registry (`FabricTools`), so an agent can never read it.
pub fn audit(rt: &CtxRuntime, args: AuditArgs) -> Result<Value, PluginError> {
    let limit = args.limit.unwrap_or(50).clamp(1, MAX_AUDIT);
    let events = rt.store.audit_tail(limit);
    Ok(json!({
        "head": rt.store.audit_head().to_hex(),
        "length": rt.store.audit_len(),
        "events": events,
    }))
}

/// The outcome of one anchoring.
#[derive(Debug)]
pub struct Anchored {
    pub epoch: u64,
    pub head: Hash32,
    pub memory_id: Hash32,
    pub outbound: Vec<Outbound>,
}

/// Sign the head of `ns` and anchor it through the existing signed-memory
/// path (`DarmNode::remember` into namespace `_ctx`, `Scope::Mesh`). Only
/// for namespaces this node owns and replicates on the mesh; rate limited;
/// the epoch is persisted before signing.
pub fn anchor_namespace(
    node: &mut DarmNode,
    rt: &mut CtxRuntime,
    ns: &darm_context::NamespaceName,
    now_ms: u64,
) -> Result<Anchored, PluginError> {
    rt.ensure_audit_ok()?;
    rt.store
        .policy()
        .check(&operator(), ns, Op::Anchor, 0)
        .map_err(ctx_err)?;
    rt.anchors.allow(ns, now_ms).map_err(bad)?;
    let epoch = rt
        .epochs
        .next(ns)
        .map_err(|_| PluginError::internal("cannot persist the head epoch"))?;
    let mut head = rt
        .store
        .build_head(ns, node.node_id(), epoch, now_ms)
        .map_err(ctx_err)?;
    if let Some(checkpoint) = rt
        .cortex_for(ns)
        .and_then(|c| c.checkpoint(Hash32::ZERO, Hash32::ZERO))
    {
        head.cortex_root = checkpoint.root();
        head.cortex_epoch = checkpoint.epoch;
    }
    let signed = SignedHead::sign(node.identity(), head).map_err(ctx_err)?;
    rt.anchored
        .record(&signed.head)
        .map_err(|_| PluginError::internal("cannot persist the anchored head"))?;
    let parent = rt.last_anchor.get(ns).copied();
    let record = anchor_record(&signed, parent, now_ms).map_err(ctx_err)?;
    let (memory, outbound) = node
        .remember(record, "_ctx", now_ms)
        .map_err(|_| PluginError::internal("cannot write the anchor memory"))?;
    rt.last_anchor.insert(ns.clone(), memory.id());
    rt.last_anchor_ms.insert(ns.clone(), now_ms);
    let head_id = signed.head.id();
    rt.sync.set_own_head(signed).map_err(ctx_err)?;
    Ok(Anchored {
        epoch,
        head: head_id,
        memory_id: memory.id(),
        outbound,
    })
}

/// `darm_context_status`.
pub fn status(rt: &CtxRuntime, _node: &DarmNode) -> Value {
    let stats = rt.store.stats();
    json!({
        "enabled": rt.cfg.ctx,
        "blobs": stats.blobs,
        "bytes": stats.bytes,
        "namespaces": stats.namespaces,
        "collections": stats.collections,
        "pending_fetch": stats.pending_fetch,
        "sync": rt.sync_enabled(),
        "peers": rt.peers.len(),
        "audit_length": rt.store.audit_len(),
        "audit_cap": crate::ctx_runtime::AUDIT_CAP,
        "audit_near_cap": rt.audit_fill().1,
        "audit_full": rt.audit_fill().2,
        "audit_fault": rt.audit_fault,
        "audit_head": rt.store.audit_head().to_hex(),
        "cortex_namespaces": rt.cortexes.len(),
        "api_namespaces": rt.api_allowed.iter().map(|n| n.as_str()).collect::<Vec<_>>(),
    })
}

pub fn register(router: &mut OperationRouter, fabric: &Fabric) {
    use darm_core::time::now_ms;
    macro_rules! tool {
        ($name:literal, $desc:expr, $args:ty, |$f:ident, $a:ident| $body:expr) => {{
            let $f = fabric.clone();
            router.add_json(
                json_schema_operation::<$args>($name, $desc),
                move |$a: $args, _context| {
                    let $f = $f.clone();
                    Box::pin(async move { $body })
                },
            );
        }};
    }
    tool!("darm_context_put", DESC_PUT, PutArgs, |f, a| f
        .with_both(|n, rt| put(rt, n, a, now_ms())));
    tool!("darm_context_resolve", DESC_RESOLVE, ResolveArgs, |f, a| f
        .with_ctx(|rt| resolve(rt, a, now_ms())));
    tool!("darm_context_list", DESC_LIST, ListArgs, |f, a| f
        .with_ctx(|rt| list(rt, a)));
    tool!("darm_context_forget", DESC_FORGET, ForgetArgs, |f, a| f
        .with_ctx(|rt| forget(rt, a, now_ms())));
    tool!("darm_context_ingest", DESC_INGEST, IngestArgs, |f, a| f
        .with_both(|n, rt| ingest(rt, n, a, now_ms())));
    tool!("darm_context_query", DESC_QUERY, QueryArgs, |f, a| f
        .with_ctx(|rt| query(rt, a, now_ms())));
    tool!("darm_context_audit", DESC_AUDIT, AuditArgs, |f, a| f
        .with_ctx(|rt| audit(rt, a)));
    tool!(
        "darm_context_status",
        DESC_STATUS,
        CtxStatusArgs,
        |f, _a| f.with_both(|n, rt| Ok(status(rt, n)))
    );
    let f = fabric.clone();
    router.add_json(
        json_schema_operation::<AnchorArgs>("darm_context_anchor", DESC_ANCHOR),
        move |args: AnchorArgs, context| {
            let f = f.clone();
            Box::pin(async move {
                let ns = parse_ns(&args.namespace)?;
                let anchored = f.with_both(|n, rt| anchor_namespace(n, rt, &ns, now_ms()))?;
                let queued = !anchored.outbound.is_empty();
                crate::send_outbound(context, &f.node, anchored.outbound)
                    .await
                    .map_err(|_| PluginError::internal("anchor gossip failed"))?;
                Ok(json!({
                    "epoch": anchored.epoch,
                    "head": anchored.head.to_hex(),
                    "memory_id": anchored.memory_id.to_hex(),
                    "queued": queued,
                }))
            })
        },
    );
}
