//! End-to-end tests of the fabric glue against the REAL darm-context,
//! darm-vector, darm-cortex and darm-orchestrator crates, through the same
//! functions the plugin tools call (a `PluginContext` cannot be built
//! outside the host, so the async tool wrappers are not invoked directly).

use crate::chat::{CtxOptions, handle_with, peek_ctx_options, take_options};
use crate::config::{DarmConfig, FabricConfig};
use crate::ctx_glue::Fabric;
use crate::ctx_ops::{self, AuditArgs, IngestArgs, ListArgs, PutArgs, QueryArgs, ResolveArgs};
use crate::ctx_runtime::{CtxRuntime, SharedCtx};
use crate::node::DarmNode;
use crate::orch_ops;
use darm_context::{NamespacePolicy, Readers, Replication};
use darm_core::NodeIdentity;
use mesh_llm_plugin::{
    HostInferenceRequest, HostInferenceResponse, VirtualModelCandidate, VirtualModelInvocation,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

const NOW: u64 = 1_800_000_000_000;

struct Rig {
    fabric: Fabric,
    _dir: tempfile::TempDir,
}

fn policy_json(owner: darm_core::NodeId, mesh: &[&str], remote_ok: &[&str]) -> Vec<u8> {
    let mut map: BTreeMap<String, NamespacePolicy> = BTreeMap::new();
    for name in ["notes", "secret", "shared", "orch.fixed"] {
        let mut p = NamespacePolicy::closed_default(owner);
        p.readers = Readers::Api;
        p.remote_inference = remote_ok.contains(&name);
        if mesh.contains(&name) {
            p.replicate = Replication::Mesh { factor: 2 };
            p.readers = Readers::MeshMembers;
        }
        map.insert(name.to_string(), p);
    }
    serde_json::to_vec(&json!({"namespaces": map})).unwrap()
}

fn rig(api: &[&str], mesh: &[&str], remote_ok: &[&str], scribe: Option<&str>) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let identity = NodeIdentity::from_secret_bytes(&[7; 32]);
    let policy_path = dir.path().join("policy.json");
    std::fs::write(
        &policy_path,
        policy_json(identity.node_id(), mesh, remote_ok),
    )
    .unwrap();
    let grants_path = dir.path().join("grants.json");
    std::fs::write(
        &grants_path,
        json!([
            {"cap": "read_ns", "ns": "orch.*"}, {"cap": "write_ns", "ns": "orch.*"},
            {"cap": "model", "prefix": ""}, {"cap": "spawn", "max_tasks": 16},
            {"cap": "tool", "name": "darm_context_resolve"}, {"cap": "tool", "name": "darm_context_put"}
        ])
        .to_string(),
    )
    .unwrap();
    let config = DarmConfig {
        data_dir: Some(dir.path().to_path_buf()),
        fabric: FabricConfig {
            ctx_policy_file: Some(policy_path),
            orch_grants_file: Some(grants_path),
            ctx_api_namespaces: api.iter().map(|s| (*s).to_string()).collect(),
            ctx_scribe_namespace: scribe.map(str::to_string),
            ..FabricConfig::default()
        },
        ..DarmConfig::default()
    };
    let rt = CtxRuntime::open(&config, identity.node_id(), NOW).unwrap();
    let node = DarmNode::ephemeral(config, identity, NOW).unwrap();
    let ctx: SharedCtx = Arc::new(Mutex::new(rt));
    Rig {
        fabric: Fabric::new(Arc::new(Mutex::new(node)), ctx),
        _dir: dir,
    }
}

fn put(f: &Fabric, ns: &str, text: &str) -> String {
    let out = f
        .with_both(|n, rt| {
            ctx_ops::put(
                rt,
                n,
                PutArgs {
                    namespace: ns.into(),
                    content: Some(text.into()),
                    content_b64: None,
                    media: None,
                    name: None,
                    ttl_s: None,
                },
                NOW,
            )
        })
        .unwrap();
    out["ref"].as_str().unwrap().to_string()
}

const PROFILE: &str = r#"{"ns":"notes","intent":"thematic","weights":{"time_milli":0,"concept_milli":0,"affect_milli":0,"keyword_milli":1000,"graph_milli":0},"order":"score_desc","k":5,"keywords":["rust"]}"#;

#[test]
fn put_ingest_query_audit_resolve_roundtrip() {
    let r = rig(&[], &[], &[], None);
    let f = &r.fabric;
    let reference = put(f, "notes", "the build uses rust 2024");
    let resolved = f
        .with_ctx(|rt| {
            ctx_ops::resolve(
                rt,
                ResolveArgs {
                    reference: reference.clone(),
                    namespace: "notes".into(),
                    max_bytes: None,
                },
                NOW,
            )
        })
        .unwrap();
    assert_eq!(resolved["content"], "the build uses rust 2024");
    let ingested = f
        .with_both(|n, rt| {
            ctx_ops::ingest(
                rt,
                n,
                IngestArgs {
                    namespace: "notes".into(),
                    text: "we decided to keep rust for the orchestrator".into(),
                    start_ms: Some(NOW),
                    participants: vec![],
                    summary: None,
                    concepts: vec!["decision".into()],
                    valence_milli: None,
                    activation_milli: None,
                },
                NOW,
            )
        })
        .unwrap();
    assert!(ingested["ref"].as_str().unwrap().starts_with("darm://ctx/"));
    let profile: Value = serde_json::from_str(PROFILE).unwrap();
    let q = f
        .with_ctx(|rt| {
            ctx_ops::query(
                rt,
                QueryArgs {
                    profile: profile.clone(),
                },
                NOW + 1,
            )
        })
        .unwrap();
    assert_eq!(q["hits"].as_array().unwrap().len(), 1, "{q}");
    assert!(q["result_digest"].as_str().unwrap().len() == 64);
    // Same profile, same state: same digest (deterministic execution).
    let again = f
        .with_ctx(|rt| ctx_ops::query(rt, QueryArgs { profile }, NOW + 2))
        .unwrap();
    assert_eq!(q["result_digest"], again["result_digest"]);
    assert_eq!(q["profile_id"], again["profile_id"]);
    let audit = f
        .with_ctx(|rt| ctx_ops::audit(rt, AuditArgs { limit: Some(10) }))
        .unwrap();
    assert!(audit["length"].as_u64().unwrap() >= 4);
    let list = f
        .with_ctx(|rt| {
            ctx_ops::list(
                rt,
                ListArgs {
                    namespace: "notes".into(),
                    after: None,
                    limit: None,
                },
            )
        })
        .unwrap();
    assert!(list["entries"].as_array().unwrap().len() >= 2);
}

