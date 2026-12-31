# Orchestration and plugin glue (darm-orchestrator, darm-mesh-plugin)

## darm-orchestrator (sans-IO)

The library never calls a model, tool or the network. `Orchestrator::poll`
returns `Effect`s (`Infer`, `CallTool`, `Query`, `Recall`, `Scribe`,
`AwaitApproval`); the plugin executes them and reports `EffectResult`s.

* **Plan**: up to 64 tasks, DAG by `deps` (acyclic, depth <= 16, <= 16 deps each),
  stable `Plan::id` (domain `orch-plan`, sorted-key canonical JSON). References in a
  plan are `darm://ctx/...` strings. Prompts carry references, never content.
* **Retries**: `max_attempts <= 5`, exponential backoff with deterministic jitter
  `hash(run, task, attempt) mod base`, capped. Never retried: `PolicyDenied`, `Invalid`,
  `BudgetExceeded`, `Cancelled`. A non-idempotent tool is retried only on `Busy`.
* **Budgets** (`Ledger`): reserve worst-case cost before an effect is emitted, settle
  with the actual cost; any overflow or excess fails closed, also on the last task. A
  model call that fails still counts as a call. A plan budget is clamped
  to the operator ceiling and the hard ceiling.
* **Grants**: run grants = operator grants narrowed by the plan (`attenuate`: every
  requested capability must be covered, else the whole plan is denied). Task grants
  narrow the run's; sub-plan grants narrow the supervisor's. Wildcard only as a
  trailing `.*` on namespaces. An empty request means no authority (the
  `darm_orch_run` tool fills in the operator defaults for convenience).
  No shell, filesystem, URL or network capability exists. `DefaultPolicy`: unknown
  tools denied, side-effecting tools need approval, args <= 16 KiB and depth-bounded.
* **Journal**: checksummed frames (`FileJournal`: 0600, symlinks refused, 64 MiB cap,
  torn tail dropped, mid-file corruption fails closed). All state changes are journal
  events applied by one deterministic function; `recover` replays them. Attempts in
  flight at a crash are re-queued if idempotent, failed otherwise. Grants the operator
  has withdrawn since are dropped from replayed runs, whose work then fails if it needs them.
* **Recall loop** (`RecallLoop`): formulate, execute (deterministic engine of
  darm-context), evaluate, reformulate; default 15 iterations, hard cap 32; model
  output is strict JSON (<= 64 KiB, depth <= 32, `deny_unknown_fields`); bad output
  costs an iteration.
* **Supervisor splice**: `complete_plan` parses a sub-plan strictly, requires grants
  covered by the supervisor's, caps counts and spawn depth (2), and rejects the whole
  sub-plan on any violation, which fails the supervisor task. The plugin removes one
  code fence around the model's JSON and nothing else.
* `mcp`: a transport-free JSON-RPC handler (read-only tools). Not tested with a real
  MCP client.

## Plugin glue

| Area | What |
|---|---|
| Tools | `darm_context_{put,resolve,list,forget,ingest,query,audit,anchor,status}`, `darm_vector_{create,upsert,search,remove,commit,status}`, `darm_cortex_status`, `darm_orch_{run,status,result,cancel,approve,list}` |
| Chat | `darm.ctx` (namespaces) and `darm.ctx_required`: references in `user` messages are expanded (fenced, budgeted) before routing; `system`/`assistant` text is never expanded; a namespace not in `DARM_CTX_API_NAMESPACES` is 403; unresolved with `ctx_required` is 424; a namespace with `remote_inference=false` restricts the turn to local models (403 if none). `darm.namespace=_ctx` is rejected (also in `darm_memory_store` and `darm_memory_search`). Response header `x-darm-ctx`. |
| Scribe | with `DARM_CTX_SCRIBE_NAMESPACE`, a successful exchange is archived as a segment (no model; `darm.remember=false` opts out). |
| Anchoring | `anchor_namespace`: signed head -> `anchor_record` -> `DarmNode::remember` into `_ctx` (Mesh scope), only for `Mesh` namespaces owned by this node, <= 1/namespace/60 s and 8/min; the epoch is persisted before signing. `NodeAnchorView` implements `AnchorView` over the memory store and ledger. |
| Channel | `darm.ctx.v1` declared when the fabric is on; `on_channel_message` decodes (size-bounded) and calls `CtxSync::handle`; `ticker` runs sweep, `CtxSync::tick`, due anchors and `orch_ops::drive`. Unsealed (S2). |
| Locks | order `SharedNode` then `SharedCtx`; never across `.await`; poisoned lock is an error. |

## Running a plan

`darm_orch_run` starts the run and returns once it stops or `wait_ms` is over (at most
20 s, default 0); the run goes on in the background and `darm_orch_status` follows it.
`darm_orch_approve` waits up to 20 s in the same way. Independent tasks run at the same
time, up to `DARM_ORCH_CONCURRENCY` per run.

## Configuration (environment)

`DARM_CTX` on|off (on) · `DARM_CTX_MAX_BLOB_BYTES` · `DARM_CTX_MAX_TOTAL_MB` ·
`DARM_CTX_POLICY_FILE` (JSON `{"namespaces": {...}}`; default: every namespace closed,
local only) · `DARM_CTX_API_NAMESPACES` (comma list; default none) · `DARM_CTX_REPLICAS`
1..=5 · `DARM_CTX_SYNC` off|mesh (default: only namespaces whose policy is Mesh) ·
`DARM_CTX_ANCHOR_INTERVAL_S` >= 30 (300) · `DARM_CTX_BUDGET_CHARS` (24000) ·
`DARM_CTX_SCRIBE_NAMESPACE` (off) · `DARM_VECTOR_MAX_RECORDS` · `DARM_VECTOR_MAX_MB` ·
`DARM_CORTEX` on|off (on) · `DARM_ORCH` on|off (on) · `DARM_ORCH_MAX_RUNS` 1..=8 (2) ·
`DARM_ORCH_CONCURRENCY` 1..=8 (4) · `DARM_ORCH_GRANTS_FILE` (JSON list of capabilities) ·
`DARM_ORCH_TOOLS_APPROVAL` (extra tools needing approval). Numbers clamp to hard
ceilings; unparsable values stop startup naming the key.

## Known gaps (v1)

* The model-driven `Recall` task executor is not wired in the plugin (the loop itself
  is tested); `Recall` tasks fail with `Invalid`.
* `Llm` tasks need `route.model_prefs[0]`; tier / pheromone routing hints are not mapped.
* `darm_memory_store` can be granted but is not in the tool registry, so a task that
  uses it fails.
* Cortex counters are not persisted; DeltaBatches are not exchanged across nodes.
* `darm_context_resolve` does not start peer fetches; replication runs from the ticker.
* Multi-node behaviour and MCP clients are unverified (PLAN.md section 10). On real
  models (one node), chains, parallel branches, approvals, cancelling, grants, budgets,
  a kill mid-run and hostile plans were tested. Sub-plans worked from an 8B model;
  2B and smaller models wrote invalid JSON or copied it wrongly, which is refused.
* A task re-queued after a crash can fail if its model is still loading; give such
  tasks a `retry`.
