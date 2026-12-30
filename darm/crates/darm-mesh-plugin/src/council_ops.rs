//! `darm_council_status` and `darm_council_feedback`.

use crate::SharedNode;
use darm_core::Hash32;
use darm_core::time::now_ms;
use darm_council::evidence::Trial;
use mesh_llm_plugin::{
    ManifestEntry, OperationRouter, PluginError, json_schema_operation, operation,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CalibrateArgs {
    /// `{model, kind, correct, approved?}` objects.
    pub trials: Vec<Value>,
    /// Start these models over instead of adding to their records.
    #[serde(default)]
    pub replace: bool,
}

#[derive(Debug, Deserialize, JsonSchema, Default)]
pub struct CouncilStatusArgs {}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CouncilFeedbackArgs {
    /// Decision id (hex) from the `x-darm-council` response header.
    pub id: String,
    /// Whether the answer helped (true) or not (false).
    pub helped: bool,
}

const CALIBRATE_DESC: &str =
    "Score models on answers of known truth, which weighs their votes as router verifiers";
/// Trials in one call.
const MAX_TRIALS: usize = 4_000;
const FORGET_DESC: &str = "Make the decision router forget every stored answer";
const STATUS_DESC: &str = "Council settings, counters and learned member weights";
const FEEDBACK_DESC: &str =
    "Report once whether a council answer helped; adjusts member weights and escalation";

pub fn manifest_entries() -> Vec<ManifestEntry> {
    vec![
        operation::<CouncilStatusArgs>("darm_council_status", STATUS_DESC).into(),
        operation::<CouncilStatusArgs>("darm_router_forget", FORGET_DESC).into(),
        operation::<CalibrateArgs>("darm_router_calibrate", CALIBRATE_DESC).into(),
        operation::<CouncilFeedbackArgs>("darm_council_feedback", FEEDBACK_DESC).into(),
    ]
}

fn status(node: &SharedNode) -> Value {
    let node = node.lock().expect("darm node lock");
    let settings = &node.config.council;
    let members: Vec<Value> = node
        .council
        .learned
        .members()
        .take(64)
        .map(|(member, record)| {
            json!({
                "member": member,
                "good": record.good,
                "bad": record.bad,
                "weight_milli": record.weight_milli(),
            })
        })
        .collect();
    json!({
        "mode": settings.mode,
        "chamber_size": settings.chamber_size,
        "max_members": settings.max_members,
        "max_calls": settings.max_calls,
        "counters": node.council.counters,
        "awaiting_outcome": node.council.pending(),
        "gate_units": node.council.learned.gate.len(),
        "members": members,
        "fabric": settings.fabric,
        "router": {
            "enabled": settings.router,
            "ttl_hours": settings.router_ttl_ms / 3_600_000,
            "min_verifiers": settings.router_checks.min_verifiers,
            "verifier": if settings.router_checks.upper_only { "upper" } else { "middle" },
            "confidence": settings.router_checks.confidence,
            "skills": node.router.skills,
            "remembered": node.router.len(),
            "approaches": node.router.approaches.len(),
            "counters": node.router.counters,
        },
    })
}

pub fn register(router: &mut OperationRouter, node: &SharedNode) {
    let n = Arc::clone(node);
    router.add_json(
        json_schema_operation::<CalibrateArgs>("darm_router_calibrate", CALIBRATE_DESC),
        move |args: CalibrateArgs, _context| {
            let n = Arc::clone(&n);
            Box::pin(async move {
                if args.trials.len() > MAX_TRIALS {
                    return Err(PluginError::invalid_params("too many trials"));
                }
                let trials = serde_json::from_value::<Vec<Trial>>(Value::Array(args.trials))
                    .map_err(|e| PluginError::invalid_params(e.to_string()))?;
                let mut node = n.lock().expect("darm node lock");
                let taken = node.router.calibrate(&trials, args.replace);
                Ok(json!({"taken": taken}))
            })
        },
    );
    let n = Arc::clone(node);
    router.add_json(
        json_schema_operation::<CouncilStatusArgs>("darm_router_forget", FORGET_DESC),
        move |_args: CouncilStatusArgs, _context| {
            let n = Arc::clone(&n);
            Box::pin(async move {
                let cleared = n.lock().expect("darm node lock").router.clear();
                let forgotten = cleared.map_err(|e| PluginError::internal(e.to_string()))?;
                Ok(json!({"forgotten": forgotten}))
            })
        },
    );
    let n = Arc::clone(node);
    router.add_json(
        json_schema_operation::<CouncilStatusArgs>("darm_council_status", STATUS_DESC),
        move |_args: CouncilStatusArgs, _context| {
            let n = Arc::clone(&n);
            Box::pin(async move { Ok(status(&n)) })
        },
    );
    let n = Arc::clone(node);
    router.add_json(
        json_schema_operation::<CouncilFeedbackArgs>("darm_council_feedback", FEEDBACK_DESC),
        move |args: CouncilFeedbackArgs, _context| {
            let n = Arc::clone(&n);
            Box::pin(async move {
                let id = Hash32::from_hex(&args.id)
                    .map_err(|_| PluginError::invalid_params("id must be 64 hex characters"))?;
                let mut node = n.lock().expect("darm node lock");
                if !args.helped {
                    node.router.disown(id, now_ms());
                }
                let accepted = node.council.report(id, args.helped, now_ms());
                Ok(json!({"accepted": accepted}))
            })
        },
    );
}