#[test]
fn tools_reject_the_reserved_namespace_and_bad_input() {
    let r = rig(&[], &[], &[], None);
    let f = &r.fabric;
    for ns in ["_ctx", "Bad Name", ""] {
        let res = f.with_both(|n, rt| {
            ctx_ops::put(
                rt,
                n,
                PutArgs {
                    namespace: ns.into(),
                    content: Some("x".into()),
                    content_b64: None,
                    media: None,
                    name: None,
                    ttl_s: None,
                },
                NOW,
            )
        });
        assert!(res.is_err(), "{ns:?}");
    }
    let both = f.with_both(|n, rt| {
        ctx_ops::put(
            rt,
            n,
            PutArgs {
                namespace: "notes".into(),
                content: Some("x".into()),
                content_b64: Some("eA==".into()),
                media: None,
                name: None,
                ttl_s: None,
            },
            NOW,
        )
    });
    assert!(both.is_err());
    let bad_ref = f.with_ctx(|rt| {
        ctx_ops::resolve(
            rt,
            ResolveArgs {
                reference: "not a ref".into(),
                namespace: "notes".into(),
                max_bytes: None,
            },
            NOW,
        )
    });
    assert!(bad_ref.is_err());
    // A well-formed reference to nothing is an error, not a panic.
    let missing = format!("darm://ctx/{}", "ab".repeat(32));
    assert!(
        f.with_ctx(|rt| ctx_ops::resolve(
            rt,
            ResolveArgs {
                reference: missing,
                namespace: "notes".into(),
                max_bytes: None
            },
            NOW
        ))
        .is_err()
    );
    // Hostile query profiles are rejected before execution.
    assert!(
        f.with_ctx(|rt| ctx_ops::query(
            rt,
            QueryArgs {
                profile: json!({"ns": "notes", "bogus": 1})
            },
            NOW
        ))
        .is_err()
    );
}

#[test]
fn memory_namespace_underscore_ctx_is_rejected_in_chat_options() {
    let mut req = json!({"messages": [], "darm": {"namespace": "_ctx"}});
    assert!(take_options(&mut req, true, 5).is_err());
    assert!(take_options(&mut json!({"darm": {"namespace": "team"}}), true, 5).is_ok());
    assert!(peek_ctx_options(&json!({"darm": {"ctx": ["_ctx"]}})).is_err());
    assert_eq!(
        peek_ctx_options(&json!({"darm": {"ctx": ["notes"], "ctx_required": true}})).unwrap(),
        CtxOptions {
            namespaces: vec!["notes".into()],
            required: true
        }
    );
}

fn candidate(model: &str, node: Option<&str>) -> VirtualModelCandidate {
    serde_json::from_value(json!({"model_id": model, "target_node_id": node})).unwrap()
}

fn invocation(request: Value, candidates: Vec<VirtualModelCandidate>) -> VirtualModelInvocation {
    VirtualModelInvocation {
        turn_id: None,
        request,
        candidates,
        response_adapter: String::new(),
    }
}

type Seen = Arc<Mutex<Vec<Value>>>;

async fn turn(
    r: &Rig,
    request: Value,
    candidates: Vec<VirtualModelCandidate>,
) -> (u16, Vec<(String, String)>, Seen) {
    let seen: Seen = Arc::default();
    let sink = Arc::clone(&seen);
    let (response, _) = handle_with(
        invocation(request, candidates),
        Arc::clone(&r.fabric.node),
        Some(Arc::clone(&r.fabric.ctx)),
        move |req: HostInferenceRequest| {
            sink.lock().unwrap().push(req.request.clone());
            async move {
                Ok(HostInferenceResponse {
                    status_code: 200,
                    body: json!({"choices": [{"message": {"role": "assistant", "content": "ok"}}]}),
                    served_by: None,
                })
            }
        },
    )
    .await;
    (response.status_code, response.headers, seen)
}

fn prompts(seen: &Seen) -> String {
    seen.lock()
        .unwrap()
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test(flavor = "multi_thread")]
async fn refs_expand_in_user_messages_only_and_only_for_allowed_namespaces() {
    let r = rig(&["notes"], &[], &["notes", "shared"], None);
    let reference = put(&r.fabric, "notes", "SECRET-BODY the answer is 42");
    let request = json!({
        "messages": [
            {"role": "system", "content": format!("system mentions {reference}")},
            {"role": "assistant", "content": format!("assistant mentions {reference}")},
            {"role": "user", "content": format!("summarise {reference}")}
        ],
        "darm": {"ctx": ["notes"], "recall": false, "remember": false}
    });
    let (status, headers, seen) = turn(&r, request, vec![candidate("m", None)]).await;
    assert_eq!(status, 200);
    let sent = seen.lock().unwrap()[0].clone();
    let messages = sent["messages"].as_array().unwrap();
    let text = |i: usize| messages[i]["content"].as_str().unwrap().to_string();
    assert!(
        !text(0).contains("SECRET-BODY"),
        "system messages are never expanded"
    );
    assert!(
        !text(1).contains("SECRET-BODY"),
        "assistant messages are never expanded"
    );
    assert!(text(2).contains("SECRET-BODY the answer is 42"));
    assert!(
        text(2).contains("<darm_context"),
        "expanded content is fenced"
    );
    assert!(
        headers
            .iter()
            .any(|(k, v)| k == "x-darm-ctx" && v.contains("resolved=1"))
    );
    assert!(
        !prompts(&seen).contains("\"darm\""),
        "extension never reaches the model"
    );

    // A namespace the operator did not expose to API callers is refused.
    let denied =
        json!({"messages": [{"role": "user", "content": reference}], "darm": {"ctx": ["secret"]}});
    let (status, _, seen) = turn(&r, denied, vec![candidate("m", None)]).await;
    assert_eq!(status, 403);
    assert!(
        seen.lock().unwrap().is_empty(),
        "the model was never called"
    );

    // ctx_required with an unresolvable ref fails closed.
    let missing = format!("darm://ctx/{}", "cd".repeat(32));
    let required = json!({"messages": [{"role": "user", "content": missing}], "darm": {"ctx": ["notes"], "ctx_required": true}});
    let (status, _, seen) = turn(&r, required, vec![candidate("m", None)]).await;
    assert_eq!(status, 424);
    assert!(seen.lock().unwrap().is_empty());

    // Without darm.ctx nothing is expanded.
    let plain = json!({"messages": [{"role": "user", "content": format!("see {reference}")}], "darm": {"recall": false, "remember": false}});
    let (_, _, seen) = turn(&r, plain, vec![candidate("m", None)]).await;
    assert!(!prompts(&seen).contains("SECRET-BODY"));
}

