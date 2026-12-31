# Guide: from nothing to a running council

One machine, seven models of different families, one address to ask. Every step
here was done on a 4-core CPU with 16 GB of memory and no GPU. For joining
networks, or using one model or an API key, see the [quickstart](QUICKSTART.md).

```text
your question ─► darm ─► decision router ─┬─ arithmetic          computed, no model
                                          ├─ seen before         stored answer, rechecked
                                          ├─ simple              small model, checked by others
                                          ├─ hard                strongest model, checked by all at once
                                          └─ still not agreed    council, tier by tier
```

## 1. Build

```bash
just build                                 # the node (see CONTRIBUTING.md for what it needs)
cargo build --release -p darm-child        # child models and the studio
darm/deploy/bitnet/setup-bitnet.sh build   # pinned BitNet and the model server, checksum-verified
export DARM_LLAMA_SERVER=~/.mesh-llm/bitnet/src/build/bin/llama-server
```

The model server is compiled for the CPU it is built on. On a different type of
machine, build it again: a copy can crash at start.

## 2. Add models

Download GGUF files from sources you trust and pass their published SHA-256. A
file that does not match is refused.

```bash
darm-child add bitnet-b1.58-2b --gguf ~/.mesh-llm/bitnet/models/ggml-model-i2_s.gguf \
  --chat-template darm/deploy/bitnet/chat-template.jinja --repeat-penalty-milli 1150
darm-child add granite-3.3-2b --gguf granite.gguf   --rank deliberative --sha256 <hash>
darm-child add gemma-2-2b     --gguf gemma.gguf     --rank deliberative --sha256 <hash>
darm-child add ministral-3-8b --gguf ministral.gguf --rank consolidator --sha256 <hash>
```

| Tier | Rank | What to put there |
|---|---|---|
| Lower | `reflex` | the smallest models: quick, often wrong |
| Middle | `deliberative` | 2 to 3 billion parameters, able to judge an answer |
| Upper | `consolidator` | your strongest model |

**Different families matter more than more models.** A model never checks its own
answer, nor does a copy of it, and models from one family share mistakes. A safetensors
directory works too: `--safetensors DIR`.

## 3. Start

```bash
darm-child studio     # prints a private link; press Start there, or run: darm-child serve
DARM_COUNCIL=opt-in DARM_ROUTER=on \
DARM_COUNCIL_CHILDREN=~/.mesh-llm/darm/children/children.json mesh-llm client
```

In the studio you move models between tiers and groups, and set the council and
router. Restart the node to apply placements.

## 4. Calibrate

Press **Calibrate** in the studio. Every model answers questions with known
answers and judges the answers of the others. From then on a vote counts for as
much as that model's record says. Do this before trusting the router: without a
record it only knows which tier a model is in. Forty questions and seven models
took about an hour and a half here. It has to be repeated only when models change.

## 5. Ask

```bash
curl -i http://localhost:9337/v1/chat/completions -H 'Content-Type: application/json' -d '{
  "model": "darm",
  "messages": [{"role": "user", "content": "A pen and a book cost 11 euros. The book costs 10 more than the pen. What does the pen cost?"}],
  "darm": {"council": true}}'
```

The `x-darm-router` response header says how the answer came about:

| Header | Meaning |
|---|---|
| `path=exact` | computed, no model involved |
| `path=recall;verified=true` | a stored answer that other models have just approved again |
| `path=solo;verified=true` | one small model, approved by others |
| `path=direct;verified=true` | the strongest model, approved by others |
| `path=direct;verified=false` | the strongest model, **nobody else agreed** |
| `path=council;settled=true` | the council decided |
| `path=council;settled=false` | the council's best answer, **no agreement** |

Streaming replies do not carry this header. `verified=true` means that different models agreed. It does not mean that the
answer is true. Treat the two `false` rows as unchecked.

If an answer was wrong, say so in the next message, or call
`darm_council_feedback` with `"helped": false`. The stored answer is then forgotten.

## 6. Give agents a plan

A plan is a set of tasks with dependencies. What a task may do is granted, never
assumed: nothing is allowed until `DARM_ORCH_GRANTS_FILE` names it.

