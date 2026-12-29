# Council: small models deciding together, larger ones when needed

A `darm` turn can be answered by a council instead of one routed model. This
is an engineering design with tests; **no measurement shows yet that a council
answers better than a single model**, and it always costs more model calls.

## Where BitNet fits

[bitnet.cpp](https://github.com/microsoft/BitNet) runs 1-bit (ternary) models
on CPUs. That makes it the cheap, plentiful base of the hierarchy: nodes and
boards without a GPU can hold a seat.

```text
            upper council      largest models on the mesh (GPU nodes)
                 ▲             consulted on doubt, audit or gate
            chambers           mid-size models
                 ▲
            base chambers      reflex: BitNet 1-bit and other small models (CPU)
                 ▲
            ternary gate       1,024 ternary weights per unit: who sits, whether to escalate
```

DARM does not link or fork bitnet.cpp. Its llama-server speaks the OpenAI API,
so it joins through mesh-llm's `openai-endpoint` plugin like any external
backend:

```bash
darm/deploy/bitnet/setup-bitnet.sh build          # pinned source, checksum-verified model
darm/deploy/bitnet/setup-bitnet.sh serve &        # 127.0.0.1:8791
mesh-llm plugins install openai-endpoint
darm/deploy/bitnet/setup-bitnet.sh plugin-config  # add to ~/.mesh-llm/config.toml
DARM_COUNCIL=opt-in mesh-llm serve
curl http://localhost:9337/v1/chat/completions -H 'Content-Type: application/json' \
  -d '{"model":"darm","messages":[{"role":"user","content":"..."}],"darm":{"council":true}}'
```

A model counts as *reflex* when its id contains a `DARM_COUNCIL_REFLEX`
pattern (default `bitnet,1.58`) or it reports at most 3.5 billion parameters.

## How the hierarchy forms

| Models available | Shape |
|---|---|
| 1 | no council; normal routing |
| 2 | two proposals; the chair synthesizes (nobody to vote) |
| 3-5 of one rank | one chamber |
| 6 or more of one rank | several chambers, their winners voting again |
| more than one rank | the highest rank is held back as the upper council |

One model replicated on many nodes is seated once before any replica, so it
cannot agree with itself into a majority unnoticed.

## The protocol

llm-council's three stages (propose, anonymized peer ranking, chair
synthesis), applied level by level, with these changes:

| Change | Why |
|---|---|
| Nobody ranks their own answer | removes self-preference |
| A ballot counts only if it ranks exactly the labels shown | no guessing from free text |
| Answers are fenced with a marker their authors cannot predict | an answer is untrusted input to its reviewers |
| Answers are shown in a different order to each reviewer | position bias |
| Stops as soon as a chamber agrees | the common case is proposals plus one round of ballots |
| A random share of agreements is still escalated (audit) | small models can be confidently wrong together |
| Hard call and time budgets; any failure falls back | a council never makes a turn unservable |

Three reflex models that agree cost 6 calls; the worst case is bounded by
`DARM_COUNCIL_MAX_CALLS` (24).

## The new layer: a ternary gate

`darm_council::ternary` is a single linear layer with weights in {-1, 0, +1},
after BitNet's `BitLinear`: saturating integer counters for learning, two bit
planes for inference, scored with `AND` and `popcount`. It has one unit that
decides "escalate?" and one per member that nudges who gets a seat (a mixture
of experts gate whose experts are whole models). A unit takes 1,280 bytes in
memory (256 for inference), against 4,096 for the same width in `f32`.

It is a gate, not a language model. Its input is feature-hashed words, so it
generalizes across shared vocabulary only, not meaning.

## Learning and self-correction

| Signal | Effect |
|---|---|
| Peers rank a member first or last | small change to its ballot weight |
| The next message rejects the answer, or `darm_council_feedback` | four times larger, plus gate training |
| The upper council overturns or confirms the base | trains the escalate unit |

Weights stay within 0.5-1.5, so no member outvotes two others; old history is
halved and counters saturate, so a member that changes is re-learned. The
council can only re-weigh the members it was given: membership, permissions
and configuration stay with the operator and, on the ledger, with validator
votes.

## Settings

| Variable | Default | Meaning |
|---|---|---|
| `DARM_COUNCIL` | `off` | `off`, `opt-in` (request sets `darm.council`), `always` |
| `DARM_COUNCIL_CHAMBER_SIZE` | 3 | 3-5 |
| `DARM_COUNCIL_MAX_MEMBERS` | 9 | base seats, 2-15 |
| `DARM_COUNCIL_MAX_CALLS` | 24 | per turn, 2-48 |
| `DARM_COUNCIL_AUDIT_MILLI` | 100 | share of agreements escalated anyway |
| `DARM_COUNCIL_CONSENSUS_MILLI` | 750 | share of ballot points that counts as agreement |
| `DARM_COUNCIL_REFLEX` | `bitnet,1.58` | model-id patterns for the reflex rank |

Responses carry `x-darm-council: id=…;levels=…;calls=…;escalated=…`, `usage`
sums every call, and `darm_council_status` shows the learned weights.

## Security notes and limits

- **Off by default.** A council multiplies cost and sends the prompt to more
  peers. Context namespaces that forbid remote inference still restrict it to
  local models.
- Turns with tools, images or audio are not deliberated.
- Fencing and strict ballots reduce prompt injection between members; they do
  not eliminate it. A persuasive wrong answer can still win.
- Anyone who can chat through a node can steer the scores through follow-ups;
  like memory outcomes, automatic scoring is off on a public mesh.
- Learned state is local (`council.json`, owner-only), never gossiped, and
  refused at startup if damaged.
- Small 1-bit models may often fail to produce a parsable ranking. Those
  ballots abstain and the turn goes to the chair or falls back; how often has
  not been measured.
- bitnet.cpp's llama-server has no authentication: keep it on loopback.

## Verification status

Tested: the protocol and learning with scripted replies; whole `darm` turns
with a fake host; bitnet.cpp built at the pinned commit, its llama-server
loading a random-weight I2_S model and answering over the OpenAI API.
**Not tested:** the real BitNet weights (the download was blocked where this
was built), a live mesh with the `openai-endpoint` plugin, ARM builds, and
answer quality.