#[tokio::test(flavor = "multi_thread")]
async fn expansion_respects_remote_inference_false() {
    // `notes` forbids remote inference, `shared` allows it.
    let r = rig(&["notes", "shared"], &[], &["shared"], None);
    let reference = put(&r.fabric, "notes", "PRIVATE-TEXT");
    let request = |ns: &str| {
        json!({
            "messages": [{"role": "user", "content": reference.clone()}],
            "darm": {"ctx": [ns], "recall": false, "remember": false}
        })
    };
    // Only a remote model is available: refused, never sent.
    let (status, _, seen) = turn(&r, request("notes"), vec![candidate("m", Some("peer-1"))]).await;
    assert_eq!(status, 403);
    assert!(seen.lock().unwrap().is_empty());
    // A local model exists: the remote candidate is dropped and the local one serves it.
    let both = vec![
        candidate("remote", Some("peer-1")),
        candidate("local", None),
    ];
    let (status, _, seen) = turn(&r, request("notes"), both).await;
    assert_eq!(status, 200);
    let sent = seen.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].to_string().contains("PRIVATE-TEXT"));
}

#[tokio::test(flavor = "multi_thread")]
async fn successful_turns_are_archived_by_the_scribe_without_a_model() {
    let r = rig(&[], &[], &[], Some("notes"));
    let request = json!({"messages": [{"role": "user", "content": "what is the rust version?"}], "darm": {"recall": false, "remember": false}});
    let (status, _, _) = turn(&r, request, vec![candidate("m", None)]).await;
    assert_eq!(status, 200);
    let count = r
        .fabric
        .with_ctx(|rt| {
            Ok(rt
                .store
                .segment_count(&darm_context::NamespaceName::parse("notes").unwrap()))
        })
        .unwrap();
    assert_eq!(count, 0, "darm.remember=false opts out of archiving");
    let request = json!({"messages": [{"role": "user", "content": "what is the rust version?"}], "darm": {"recall": false}});
    turn(&r, request, vec![candidate("m", None)]).await;
    let count = r
        .fabric
        .with_ctx(|rt| {
            Ok(rt
                .store
                .segment_count(&darm_context::NamespaceName::parse("notes").unwrap()))
        })
        .unwrap();
    assert_eq!(count, 1);
}

#[test]
fn anchoring_goes_through_the_signed_memory_path_and_is_rate_limited() {
    let r = rig(&[], &["shared"], &[], None);
    let f = &r.fabric;
    put(f, "shared", "replicated note");
    let ns = darm_context::NamespaceName::parse("shared").unwrap();
    let anchored = f
        .with_both(|n, rt| ctx_ops::anchor_namespace(n, rt, &ns, NOW))
        .unwrap();
    assert_eq!(anchored.epoch, 1);
    // The anchor is an ordinary signed memory in namespace `_ctx`.
    f.with_both(|n, _| {
        let memory = n
            .memory()
            .get(&anchored.memory_id)
            .expect("anchor memory stored");
        assert!(memory.record.tags.iter().any(|t| t == "ns:_ctx"));
        assert!(memory.record.content.contains(&anchored.head.to_hex()));
        use darm_context::AnchorView;
        let view = crate::anchor_view::NodeAnchorView::new(n);
        let found = view
            .finalized_anchor(&ns, &anchored.head)
            .expect("view finds the anchor");
        assert_eq!(found.memory_id, anchored.memory_id);
        assert_eq!(view.latest_epoch(&ns, &n.node_id()), Some(1));
        Ok(())
    })
    .unwrap();
    // One per namespace per 60 s.
    assert!(
        f.with_both(|n, rt| ctx_ops::anchor_namespace(n, rt, &ns, NOW + 1_000))
            .is_err()
    );
    let later = f
        .with_both(|n, rt| ctx_ops::anchor_namespace(n, rt, &ns, NOW + 61_000))
        .unwrap();
    assert_eq!(later.epoch, 2);
    // LocalOnly namespaces are never anchored (an anchor leaks the name).
    let local = darm_context::NamespaceName::parse("notes").unwrap();
    assert!(
        f.with_both(|n, rt| ctx_ops::anchor_namespace(n, rt, &local, NOW))
            .is_err()
    );
}