```bash
echo '[{"cap": "model", "prefix": ""}, {"cap": "read_ns", "ns": "orch.*"},
       {"cap": "write_ns", "ns": "orch.*"}]' > grants.json
# restart the node with DARM_ORCH_GRANTS_FILE=$PWD/grants.json

T=http://localhost:3131/api/plugins/darm/tools
call() { curl -s "$T/$1" -H 'Content-Type: application/json' -d "$2"; }
text() { call darm_context_put "$(jq -n --arg t "$1" '{namespace: "orch.demo", content: $t}')" | jq .ref; }

run=$(call darm_orch_run "$(jq -n \
  --argjson risk "$(text 'Name one risk of moving house in winter. One sentence.')" \
  --argjson gain "$(text 'Name one benefit of moving house in winter. One sentence.')" \
  --argjson both "$(text 'Weigh the two points below in two sentences.')" '
  def ask($id; $text; $model): {id: $id, kind: {kind: "llm", prompt: {template: $text},
    route: {model_prefs: [$model]}, max_output_tokens: 80}};
  {plan: {name: "move", namespace: "orch.demo", tasks: [
    ask("risk"; $risk; "granite-3.3-2b"),
    ask("gain"; $gain; "gemma-2-2b"),
    (ask("weigh"; $both; "ministral-3-8b") | .deps = ["risk", "gain"]
      | .kind.prompt.inputs = [{name: "risk", source: {from: "task", task: "risk"}},
                               {name: "gain", source: {from: "task", task: "gain"}}])]}}')" | jq -r .run)

call darm_orch_status "{\"run\": \"$run\"}" | jq '.state, .tasks'
# once the state is "succeeded" (about a minute with these models):
call darm_orch_result "{\"run\": \"$run\", \"task\": \"weigh\"}"
```

The run goes on in the background, here with `risk` and `gain` at the same time.
Plans survive a restart, and a budget stops them. A `plan` task lets a model write
further tasks within the same grants. In our tests the 8B model wrote valid ones and
a 2B model did not; those are refused. Details: [orchestration](FABRIC-ORCHESTRATION.md). Agents that improve
their own harness are described in [Harness²](../harness/README.md).

## 7. Security

- **Keep it on loopback.** The API has no login. Models and the studio only
  listen on 127.0.0.1, and the studio's link carries its key.
- **On a shared network** set `--trust-policy allowlist` with the owners you
  trust ([ownership and admission](../../mesh/docs/MESHES.md#private-ownership-and-trust)).
  LAN discovery alone is not access control.
- **Stored text is untrusted.** Memories and context are fenced before a model
  sees them, but small models can still obey text inside them. Never let a
  model's answer trigger something irreversible without approval.
- **Forgetting** reaches nodes that were away once they reconnect. A node that
  never returns keeps its copy.
- Decisions, skills and memories are owner-only files under `DARM_DATA_DIR`. An
  edited decision log stops startup.

## 8. What to expect

The router's worth is that it computes sums, reuses checked answers, and tells you
which answers nobody confirmed. It has **not** been shown to know more than its best
member: on 36 unseen questions it got 30 right and the 8B model alone 32, in half
the time. `verified=true` is a hint, not a guarantee: 91% of verified answers were
right, and 78% of the others. Measured results, including where it loses, are in
[verification status](FABRIC-COUNCIL.md#verification-status).

## 9. When something is wrong

| You see | Do |
|---|---|
| "no council members" or only some models | the children are still loading: `curl localhost:9337/v1/models` |
| Always `path=council` | not calibrated, or fewer than two capable models of different families |
| Model server exits at once | it was built on another CPU type: run `setup-bitnet.sh build` again |
| Out of memory | remove a model. Seven need about 11 GB, mostly the 8B one |
| The node hangs at start with `--join` | the token's node is unreachable: startup keeps trying for a while |

Reference: [council and router](FABRIC-COUNCIL.md) ·
[orchestration](FABRIC-ORCHESTRATION.md) · [memory and security](../README.md)
