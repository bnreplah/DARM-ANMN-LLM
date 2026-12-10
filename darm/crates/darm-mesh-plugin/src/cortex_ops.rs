//! `darm_cortex_status`: read-only view of the learned pathway graphs.

use crate::ctx_glue::Fabric;
use crate::ctx_runtime::CtxRuntime;
use mesh_llm_plugin::{ManifestEntry, OperationRouter, json_schema_operation, operation};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Debug, Deserialize, JsonSchema, Default)]
pub struct CortexStatusArgs {}

const DESC: &str =
    "Learned pathway graph status per namespace (epoch, edges, nodes); counters are not persisted";

pub fn manifest_entries() -> Vec<ManifestEntry> {
    vec![operation::<CortexStatusArgs>("darm_cortex_status", DESC).into()]
}

pub fn status(rt: &CtxRuntime) -> Value {
    let rows: Vec<Value> = rt
        .cortexes
        .iter()
        .map(|(ns, c)| {
            json!({
                "namespace": ns.as_str(),
                "epoch": c.current_epoch(),
                "edges": c.edge_count(),
                "nodes": c.node_count(),
                "snapshot_epoch": c.snapshot().map(|s| s.epoch()),
            })
        })
        .collect();
    json!({"enabled": rt.cfg.cortex, "namespaces": rows, "persisted": false})
}

pub fn register(router: &mut OperationRouter, fabric: &Fabric) {
    let f = fabric.clone();
    router.add_json(
        json_schema_operation::<CortexStatusArgs>("darm_cortex_status", DESC),
        move |_args: CortexStatusArgs, _context| {
            let f = f.clone();
            Box::pin(async move { f.with_ctx(|rt| Ok(status(rt))) })
        },
    );
}
