# darm-harness: Harness² built into DARM-ANN-LLM

[Harness²](../harness2/README.md) (vendored, Apache-2.0) refines the
*harness* around a model (system prompt, guardrails, memory, tool guidance,
subagents, skills, scripts, plugins) without touching model weights. It has
two recursion levels: **task-level** (Propose–Probe–Compose on the current
task) and **harnessing-level** (a persistent improvement library).

`darm-harness` makes it part of the DARM-ANN-LLM design:

```text
                     ┌──────────────── harness^(n) tower ────────────────┐
   seed guidance g_n │ level n meta-improver  ─refines→  g_(n-1)          │
                     │   …                                                │
                     │ level 2 meta-improver  ─refines→  g_1              │
                     │ level 1 harness² run   ─refines→  execution harness│
                     └───────┬───────────────────────────┬────────────────┘
   mesh OpenAI API (:3131/v1, also :9337/v1)       DARM operations (:3131/api/plugins/darm)
   solver=darm · improver · selector ·      memory: lessons in namespace "harness2"
   judge (different model) · meta           compute pool: "harnessing" jobs, signed receipts,
   → pooled CPUs/GPUs/phones across the mesh   ledger ComputeCommit (proof of useful work)
```

| Piece | What it does |
|---|---|
| `mesh` | Hardened client for one node: OpenAI API and `darm_*` operations. HTTP only to loopback, HTTPS otherwise; no redirects; size caps; operation allow-list; token only from an owner-only file. |
| `roles` | Assigns harness² roles to *different* mesh models. The solver prefers the `darm` model (memory recall, pheromone routing). The judge avoids the solver's and improver's models, since a model judging its own work is correlated evidence (DARM-ANN Paper 2). Generates `HARNESS2_*` settings and an OpenCode provider (`mesh/<model>`). |
| `tower` | **harness^(n)**: level ℓ refines the guidance (harness) of the improver at level ℓ−1; level 1 is a real harness² run. The top guidance is the human seed. A candidate wins only on a strictly better score, so a level is never worse than its incumbent. Hard caps: depth ≤ 4, runs, rollouts and wall time. |
| `meta` | Meta-improver on a mesh model; only a fenced block of its reply is used, cleaned and size-capped. |
| `library` | Pushes harness² library lessons into DARM memory (local, or shared over the quorum ledger with `--share`) and recalls them as *untrusted* data for the next tower. The `darm` chat model recalls them too. |
| `probes` | Attests rollouts as a `harnessing` compute job: shard inputs are rollout ids, outputs are rollout fingerprints, receipts are signed by the node, and a complete tally commits on the ledger. |

The Rust side adds the `harnessing` workload kind (code 6): nodes that list
it in `DARM_WORKLOADS` advertise that they run harness² rollouts, and the
compute pool can plan and verify that work like any other.

## Install

```bash
python3.12 -m venv .venv && . .venv/bin/activate
pip install -e 'darm/harness2[render]' -e darm/harness
```

Standard library only, plus the vendored Harness². Always install Harness²
from this checkout as shown, never `pip install harness2` from a package
index: that name is not published by its authors (dependency-confusion risk). Model-backed benchmark
runs additionally need what [Harness² setup](../harness2/docs/SETUP.md) lists
(Node.js 20+, OpenCode, the benchmark dependencies; Docker for WorkBuddy).

## Use

```bash
# Offline, no models: watch recursion depth make the difference.
darm-harness demo --depth 2 --output /tmp/h2   # best score 0.000
darm-harness demo --depth 3 --output /tmp/h3   # best score 1.000 after 4 harness² runs

# Against a running node (mesh-llm serve --model <model>; DARM is on by default).
# darm-harness talks to the console port, http://127.0.0.1:3131 by default:
darm-harness roles                              # which model does what
darm-harness opencode-config --out ~/.config/darm/opencode.json
eval "$(darm-harness env --opencode-config ~/.config/darm/opencode.json)"
harness2 --bench jb --k 1 --mode parallel --max-tasks 1   # harness² on mesh models

# harness^2 over a benchmark domain, seeded with lessons from the network:
darm-harness tower --bench lab --domain antitrust-competition --depth 2 \
  --max-tasks 2 --max-runs 4 --recall --output runs/tower

# Keep what was learned, and prove the work:
darm-harness sync --library runs/tower/tower/eval-000-*/library [--share]
darm-harness attest --executions <harness² executions dir>
```

