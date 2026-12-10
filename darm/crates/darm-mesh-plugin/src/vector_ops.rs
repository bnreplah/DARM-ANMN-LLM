//! Vector tools: `darm_vector_{create,upsert,search,remove,commit,status}`.
//! A collection's first path segment is its context namespace, so the
//! namespace policy governs it (write needs `Write`, search needs `Read`).

use crate::ctx_glue::{Fabric, bad, ctx_err, parse_ns};
use crate::ctx_ops::anchor_namespace;
use crate::ctx_runtime::CtxRuntime;
use darm_context::{NamespaceName, Op, Principal};
use darm_vector::{
    CollectionPath, CollectionSpec, RecordBody, VectorError, VectorValue, overlay_search,
};
use mesh_llm_plugin::{
    ManifestEntry, OperationRouter, PluginError, json_schema_operation, operation,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::str::FromStr;

const MAX_JSON_BYTES: usize = 256 * 1024;
/// Most spaces embedded from text in one upsert.
const MAX_TEXT_SPACES: usize = 16;

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateArgs {
    /// `namespace/sub/collection`; the first segment is the context namespace.
    pub collection: String,
    /// A `CollectionSpec` (spaces, default_attrs, index); strict JSON.
    #[serde(default)]
    pub spec: Option<Value>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpsertArgs {
    pub collection: String,
    pub key: String,
    /// A `darm://ctx/..` reference to the text this record describes.
    #[serde(default)]
    pub payload_ref: Option<String>,
    #[serde(default)]
    pub attrs: std::collections::BTreeMap<String, String>,
    /// space name to vector value (dense `[..]` etc.), strict JSON.
    #[serde(default)]
    pub vectors: Option<Value>,
    /// space name to text, embedded by the node embedder (dense spaces).
    #[serde(default)]
    pub text: std::collections::BTreeMap<String, String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchArgs {
    pub collection: String,
    pub text: String,
    pub space: String,
    #[serde(default)]
    pub k: Option<usize>,
    #[serde(default)]
    pub coarse_dim: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoveArgs {
    pub collection: String,
    pub key: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommitArgs {
    pub collection: String,
    /// Also anchor the namespace head (Mesh namespaces only).
    #[serde(default)]
    pub anchor: bool,
}

#[derive(Debug, Deserialize, JsonSchema, Default)]
pub struct VectorStatusArgs {}

const D_CREATE: &str = "Create a vector collection (spaces are dense, sparse or multi-vector)";
const D_UPSERT: &str = "Insert or replace a record; text is embedded by the node embedder";
const D_SEARCH: &str = "Embed text and search one dense space of a collection";
const D_REMOVE: &str = "Remove a record by key";
const D_COMMIT: &str = "Merkle commitment of a collection; optionally anchor it";
const D_STATUS: &str = "Vector database counts";

pub fn manifest_entries() -> Vec<ManifestEntry> {
    vec![
        operation::<CreateArgs>("darm_vector_create", D_CREATE).into(),
        operation::<UpsertArgs>("darm_vector_upsert", D_UPSERT).into(),
        operation::<SearchArgs>("darm_vector_search", D_SEARCH).into(),
        operation::<RemoveArgs>("darm_vector_remove", D_REMOVE).into(),
        operation::<CommitArgs>("darm_vector_commit", D_COMMIT).into(),
        operation::<VectorStatusArgs>("darm_vector_status", D_STATUS).into(),
    ]
}

fn vec_err(error: VectorError) -> PluginError {
    match error {
        VectorError::Unimplemented(_) => PluginError::internal("vector database error"),
        other => bad(other.to_string()),
    }
}

fn path_and_ns(collection: &str) -> Result<(CollectionPath, NamespaceName), PluginError> {
    let path = CollectionPath::parse(collection).map_err(vec_err)?;
    let ns = parse_ns(path.segments().next().unwrap_or_default())?;
    Ok((path, ns))
}

/// SECURITY: the store hands out one handle to every namespace's collections
/// once a single namespace is authorised. Every vector tool therefore passes
/// its path through here: the collection must live under exactly the
/// namespace that was authorised, or the call is refused.
pub(crate) fn scoped(path: &CollectionPath, ns: &NamespaceName) -> Result<(), PluginError> {
    if path.segments().next() == Some(ns.as_str()) {
        Ok(())
    } else {
        Err(bad("collection is outside the authorised namespace"))
    }
}

fn to_bytes(value: &Value) -> Result<Vec<u8>, PluginError> {
    let bytes = serde_json::to_vec(value).map_err(|_| bad("not JSON"))?;
    if bytes.len() > MAX_JSON_BYTES
        || !darm_orchestrator::jsonguard::is_bounded(&bytes, MAX_JSON_BYTES)
    {
        return Err(bad("JSON is too large or too deep"));
    }
    Ok(bytes)
}

pub fn create(rt: &mut CtxRuntime, args: CreateArgs) -> Result<Value, PluginError> {
    let (path, ns) = path_and_ns(&args.collection)?;
    let spec: CollectionSpec = match args.spec {
        Some(v) => serde_json::from_slice(&to_bytes(&v)?)
            .map_err(|_| bad("spec is not a valid collection spec"))?,
        None => CollectionSpec::default(),
    };
    rt.ensure_audit_ok()?;
    scoped(&path, &ns)?;
    let db = rt
        .store
        .vectors_mut(&Principal::Operator, &ns)
        .map_err(ctx_err)?;
    db.create_collection(&path, spec).map_err(vec_err)?;
    let effective = db.effective_spec(&path).map_err(vec_err)?;
    Ok(json!({"collection": path.as_str(), "spaces": effective.spaces.keys().collect::<Vec<_>>()}))
}

pub fn upsert(rt: &mut CtxRuntime, args: UpsertArgs) -> Result<Value, PluginError> {
    let (path, ns) = path_and_ns(&args.collection)?;
    if args.text.len() > MAX_TEXT_SPACES {
        return Err(bad("too many text spaces"));
    }
    let mut vectors = match &args.vectors {
        Some(Value::Object(map)) => map.clone(),
        Some(_) => return Err(bad("vectors must be an object")),
        None => serde_json::Map::new(),
    };
    let embedder = std::sync::Arc::clone(&rt.embedder);
    for (space, text) in &args.text {
        let dim = embedder.dimensions();
        let vector = darm_vector::embed_checked(embedder.as_ref(), text, dim).map_err(vec_err)?;
        vectors.insert(
            space.clone(),
            serde_json::to_value(VectorValue::Dense(vector)).map_err(|_| bad("vector"))?,
        );
    }
    let payload = match &args.payload_ref {
        Some(r) => Some(
            darm_context::ContextRef::from_str(r)
                .map_err(|_| bad("malformed darm://ctx reference"))?
                .id
                .0
                .to_hex(),
        ),
        None => None,
    };
    let body_json =
        json!({"key": args.key, "payload": payload, "attrs": args.attrs, "vectors": vectors});
    let body = RecordBody::from_json(&to_bytes(&body_json)?).map_err(vec_err)?;
    rt.ensure_audit_ok()?;
    scoped(&path, &ns)?;
    let db = rt
        .store
        .vectors_mut(&Principal::Operator, &ns)
        .map_err(ctx_err)?;
    let outcome = db.upsert(&path, body).map_err(vec_err)?;
    Ok(json!({"id": outcome.id.0.to_hex(), "replaced": outcome.replaced.map(|r| r.0.to_hex())}))
}

pub fn search(rt: &CtxRuntime, args: SearchArgs) -> Result<Value, PluginError> {
    let (path, ns) = path_and_ns(&args.collection)?;
    rt.store
        .policy()
        .check(&Principal::Operator, &ns, Op::Read, 0)
        .map_err(ctx_err)?;
    scoped(&path, &ns)?;
    let k = args.k.unwrap_or(5).clamp(1, 20);
    let (hits, audit) = overlay_search(
        rt.store.vectors(),
        &path,
        &args.space,
        rt.embedder.as_ref(),
        &args.text,
        args.coarse_dim,
        k,
    )
    .map_err(vec_err)?;
    let rows: Vec<Value> = hits
        .iter()
        .map(|h| {
            json!({
                "collection": h.collection.as_str(),
                "key": h.key,
                "id": h.id.0.to_hex(),
                "score_milli": h.score_milli,
                "payload_ref": h.payload.map(|p| darm_context::ContextRef { id: darm_context::ContextId(p), range: None }.to_string()),
            })
        })
        .collect();
    Ok(json!({"hits": rows, "embedder": audit.embedder, "tree_root": audit.tree_root.to_hex()}))
}

pub fn remove(rt: &mut CtxRuntime, args: RemoveArgs) -> Result<Value, PluginError> {
    let (path, ns) = path_and_ns(&args.collection)?;
    rt.ensure_audit_ok()?;
    scoped(&path, &ns)?;
    let db = rt
        .store
        .vectors_mut(&Principal::Operator, &ns)
        .map_err(ctx_err)?;
    let removed = db.remove(&path, &args.key).map_err(vec_err)?;
    Ok(json!({"removed": removed.is_some()}))
}

pub fn commit(rt: &CtxRuntime, args: &CommitArgs) -> Result<(Value, NamespaceName), PluginError> {
    let (path, ns) = path_and_ns(&args.collection)?;
    rt.store
        .policy()
        .check(&Principal::Operator, &ns, Op::Read, 0)
        .map_err(ctx_err)?;
    scoped(&path, &ns)?;
    let c = rt.store.vectors().commitment(&path).map_err(vec_err)?;
    Ok((
        json!({
            "collection": c.path.as_str(),
            "records": c.record_count,
            "records_root": c.records_root.to_hex(),
            "tree_root": c.tree_root.to_hex(),
            "spec_hash": c.spec_hash.to_hex(),
        }),
        ns,
    ))
}

pub fn status(rt: &CtxRuntime) -> Value {
    let s = rt.store.vectors().stats();
    json!({"collections": s.collections, "records": s.records, "bytes": s.bytes, "indexed_collections": s.indexed_collections})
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
    tool!("darm_vector_create", D_CREATE, CreateArgs, |f, a| f
        .with_ctx(|rt| create(rt, a)));
    tool!("darm_vector_upsert", D_UPSERT, UpsertArgs, |f, a| f
        .with_ctx(|rt| upsert(rt, a)));
    tool!("darm_vector_search", D_SEARCH, SearchArgs, |f, a| f
        .with_ctx(|rt| search(rt, a)));
    tool!("darm_vector_remove", D_REMOVE, RemoveArgs, |f, a| f
        .with_ctx(|rt| remove(rt, a)));
    tool!("darm_vector_status", D_STATUS, VectorStatusArgs, |f, _a| f
        .with_ctx(|rt| Ok(status(rt))));
    tool!("darm_vector_commit", D_COMMIT, CommitArgs, |f, a| {
        f.with_both(|node, rt| {
            let (mut out, ns) = commit(rt, &a)?;
            if a.anchor {
                let anchored = anchor_namespace(node, rt, &ns, now_ms())?;
                out["anchored"] = json!({"epoch": anchored.epoch, "head": anchored.head.to_hex(), "memory_id": anchored.memory_id.to_hex()});
            }
            Ok(out)
        })
    });
}