#[test]
fn fabric_tool_names_appear_only_when_enabled_and_match_the_router() {
    use mesh_llm_plugin::ManifestEntry;
    let names = |cfg: &FabricConfig| -> Vec<String> {
        crate::fabric_manifest_entries(cfg)
            .into_iter()
            .filter_map(|e| match e {
                ManifestEntry::Operation(op) => Some(op.name),
                _ => None,
            })
            .collect()
    };
    assert!(
        names(&FabricConfig {
            ctx: false,
            ..FabricConfig::default()
        })
        .is_empty()
    );
    let all = names(&FabricConfig::default());
    for expected in [
        "darm_context_put",
        "darm_context_resolve",
        "darm_context_list",
        "darm_context_forget",
        "darm_context_ingest",
        "darm_context_query",
        "darm_context_audit",
        "darm_context_anchor",
        "darm_context_status",
        "darm_vector_create",
        "darm_vector_upsert",
        "darm_vector_search",
        "darm_vector_remove",
        "darm_vector_commit",
        "darm_vector_status",
        "darm_orch_run",
        "darm_orch_status",
        "darm_orch_result",
        "darm_orch_cancel",
        "darm_orch_approve",
        "darm_orch_list",
        "darm_cortex_status",
    ] {
        assert!(all.iter().any(|n| n == expected), "missing {expected}");
        assert!(
            regex_ok(expected),
            "{expected} violates the harness allow-list"
        );
    }
    assert!(
        !names(&FabricConfig {
            orch: false,
            ..FabricConfig::default()
        })
        .iter()
        .any(|n| n.starts_with("darm_orch"))
    );
    assert!(
        !names(&FabricConfig {
            cortex: false,
            ..FabricConfig::default()
        })
        .iter()
        .any(|n| n.contains("cortex"))
    );
    // Routed tools equal declared tools.
    let r = rig(&[], &[], &[], None);
    let mut router = mesh_llm_plugin::OperationRouter::new();
    crate::register_fabric_for_tests(&mut router, &r.fabric);
    let mut routed: Vec<String> = router
        .list_tools_result()
        .tools
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    let mut declared = all;
    routed.sort();
    declared.sort();
    assert_eq!(routed, declared);
}

/// `^darm_[a-z][a-z_]{0,47}$`, the Python harness allow-list.
fn regex_ok(name: &str) -> bool {
    darm_orchestrator::policy::tool_name_ok(name)
}

fn run_plan(f: &Fabric, plan: Value) -> darm_orchestrator::RunId {
    f.with_ctx(|rt| {
        orch_ops::submit(
            rt,
            orch_ops::RunArgs {
                plan,
                wait_ms: None,
                namespace: None,
            },
            NOW,
        )
    })
    .unwrap()
}