Set `DARM_MESH_URL` for a non-default node and `DARM_MESH_TOKEN_FILE` (mode
0600) if the node needs a bearer token. `attest` needs a node that accepts
harnessing work, which is not the default. Start it with `DARM_WORKLOADS=inference,embedding,harnessing`.

## Practical use cases

- **Self-improving team assistant.** A small office mesh (a GPU desktop plus
  laptops) runs JobBench-style professional tasks; harness lessons are
  shared over the ledger so every node's `darm` model gets better at the
  team's recurring work.
- **Legal / compliance drafting with an independent judge.** LAB-style tasks
  with the solver and the judge on different models, the judge's verdicts
  kept separate from the model being judged.
- **Edge fleets.** Phones and edge boxes contribute rollouts (`harnessing`
  workload) while charging, and the ledger records who did what work.
- **Harness research.** Compare harness^1 vs harness^2 vs harness^3 on the
  same tasks under fixed budgets; every run, choice and score is in
  `tower.json`.

## Limitations, and how to work around them

| Limitation | Workaround |
|---|---|
| Harness² is Python driving OpenCode/Codex (Node), so it runs beside the Rust node, not inside it. | It talks to the node through the mesh's own APIs; any node with Python 3.12 can run it, and the node advertises the work (`harnessing`). |
| Model-backed runs cost money/compute, and cost grows like `(k+1)^(n-1)` harness² runs. | Start with `demo`, then `tower --depth 2 --max-tasks 1 --max-runs 2`; use local mesh models (no per-token cost); budgets stop safely and keep the best so far. |
| Without ground truth, the default tower score (`AdoptionScorer`) is a proxy: it shows the process worked, not that the harness is better. | For benchmarks, score with the benchmark judge (`harness2-judge`) on a held-out split; programmatically pass a `scorer=`. |
| Shards assigned to other nodes need those nodes to re-run them; automatic shard dispatch over `darm.v1` is not built yet. | Attest local work with the default `sync_class=tight`; for cross-checking, run the same tasks on another node and compare fingerprints. |
| Recalled lessons and meta-model output are untrusted text. | They are only ever given to models as data, labelled untrusted, cleaned and capped, never executed. Rollouts execute harness scripts: run benchmarks in harness²'s sandboxed substrates / containers, never on a node holding validator keys. |
| The improver and meta agents run on the host with your user's permissions, and harness² reads harness trees with `rglob`, which follows symlinks (a model-authored symlink can pull host files into its context). | Run `darm-harness tower` and `harness2` inside a container or VM with only the run directory mounted, without SSH keys, cloud credentials or validator keys. |
| Harness²'s Codex `bridge` (`harness2-bridge`) gives every client its master key; bound to `0.0.0.0` for WorkBuddy containers, code running in those containers can use the proxy's cloud credentials. | Keep the bridge on `127.0.0.1` unless you need containers; when you do, run it on a dedicated host/network with throwaway credentials. Prefer pointing Codex at the mesh (`darm-harness env` sets `HARNESS2_CODEX_BASE_URL`), which needs no cloud key. |
| WorkBuddy-Bench's runner (`darm/harness2/third_party/wb_runner`) carries Tencent's own, non-OSI license, which excludes use in the EU. | Use JobBench or LAB instead if that license does not fit you; have it reviewed before redistributing builds that include it. |
| Harness² benchmark data (JobBench, LAB, WorkBuddy) is downloaded from upstream repositories at setup time. | `harness2-setup <bench>` pins exact commits (see `darm/harness2/dependencies/PINNED.md`); review and run it on a machine with network access. |
