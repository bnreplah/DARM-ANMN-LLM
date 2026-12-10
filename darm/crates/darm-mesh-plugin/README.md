# darm-mesh-plugin

The built-in mesh-llm plugin that makes a mesh a DARM-ANN-LLM: the `darm` virtual model, `darm.v1` gossip, ledger block production and the `darm_*` operations. See [`darm/README.md`](../../README.md).

## Context fabric (this repository's fabric work)

New tools: `darm_context_*`, `darm_vector_*`, `darm_cortex_status`, `darm_orch_*`
(declared only when `DARM_CTX=on`, the default; orchestrator and cortex have their
own switches). The chat phase expands `darm.ctx` references in `user` messages only.
Channel `darm.ctx.v1` carries replication (unsealed in v1). Details and every
environment key: [`docs/FABRIC-ORCHESTRATION.md`](../../docs/FABRIC-ORCHESTRATION.md).