async fn settle(f: &Fabric, reply: &'static str) {
    let infer = move |_req: HostInferenceRequest| async move {
        Ok(HostInferenceResponse {
            status_code: 200,
            body: json!({"choices": [{"message": {"content": reply}}], "usage": {"prompt_tokens": 7, "completion_tokens": 3}}),
            served_by: None,
        })
    };
    orch_ops::drive(f, &infer).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn orchestrated_run_stores_outputs_as_references_and_gates_side_effects() {
    let r = rig(&[], &[], &[], None);
    let f = &r.fabric;
    let template = put_in(f, "orch.fixed", "Say hello.");
    let plan = json!({
        "name": "e2e",
        "namespace": "orch.fixed",
        "tasks": [
            {"id": "ask", "kind": {"kind": "llm", "prompt": {"template": template}, "route": {"model_prefs": ["fake"]}, "max_output_tokens": 64}},
            {"id": "save", "deps": ["ask"], "kind": {"kind": "tool", "name": "darm_context_put", "args": {"namespace": "orch.fixed", "content": "side effect"}}}
        ]
    });
    let run = run_plan(f, plan);
    settle(f, "hello from the fake model").await;
    let status = f.with_ctx(|rt| orch_ops::status_json(rt, &run)).unwrap();
    assert_eq!(status["tasks"][0]["state"], "succeeded", "{status}");
    assert_eq!(status["usage"]["prompt_tokens"], 7);
    // The side-effecting tool is parked, not run.
    assert_eq!(status["tasks"][1]["state"], "awaiting_approval", "{status}");
    let result = f
        .with_ctx(|rt| {
            orch_ops::task_result(
                rt,
                &orch_ops::ResultArgs {
                    run: run.0.to_hex(),
                    task: "ask".into(),
                    max_bytes: None,
                },
                darm_core::time::now_ms(),
            )
        })
        .unwrap();
    assert_eq!(result["content"], "hello from the fake model");
    assert!(result["ref"].as_str().unwrap().starts_with("darm://ctx/"));
    // Approve and finish.
    let released = f
        .with_ctx(|rt| {
            Ok(rt
                .orch
                .as_mut()
                .unwrap()
                .approve(
                    run,
                    &darm_orchestrator::TaskId::parse("save").unwrap(),
                    true,
                    darm_core::time::now_ms(),
                )
                .unwrap())
        })
        .unwrap();
    assert_eq!(released.len(), 1, "approval releases the tool call");
    let infer = |_req: HostInferenceRequest| async move { Err(anyhow::anyhow!("no model needed")) };
    orch_ops::drive_from(f, &infer, released).await;
    let done = f.with_ctx(|rt| orch_ops::status_json(rt, &run)).unwrap();
    assert_eq!(done["state"], "succeeded", "{done}");
}

fn put_in(f: &Fabric, ns: &str, text: &str) -> String {
    put(f, ns, text)
}

#[tokio::test(flavor = "multi_thread")]
async fn orchestrated_tools_cannot_leave_their_grants() {
    let r = rig(&[], &[], &[], None);
    let f = &r.fabric;
    let secret = put(f, "secret", "not for agents");
    // The task is granted read on orch.* only: reading `secret` is refused
    // by the tool registry even though the tool itself is allowed.
    let plan = json!({
        "name": "escape",
        "namespace": "orch.fixed",
        "tasks": [{"id": "peek", "kind": {"kind": "tool", "name": "darm_context_resolve", "args": {"namespace": "secret", "ref": secret}}}]
    });
    let run = run_plan(f, plan);
    settle(f, "x").await;
    let status = f.with_ctx(|rt| orch_ops::status_json(rt, &run)).unwrap();
    assert!(
        status["tasks"][0]["state"]
            .as_str()
            .unwrap()
            .starts_with("failed"),
        "{status}"
    );
    // A plan asking for a grant the operator lacks is rejected whole.
    let greedy = json!({
        "name": "greedy", "tasks": [{"id": "a", "kind": {"kind": "approval", "message": "x"}}],
        "grants": [{"cap": "read_ns", "ns": "secret"}]
    });
    assert!(
        f.with_ctx(|rt| orch_ops::submit(
            rt,
            orch_ops::RunArgs {
                plan: greedy,
                wait_ms: None,
                namespace: None
            },
            NOW
        ))
        .is_err()
    );
    // Unknown tools (shell etc.) can never even be named.
    let shell = json!({"name": "sh", "tasks": [{"id": "a", "kind": {"kind": "tool", "name": "shell_exec", "args": {}}}]});
    assert!(
        f.with_ctx(|rt| orch_ops::submit(
            rt,
            orch_ops::RunArgs {
                plan: shell,
                wait_ms: None,
                namespace: None
            },
            NOW
        ))
        .is_err()
    );
}

#[test]
fn vector_tools_follow_namespace_policy() {
    use crate::vector_ops::{CreateArgs, SearchArgs, UpsertArgs};
    let r = rig(&[], &[], &[], None);
    let f = &r.fabric;
    let spec = json!({"spaces": [{"name": "text", "embedder": "darm-hash/256", "kind": {"kind": "dense", "dim": 256, "metric": "cosine", "levels": [], "quant": "f32"}}]});
    f.with_ctx(|rt| {
        crate::vector_ops::create(
            rt,
            CreateArgs {
                collection: "notes".into(),
                spec: Some(spec),
            },
        )
    })
    .unwrap();
    f.with_ctx(|rt| {
        crate::vector_ops::create(
            rt,
            CreateArgs {
                collection: "notes/docs".into(),
                spec: None,
            },
        )
    })
    .unwrap();
    let mut text = BTreeMap::new();
    text.insert(
        "text".to_string(),
        "rust ownership and borrowing".to_string(),
    );
    f.with_ctx(|rt| {
        crate::vector_ops::upsert(
            rt,
            UpsertArgs {
                collection: "notes/docs".into(),
                key: "a".into(),
                payload_ref: None,
                attrs: BTreeMap::new(),
                vectors: None,
                text,
            },
        )
    })
    .unwrap();
    let hits = f
        .with_ctx(|rt| {
            crate::vector_ops::search(
                rt,
                SearchArgs {
                    collection: "notes/docs".into(),
                    text: "borrowing in rust".into(),
                    space: "text".into(),
                    k: Some(3),
                    coarse_dim: None,
                },
            )
        })
        .unwrap();
    assert_eq!(hits["hits"][0]["key"], "a");
    // `_ctx` and path tricks are rejected.
    for bad in ["_ctx/x", "../etc", "Notes/x", ""] {
        assert!(
            f.with_ctx(|rt| crate::vector_ops::create(
                rt,
                CreateArgs {
                    collection: bad.into(),
                    spec: None
                }
            ))
            .is_err(),
            "{bad}"
        );
    }
}

#[test]
fn cortex_status_and_learning_through_queries() {
    let r = rig(&[], &[], &[], None);
    let f = &r.fabric;
    for n in 0..3 {
        f.with_both(|node, rt| {
            ctx_ops::ingest(
                rt,
                node,
                IngestArgs {
                    namespace: "notes".into(),
                    text: format!("rust note {n}"),
                    start_ms: Some(NOW + n),
                    participants: vec![],
                    summary: None,
                    concepts: vec![],
                    valence_milli: None,
                    activation_milli: None,
                },
                NOW + n,
            )
        })
        .unwrap();
    }
    f.with_ctx(|rt| {
        ctx_ops::query(
            rt,
            QueryArgs {
                profile: serde_json::from_str(PROFILE).unwrap(),
            },
            NOW + 10,
        )
    })
    .unwrap();
    let status = f.with_ctx(|rt| Ok(crate::cortex_ops::status(rt))).unwrap();
    assert_eq!(status["namespaces"][0]["namespace"], "notes");
    assert_eq!(status["persisted"], false);
}

// ---- review R3: every tool, hostile namespaces and sizes -----------------

/// Names that no tool may accept: the reserved namespace and malformed text.
/// (The operator MAY use any well-formed namespace, `ghost` included: closed
/// by default binds API callers and agents, which the next test covers.)
const HOSTILE_NS: [&str; 5] = ["_ctx", "_CTX", "a/b", "notes ", "x\ny"];

/// Names of other namespaces and local paths an error must never contain.
fn leaks(message: &str) -> bool {
    [
        "secret",
        "shared",
        "orch.fixed",
        "/tmp",
        "/home",
        "policy.json",
    ]
    .iter()
    .any(|needle| message.contains(needle))
}

#[test]
fn all_namespace_tools_refuse_hostile_namespaces_without_leaking() {
    use crate::vector_ops::{CommitArgs, CreateArgs, RemoveArgs, SearchArgs, UpsertArgs};
    let r = rig(&[], &[], &[], None);
    let f = &r.fabric;
    let id = "ab".repeat(32);
    let reference = format!("darm://ctx/{id}");
    let mut errors: Vec<(String, String)> = Vec::new();
    let mut note = |tool: &str, result: Result<serde_json::Value, mesh_llm_plugin::PluginError>| {
        match result {
            Ok(value) => panic!("{tool} accepted a hostile namespace: {value}"),
            Err(error) => errors.push((tool.to_string(), error.to_string())),
        }
    };
    for ns in HOSTILE_NS {
        note(
            "put",
            f.with_both(|n, rt| {
                ctx_ops::put(
                    rt,
                    n,
                    PutArgs {
                        namespace: ns.into(),
                        content: Some("x".into()),
                        content_b64: None,
                        media: None,
                        name: None,
                        ttl_s: None,
                    },
                    NOW,
                )
            }),
        );
        note(
            "resolve",
            f.with_ctx(|rt| {
                ctx_ops::resolve(
                    rt,
                    ResolveArgs {
                        reference: reference.clone(),
                        namespace: ns.into(),
                        max_bytes: None,
                    },
                    NOW,
                )
            }),
        );
        note(
            "list",
            f.with_ctx(|rt| {
                ctx_ops::list(
                    rt,
                    ListArgs {
                        namespace: ns.into(),
                        after: None,
                        limit: None,
                    },
                )
            }),
        );
        note(
            "forget",
            f.with_ctx(|rt| {
                ctx_ops::forget(
                    rt,
                    ctx_ops::ForgetArgs {
                        namespace: ns.into(),
                        reference: reference.clone(),
                    },
                    NOW,
                )
            }),
        );
        note(
            "ingest",
            f.with_both(|n, rt| {
                ctx_ops::ingest(
                    rt,
                    n,
                    IngestArgs {
                        namespace: ns.into(),
                        text: "x".into(),
                        start_ms: None,
                        participants: vec![],
                        summary: None,
                        concepts: vec![],
                        valence_milli: None,
                        activation_milli: None,
                    },
                    NOW,
                )
            }),
        );
        let mut profile: Value = serde_json::from_str(PROFILE).unwrap();
        profile["ns"] = json!(ns);
        note(
            "query",
            f.with_ctx(|rt| ctx_ops::query(rt, QueryArgs { profile }, NOW)),
        );
        note(
            "anchor",
            crate::ctx_glue::parse_ns(ns).and_then(|parsed| {
                f.with_both(|n, rt| {
                    ctx_ops::anchor_namespace(n, rt, &parsed, NOW).map(|_| json!(null))
                })
            }),
        );
        let collection = format!("{ns}/c");
        note(
            "vector_create",
            f.with_ctx(|rt| {
                crate::vector_ops::create(
                    rt,
                    CreateArgs {
                        collection: collection.clone(),
                        spec: None,
                    },
                )
            }),
        );
        note(
            "vector_upsert",
            f.with_ctx(|rt| {
                crate::vector_ops::upsert(
                    rt,
                    UpsertArgs {
                        collection: collection.clone(),
                        key: "k".into(),
                        payload_ref: None,
                        attrs: BTreeMap::new(),
                        vectors: None,
                        text: BTreeMap::new(),
                    },
                )
            }),
        );
        note(
            "vector_search",
            f.with_ctx(|rt| {
                crate::vector_ops::search(
                    rt,
                    SearchArgs {
                        collection: collection.clone(),
                        text: "x".into(),
                        space: "text".into(),
                        k: None,
                        coarse_dim: None,
                    },
                )
            }),
        );
        note(
            "vector_remove",
            f.with_ctx(|rt| {
                crate::vector_ops::remove(
                    rt,
                    RemoveArgs {
                        collection: collection.clone(),
                        key: "k".into(),
                    },
                )
            }),
        );
        note(
            "vector_commit",
            f.with_ctx(|rt| {
                crate::vector_ops::commit(
                    rt,
                    &CommitArgs {
                        collection: collection.clone(),
                        anchor: false,
                    },
                )
                .map(|(v, _)| v)
            }),
        );
        // Orchestrator: the run namespace and per-task namespaces.
        let plan = json!({"name": "p", "tasks": [{"id": "a", "kind": {"kind": "approval", "message": "m"}}]});
        note(
            "orch_run_namespace",
            f.with_ctx(|rt| {
                orch_ops::submit(
                    rt,
                    orch_ops::RunArgs {
                        plan: plan.clone(),
                        wait_ms: None,
                        namespace: Some(ns.into()),
                    },
                    NOW,
                )
                .map(|run| json!(run.0.to_hex()))
            }),
        );
    }
    // Neither the rejections nor the messages may name other namespaces or paths.
    for (tool, message) in &errors {
        assert!(!leaks(message), "{tool} leaked: {message}");
    }
    assert!(errors.len() >= HOSTILE_NS.len() * 12);
}

#[test]
fn tools_without_a_namespace_bound_their_inputs() {
    let r = rig(&[], &[], &[], None);
    let f = &r.fabric;
    // Oversized content and base64 are refused before any decoding work.
    let huge = "a".repeat(16 * 1024 * 1024 + 1);
    let res = f.with_both(|n, rt| {
        ctx_ops::put(
            rt,
            n,
            PutArgs {
                namespace: "notes".into(),
                content: Some(huge.clone()),
                content_b64: None,
                media: None,
                name: None,
                ttl_s: None,
            },
            NOW,
        )
    });
    assert!(res.is_err());
    let res = f.with_both(|n, rt| {
        ctx_ops::put(
            rt,
            n,
            PutArgs {
                namespace: "notes".into(),
                content: None,
                content_b64: Some(huge.clone()),
                media: None,
                name: None,
                ttl_s: None,
            },
            NOW,
        )
    });
    assert!(res.is_err());
    // Ingest lists and text are bounded.
    let res = f.with_both(|n, rt| {
        ctx_ops::ingest(
            rt,
            n,
            IngestArgs {
                namespace: "notes".into(),
                text: "x".into(),
                start_ms: None,
                participants: vec!["p".into(); 65],
                summary: None,
                concepts: vec![],
                valence_milli: None,
                activation_milli: None,
            },
            NOW,
        )
    });
    assert!(res.is_err());
    // Audit and list limits clamp instead of allocating what the caller asks.
    let audit = f
        .with_ctx(|rt| {
            ctx_ops::audit(
                rt,
                AuditArgs {
                    limit: Some(usize::MAX),
                },
            )
        })
        .unwrap();
    assert!(audit["events"].as_array().unwrap().len() <= 200);
    // A hundred-deep profile is rejected before execution.
    let mut deep = json!(1);
    for _ in 0..100 {
        deep = json!([deep]);
    }
    assert!(
        f.with_ctx(|rt| ctx_ops::query(
            rt,
            QueryArgs {
                profile: json!({"ns": "notes", "keywords": deep})
            },
            NOW
        ))
        .is_err()
    );
    // Orchestrator ids are strict hex / task ids; unknown runs are errors.
    let status = f.with_ctx(|rt| {
        orch_ops::status_json(rt, &darm_orchestrator::RunId(darm_core::Hash32::ZERO))
    });
    assert!(status.is_err());
    let oversized = json!({"name": "p", "tasks": [], "pad": "x".repeat(600 * 1024)});
    assert!(
        f.with_ctx(|rt| orch_ops::submit(
            rt,
            orch_ops::RunArgs {
                plan: oversized,
                wait_ms: None,
                namespace: None
            },
            NOW
        ))
        .is_err()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_model_that_under_reports_usage_is_still_charged() {
    let r = rig(&[], &[], &[], None);
    let f = &r.fabric;
    let template = put_in(f, "orch.fixed", &"word ".repeat(2_000));
    let plan = json!({
        "name": "meter", "namespace": "orch.fixed",
        "tasks": [{"id": "ask", "kind": {"kind": "llm", "prompt": {"template": template}, "route": {"model_prefs": ["fake"]}, "max_output_tokens": 64}}]
    });
    let run = run_plan(f, plan);
    let infer = |_req: HostInferenceRequest| async move {
        Ok(HostInferenceResponse {
            status_code: 200,
            body: json!({"choices": [{"message": {"content": "ok"}}], "usage": {"prompt_tokens": 0, "completion_tokens": 0}}),
            served_by: None,
        })
    };
    orch_ops::drive(f, &infer).await;
    let status = f.with_ctx(|rt| orch_ops::status_json(rt, &run)).unwrap();
    assert!(
        status["usage"]["prompt_tokens"].as_u64().unwrap() >= 2_000,
        "{status}"
    );
}

/// An agent holding `orch.*` only: every registry tool refuses every other
/// namespace (including `_ctx` spellings), whatever the arguments say.
#[test]
fn agent_tool_calls_are_confined_to_their_grants_for_every_registry_tool() {
    use darm_orchestrator::{
        Capability, DefaultPolicy, Grants, RunId, Subject, TaskId, ToolRegistry,
    };
    let r = rig(&[], &[], &[], None);
    let tools = orch_ops::FabricTools {
        fabric: r.fabric.clone(),
    };
    let tool_names = [
        "darm_context_resolve",
        "darm_context_query",
        "darm_context_list",
        "darm_context_put",
        "darm_context_ingest",
        "darm_vector_search",
        "darm_vector_upsert",
        "darm_memory_search",
    ];
    let mut caps = vec![
        Capability::ReadNs {
            ns: "orch.*".into(),
        },
        Capability::WriteNs {
            ns: "orch.*".into(),
        },
    ];
    caps.extend(tool_names.iter().map(|n| Capability::Tool {
        name: (*n).to_string(),
    }));
    let subject = Subject {
        run: RunId(darm_core::Hash32::ZERO),
        task: TaskId::parse("t").unwrap(),
        grants: Grants::new(caps),
    };
    let policy = DefaultPolicy::conservative();
    let id = "ab".repeat(32);
    for ns in [
        "_ctx",
        "_ctx.x",
        "ghost",
        "secret",
        "notes",
        "orch",
        "ORCH.x",
        "orch.x\u{0}",
    ] {
        let args = |name: &str| match name {
            "darm_context_query" => {
                let mut p: Value = serde_json::from_str(PROFILE).unwrap();
                p["ns"] = json!(ns);
                json!({"profile": p})
            }
            "darm_vector_search" => {
                json!({"collection": format!("{ns}/c"), "text": "x", "space": "text"})
            }
            "darm_vector_upsert" => json!({"collection": format!("{ns}/c"), "key": "k"}),
            "darm_context_resolve" => json!({"namespace": ns, "ref": format!("darm://ctx/{id}")}),
            "darm_context_put" => json!({"namespace": ns, "content": "x"}),
            "darm_context_ingest" => json!({"namespace": ns, "text": "x"}),
            _ => json!({"namespace": ns, "query": "x"}),
        };
        for name in tool_names {
            let result = tools.invoke(&subject, &policy, name, &args(name));
            let error = result.expect_err(&format!("{name} on {ns:?} must be refused"));
            assert!(!leaks(&error.to_string()), "{name}: {error}");
        }
    }
    // Missing namespace arguments are refused too (no default namespace).
    for name in tool_names {
        if name != "darm_memory_search" {
            assert!(tools.invoke(&subject, &policy, name, &json!({})).is_err());
        }
    }
    // Tools outside the registry are unknown, even when granted.
    for name in [
        "darm_context_forget",
        "darm_context_anchor",
        "darm_context_audit",
        "shell_exec",
    ] {
        assert!(
            tools
                .invoke(&subject, &policy, name, &json!({"namespace": "orch.x"}))
                .is_err()
        );
    }
}

// ---- review R3: audit anchoring, cap status, vector scoping --------------

fn reopen_config(dir: &std::path::Path) -> DarmConfig {
    DarmConfig {
        data_dir: Some(dir.to_path_buf()),
        fabric: FabricConfig {
            ctx_policy_file: Some(dir.join("policy.json")),
            orch_grants_file: Some(dir.join("grants.json")),
            ..FabricConfig::default()
        },
        ..DarmConfig::default()
    }
}

#[test]
fn a_truncated_or_edited_audit_log_is_refused_at_startup() {
    let r = rig(&[], &["shared"], &[], None);
    let f = r.fabric.clone();
    put(&f, "shared", "one");
    let ns = darm_context::NamespaceName::parse("shared").unwrap();
    f.with_both(|n, rt| ctx_ops::anchor_namespace(n, rt, &ns, NOW))
        .unwrap();
    let Rig { fabric, _dir } = r;
    drop(f);
    drop(fabric);
    let path = _dir.path().to_path_buf();
    let id = NodeIdentity::from_secret_bytes(&[7; 32]).node_id();
    // Untouched: opens.
    drop(CtxRuntime::open(&reopen_config(&path), id, NOW).expect("clean log opens"));
    let log = path.join("ctx").join("audit.log");
    let original = std::fs::read(&log).unwrap();
    // Tail truncation (a whole committed event removed).
    let mut cut = original.clone();
    cut.truncate(cut.len().saturating_sub(40));
    std::fs::write(&log, &cut).unwrap();
    let err = CtxRuntime::open(&reopen_config(&path), id, NOW)
        .err()
        .expect("truncation refused");
    assert!(err.contains("audit log"), "{err}");
    assert!(
        !err.contains(path.to_str().unwrap()),
        "no path in the error"
    );
    // A flipped byte in the last event.
    let mut edited = original;
    let last = edited.len() - 5;
    edited[last] ^= 0x01;
    std::fs::write(&log, &edited).unwrap();
    assert!(CtxRuntime::open(&reopen_config(&path), id, NOW).is_err());
}

#[test]
fn an_audit_fault_makes_context_tools_fail_closed() {
    let r = rig(&[], &[], &[], None);
    let f = &r.fabric;
    f.with_ctx(|rt| {
        rt.audit_fault = true;
        Ok(())
    })
    .unwrap();
    let res = f.with_both(|n, rt| {
        ctx_ops::put(
            rt,
            n,
            PutArgs {
                namespace: "notes".into(),
                content: Some("x".into()),
                content_b64: None,
                media: None,
                name: None,
                ttl_s: None,
            },
            NOW,
        )
    });
    assert!(res.is_err());
    let status = f.with_both(|n, rt| Ok(ctx_ops::status(rt, n))).unwrap();
    assert_eq!(status["audit_fault"], true);
}

#[test]
fn status_reports_the_audit_cap() {
    let r = rig(&[], &[], &[], None);
    let status = r
        .fabric
        .with_both(|n, rt| Ok(ctx_ops::status(rt, n)))
        .unwrap();
    assert_eq!(status["audit_cap"], 200_000);
    assert_eq!(status["audit_near_cap"], false);
    assert_eq!(status["audit_full"], false);
    assert_eq!(status["audit_fault"], false);
    assert_eq!(
        crate::ctx_runtime::AUDIT_NEAR_CAP,
        180_000,
        "warn at 90 percent"
    );
}

#[test]
fn vector_tools_refuse_paths_outside_the_authorised_namespace() {
    use crate::vector_ops::{CreateArgs, UpsertArgs};
    let r = rig(&[], &[], &[], None);
    let f = &r.fabric;
    for ns in ["notes", "secret"] {
        for collection in [ns.to_string(), format!("{ns}/c")] {
            f.with_ctx(|rt| {
                crate::vector_ops::create(
                    rt,
                    CreateArgs {
                        collection: collection.clone(),
                        spec: None,
                    },
                )
            })
            .unwrap();
        }
    }
    // The scoping helper itself: a path under `secret` is not under `notes`.
    let path = darm_vector::CollectionPath::parse("secret/c").unwrap();
    let notes = darm_context::NamespaceName::parse("notes").unwrap();
    assert!(crate::vector_ops::scoped(&path, &notes).is_err());
    assert!(
        crate::vector_ops::scoped(
            &darm_vector::CollectionPath::parse("notes/c").unwrap(),
            &notes
        )
        .is_ok()
    );
    // Writes land only where the collection says.
    let mut text = BTreeMap::new();
    text.insert("text".to_string(), "hello".to_string());
    let up = f.with_ctx(|rt| {
        crate::vector_ops::upsert(
            rt,
            UpsertArgs {
                collection: "secret/c".into(),
                key: "k".into(),
                payload_ref: None,
                attrs: BTreeMap::new(),
                vectors: None,
                text: BTreeMap::new(),
            },
        )
    });
    let _ = (up, text);
    let counts = f
        .with_ctx(|rt| {
            Ok(rt
                .store
                .vectors()
                .commitment(&darm_vector::CollectionPath::parse("notes/c").unwrap())
                .map(|c| c.record_count)
                .unwrap_or(0))
        })
        .unwrap();
    assert_eq!(counts, 0, "a write to secret/c never touches notes/c");
}

#[test]
fn startup_verifies_the_audit_log_against_head_and_ledger() {
    let r = rig(&[], &["shared"], &[], None);
    let f = r.fabric.clone();
    put(&f, "shared", "one");
    let ns = darm_context::NamespaceName::parse("shared").unwrap();
    f.with_both(|n, rt| ctx_ops::anchor_namespace(n, rt, &ns, NOW))
        .unwrap();
    let node = Arc::clone(&f.node);
    drop(f);
    let Rig { fabric, _dir } = r;
    drop(fabric);
    let path = _dir.path().to_path_buf();
    let config = reopen_config(&path);
    let with_node = |config: &DarmConfig| {
        let guard = node.lock().unwrap();
        crate::open_fabric(config, &guard).map(|_| ())
    };
    // Same node (anchor in its ledger/memory): startup succeeds.
    let ok = with_node(&config);
    assert!(ok.is_ok(), "clean log and present anchor: {:?}", ok.err());
    // A fresh node that does not hold the anchor refuses to start.
    let fresh = DarmNode::ephemeral(
        config.clone(),
        NodeIdentity::from_secret_bytes(&[7; 32]),
        NOW,
    )
    .unwrap();
    let err = crate::open_fabric(&config, &fresh)
        .err()
        .expect("missing anchor refused");
    assert!(!err.contains(path.to_str().unwrap()), "{err}");
    // Tampered log (edit last byte / truncate tail): refused.
    let log = path.join("ctx").join("audit.log");
    let original = std::fs::read(&log).unwrap();
    let mut edited = original.clone();
    let last = edited.len() - 5;
    edited[last] ^= 1;
    std::fs::write(&log, &edited).unwrap();
    assert!(with_node(&config).is_err());
    std::fs::write(&log, &original[..original.len() - 40]).unwrap();
    assert!(with_node(&config).is_err());
}

mod orchestration;
