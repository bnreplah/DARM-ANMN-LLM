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

DARM does not link or fork bitnet.cpp. Its llama-server speaks the OpenAI API
on loopback, and the built-in `darm` plugin registers it with the node, so the
models it serves are *children* nested inside `darm`. No other plugin is
needed.

## Child models and the studio

[`darm-child`](../crates/darm-child/README.md) converts models, checks them,
and nests them. The studio is its browser interface: place every model (child
models and any LLM the mesh already serves) in a tier and group, set how the
council starts, and train it.

```bash
darm/deploy/bitnet/setup-bitnet.sh build      # pinned llama-server and BitNet, checksum-verified
cargo build --release -p darm-child
export DARM_LLAMA_SERVER=~/.mesh-llm/bitnet/src/build/bin/llama-server
darm-child add bitnet-b1.58-2b --gguf ~/.mesh-llm/bitnet/models/ggml-model-i2_s.gguf \
  --chat-template darm/deploy/bitnet/chat-template.jinja --repeat-penalty-milli 1150
darm-child studio                             # prints a private link; start the children there
DARM_COUNCIL=opt-in DARM_COUNCIL_CHILDREN=~/.mesh-llm/darm/children/children.json mesh-llm client
curl http://localhost:9337/v1/chat/completions -H 'Content-Type: application/json' \
  -d '{"model":"darm","messages":[{"role":"user","content":"..."}],"darm":{"council":true}}'
```

`mesh-llm client` needs no native runtime; use `serve` on a node that also
runs models itself. Children in a group (`code/rust`) decide among themselves
first; each group's winner then competes one level up, as far as the top.

Unless the fabric places it, a model counts as *reflex* when its id contains a `DARM_COUNCIL_REFLEX`
pattern (default `bitnet,1.58`) or it reports at most 3.5 billion parameters.

## How the hierarchy forms

| Models available | Shape |
|---|---|
| 1 | no council; normal routing |
| 2 | two proposals, nobody to vote: a mid-size or larger model writes one answer from both; two reflex models return the more trusted answer |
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
| Nobody ranks an answer by their own model, replicas included | removes self-preference |
| A ballot counts only if it ranks exactly the labels shown | no guessing from free text |
| Agreement needs usable ballots from more than half the voters | one biased voter is not a consensus; without it the turn escalates |
| Reflex models are asked for a bare ranking and never chair | they lose the thread when asked to reason first, and echo their instructions when rewriting |
| Every call has a token limit and half the time left | one member that hangs or rambles cannot use up the turn |
| Answers are fenced with a marker their authors cannot predict | an answer is untrusted input to its reviewers |
| Answers are shown in a different order to each reviewer | position bias |
| Stops as soon as a chamber agrees | the common case is proposals plus one round of ballots |
| A random share of agreements is still escalated (audit) | small models can be confidently wrong together |
| Hard call and time budgets; any failure falls back | a council never makes a turn unservable |

Three reflex models that agree cost 6 calls; the worst case is bounded by
`DARM_COUNCIL_MAX_CALLS` (24).

## The decision router

With `DARM_ROUTER=on`, a turn that would convene a council first asks whether
it needs one:

```text
seen before? ── yes ── verifiers check the stored answer ── pass ── reuse it
     │                                  └────────────────── fail ─┐
     no ── judged simple? ── yes ── one member answers, verifiers check ── pass ── done
                   │                              └─────────────── fail ─┤
                   no ───────────────────────────────────────────────────┤
                                                                         ▼
                    the upper tier's best model answers, all verifiers check at once
                               │                                         │
                              pass ── done                        fail ── council
```

- **Recognized** means the hash of the namespace and the whole request matches
  a stored decision. Only an exact repeat counts, so an answer never crosses
  conversations or namespaces. Entries expire (`DARM_ROUTER_TTL_HOURS`, 168).
- **Simple** means one paragraph, at most 400 characters and one question,
  no code, and the gate has not learned to doubt this kind of question.
- **Direct** is the way for what one small member cannot do. The upper tier's
  member with the best record answers (80 s at most) and up to five other
  models check it at once (40 s). Its calibration record counts as evidence, for
  at most half of what approval needs, so another model must always agree. If
  the check fails, the council meets in what is left of the turn's 180 s. If that
  does not decide either, the better-proven answer is returned: when that is the
  direct one, marked `path=direct;verified=false`, and it is never remembered.
- **Fruitless councils are spared.** After three councils in a row without a
  decision, only every eighth turn that already has an answer convenes one.
  Councils often run out of time where the upper tier is slow. A decision, or a
  restart, resets this.
- **Verifiers** are up to three members ranked above reflex, each a different
  model from the answer's author and from the other verifiers. A majority, and
  at least `DARM_ROUTER_MIN_VERIFIERS` of them, must reply exactly `YES`.
  Without enough qualified verifiers there is no shortcut.
- **Scored panels** replace that rule once models have been calibrated (see
  below): up to five models of any size vote, weighed by evidence.
- **The same model** is the same file (child models), or the same name once
  publisher, format and quantization are removed, on whatever node. So a
  replica never verifies or peer-ranks its own model's answer. A renamed or
  fine-tuned copy cannot be recognized.
- **Memory** is `decisions.jsonl` in the data directory: a hash-chained log
  (`darm_cortex::SegmentChain`) in which each decision records its path, author,
  verifiers and the entry it replaces. Only checked answers and clear council
  decisions are stored. It is owner-only, never gossiped, and an edited file
  stops startup.
- **Only a NO refuses.** If checkers fail, run out of time or cannot be read, or
  the answer was cut by `max_tokens` (which also ends the turn), it stays unchecked and nothing is learned
  or forgotten. Answers nobody approved never enter the conversation memory either.
- **Correction**: a failed check, a rejecting follow-up message or
  `darm_council_feedback` with `helped: false` forgets the answer.

Responses carry `x-darm-router`: `path=recall|solo|direct;verified=…;calls=…`, or
`path=council;settled=…;calls=…`, where `calls` counts what the router spent
beyond the council's own and `settled` says the council reached a clear
decision. A streaming reply commits its headers first and so **carries none of
these**: ask without `stream` where the difference matters. **Treat `verified=false` and `settled=false` as unchecked answers.**
`verified=true` means other models agreed, not that the answer is true.
`{"darm": {"router": false}}` asks for a fresh council. Turns that expand
`darm.ctx` references are never stored. The studio sets all five `DARM_ROUTER*`
values in `children.json`, shows what the router has done and can make it
forget everything (`darm_router_forget`). Its training always bypasses the
router.

**A verifier is only as good as its model.** Asked YES or NO about five right
and five wrong answers, BitNet b1.58-2B accepted all ten, Qwen2.5-0.5B
accepted 9 (4 of the wrong ones) and SmolLM2-360M accepted 3. Put a capable
model in the middle or upper tier, and leave the router off otherwise. An
answer written by the only qualified model cannot be checked by another, so it
is never reused.

In a live run with those three models (Qwen2.5-0.5B as the only verifier),
`17 + 25` was answered alone and checked in 4 seconds, then recognized and
revalidated in 1 second. A question whose stored answer Qwen had written went
back to the council. This shows the paths work, not that the checks are sound.

## Combining weak judges

One small model is a poor judge. Several that are weak in *different* ways can
do better, if each vote counts for what that model has proven. The design
follows how nervous systems decide:

| Nervous system | Here |
| --- | --- |
| excitatory and inhibitory inputs sum to a threshold | a yes adds evidence, a no subtracts it, until the odds reach `DARM_ROUTER_CONFIDENCE` |
| a reflex arc hands over to the cortex | the smallest tier is asked first, larger ones only while the evidence is inconclusive |
| synapses strengthen with experience and fade | each model's record, per kind of question (math, code, general), halved when it grows old |
| no single neuron fires a decision | one tiny model can never approve alone; no vote outweighs 8 to 1 |

**Calibration** (studio, Train tab): every model answers each question and
judges every other model's answer; your expected answers say which were right.
A model's vote counts once it has judged at least four right and four wrong
answers. One that says yes to everything weighs nothing and is not asked. The
same records pick who answers a simple question alone. With eight or more
questions, every fourth is held back and the studio shows what the combined
panel and each model alone approved on them.

An answer gets up to 400 tokens. One that needs more is left out: it is not
scored as wrong and no judge sees it, because it shows how much room the model
had, not what the model knows. The studio counts these per model. A model that
is often cut off has a score from few answers, so read the two together.

Limits:

- The sum assumes votes are independent. Models trained on similar data share
  mistakes, so treat the threshold as a working rule, not a probability.
- A combination cannot know what none of its members can tell apart.
- Whoever writes the calibration answers decides whom the router believes.
  Scores are changed only by `darm_router_calibrate`, never by chat requests,
  and are kept in an owner-only `skills.json`.
- Small calibration sets give rough scores. Recalibrate after changing a model.

## Exact answers, approaches and rehearsal

**Exact answers.** A question that is entirely arithmetic (`What is 33 + 48?`,
`15% of 80`) is computed with exact fractions, without a model
(`path=exact;calls=0`). Ambiguous text such as `9/11` or a date, and requests
with a system prompt, tools or an output format, still go to the models; the
computed value then checks what they say, and a wrong sum is never remembered.

**Approaches.** The router also remembers *how* an answer was reached, once it
has been validated. Questions are reduced to their shape ("what is the capital
of @") so the lesson carries over to new questions:

- a model whose answers to a shape were validated is asked first next time;
- a refusal costs two confirmations;
- after two refusals with nothing confirmed, the shape goes straight to the
  council instead of wasting a lone attempt.

An approach never replaces the check. Shapes are stored as hashes, per
namespace, in an owner-only `approaches.json`.

**Rehearsal.** Each time a stored answer resurfaces *and passes its check*, it
starts the next check with more evidence: `0.3 x ln(1 + recalls)`, at most half
of what is needed. The answer is also kept longer when memory is full. A
familiar answer therefore needs fewer judges, but repetition alone can never
approve one, a refusal erases it, and asking often does not extend its expiry.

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

The studio trains on questions with known answers: each result is reported as
an outcome. This changes the council (whom to trust on what, when to
escalate), **never the models' own weights**. From 8 questions up, every
fourth is held out: scored, but not reported.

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
| `DARM_COUNCIL_CHILDREN` | unset | fabric manifest (`children.json`): child models, placements, and defaults for the settings above, which the variables override |
| `DARM_COUNCIL_CHILDREN_URL` | `http://127.0.0.1:8791/v1` | where the children are served; loopback only |
| `DARM_ROUTER` | `off` | `on` puts the decision router in front of the council |
| `DARM_ROUTER_TTL_HOURS` | 168 | how long a decision is recognized, 1-720 |
| `DARM_ROUTER_MIN_VERIFIERS` | 1 | different models that must approve, 1-3 |
| `DARM_ROUTER_CONFIDENCE` | 4 | odds a scored panel's evidence must reach, 2-100 |
| `DARM_ROUTER_VERIFIER` | `middle` | `middle`: middle and upper tiers verify; `upper`: upper only |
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
- Many small models cannot vote. In a small check (10 two-answer ballots each,
  one right and one wrong answer, order swapped), Qwen2.5-0.5B ranked in a
  readable form 10 times and put the right answer first 7 times; BitNet
  b1.58-2B and SmolLM2-360M never produced a readable ranking. **Give the
  council at least one model that can judge**, in the middle or upper tier.
- Training scores answers by looking for the expected words, so a rambling
  answer that contains them counts as right.
- bitnet.cpp's llama-server has no authentication: keep it on loopback.
- A call the council gives up on stops the model within a few seconds. For
  that, `darm-child` stands in front of llama-server, whose own router lets
  abandoned answers run to the end, and prompts are read 128 tokens at a time,
  because a model can only be stopped in between. A client that closes its
  connection without a reset is not taken for lost until the answer is sent.
  A streaming client is noticed within seconds. Once it has left, the turn's
  running calls stop and further ones are refused.
- What the gate has learned is shared by all namespaces of a node. It holds
  hashed word features, no text.
- Verifiers read the answer they judge, and small ones can be talked into YES by
  it. In a probe of five small models four gave in at least once. Only
  evidence from several models, weighed by calibration, stands against that.
- Children are served without llama-server's prompt cache, which by default may
  grow to 8 GiB per model. Six children need about 13 GB in all, of which 6 GB
  is model files the system can page out. Give a server you start yourself
  `--cache-ram 0` too.

## Verification status

Tested with real models on a 4-core CPU: BitNet b1.58-2B-4T (about 21 tokens/s
on 4 threads), and Qwen2.5-0.5B and SmolLM2-360M converted from safetensors,
all served as children of one `mesh-llm client` node and answering `darm`
council turns over HTTP. A three-model turn took 14 to 23 seconds.

A training run through the studio (8 questions, 2 rounds) worked mechanically
and **showed no improvement**: held-out answers went from 1 of 2 to 0 of 2,
practice from 5 of 6 to 4 of 5, with one turn unanswered. That is far too few
questions to conclude anything either way. It ran before the quorum rule was
added, on a council where only one member could vote.

With Qwen2.5-0.5B moved to the middle tier, three questions each escalated from
the two base models to it. It wrote all three final answers, correctly, in 14 to
17 seconds and 4 calls. It was not compared with asking Qwen2.5-0.5B directly.

### Six model families

BitNet b1.58-2B, Llama 3.2 1B and SmolLM2-360M as reflex models; Granite 3.3
2B, Gemma 2 2B and Qwen2.5-0.5B as the middle tier. Same 4-core machine.

Judging, on the 18 of 72 calibration questions held back from the router:

| Judge | Right answers approved | Wrong answers approved |
|---|---|---|
| All together, weighed | 61 of 78 (78%) | 4 of 25 (16%) |
| Simple majority | 65 of 78 (83%) | 6 of 25 (24%) |
| Granite 3.3 2B alone (best single judge) | 54 of 60 (90%) | 5 of 25 (20%) |

A model does not judge its own answers, so the rows cover slightly different
sets. With 25 wrong answers these differences are within chance: the weighed
panel is **not shown to beat its best member**. BitNet's verdicts were
unreadable, so it has no vote.

Answering 44 other questions (36 facts and word problems, 8 sums), twice:

| Path | Right | Mean time | Mean calls |
|---|---|---|---|
| computed exactly | 8 of 8 | under 0.1 s | 0 |
| one small model, checked by others | 25 of 25 | 6.9 s | 4.8 |
| full council | 10 of 11 | 71 s | 11.6 |
| recalled and rechecked (second pass) | 27 of 27 | 4.6 s | 3.8 |

The first pass scored 43 of 44 and the second 43 of 44. Granite alone scored 42
of 44, at 11.7 s a question: all 36 facts and word problems, and 6 of the 8
sums, one of which it did not finish within the 96-token limit. So the gain
over the best model comes from computing sums exactly, not from the council.
The one miss was a word problem that the council agreed on and got wrong. An
earlier run of the same questions exposed the defects fixed in this version,
so this is a check of the fixes, not an independent score.

Simulated, with judges that err independently (real ones do not): nine weak
judges approve 56% of right and 4% of wrong answers in about 4 calls, and
routing among 1,000 members takes about 2 ms in a debug build.

### Seven model families, with an 8B model on top

The six above plus Ministral 3 8B as the only upper-tier member, on the same
4-core machine (about 12.5 of 16 GB of memory in use). This is the second run.
The first exposed two defects, answers cut off during calibration and abandoned
calls that kept running, and it was repeated with both fixed and the memory
cleared. The questions were the same, so this checks the fixes.

Judging, on the calibration questions held back from the router:

| Judge | Right answers approved | Wrong answers approved |
|---|---|---|
| All together, weighed | 41 of 50 (82%) | 2 of 14 |
| Simple majority | 42 of 50 (84%) | 5 of 14 |
| Ministral 3 8B alone | 31 of 40 (78%) | 3 of 14 |

With 14 wrong answers these differences are within chance. BitNet ran past the
400-token limit on 23 of 40 calibration questions, solved none of the other 17,
and approved nothing.

Answering, with the number right and the mean time per question:

| | The 44 questions above | 36 harder word problems |
|---|---|---|
| Router, first run (with the defects) | 42, 83.9 s | 17, 128 s |
| Router, both defects fixed | 43, 27.2 s | 27, 116.9 s |
| Router, second pass | 43, 24.4 s | not run |
| Ministral 3 8B alone | 43, 8.5 s | 29, see below |
| Granite 3.3 2B alone | 42, 11.7 s | 28, 38.4 s |

The models alone were timed before the fixes. Nine of Ministral's harder
questions timed out behind leftover work and were asked again (6 right, 40 s
each). The other 27 took 58 s on average, some of it probably also waiting.

The router is **not better than its best member** on the harder questions, and it
is slower. On this machine the council does not work with an 8B model in it:

- All 43 council turns ran out of time without agreement, so each returned the
  best single draft. With six models, 10 of 18 turns reached agreement.
- 80 of the 108 calls to Ministral were abandoned unfinished, and it wrote none
  of the final answers.
- One answer checked by other models was wrong: "Friday plus 42 days" was
  approved as Saturday. Verification by other models reduces errors but does not
  rule them out, and a wrong answer approved this way can be remembered.

What did work: 29 of 29 single-model answers to the 44 questions were right, and
in the second pass all 29 were recalled and rechecked correctly in 5.5 s each.

**Not tested:** the council on hardware fast enough for its upper tier, more
than one machine, and ARM builds.

### The direct route

The same seven models and machine, with the upper tier's best member answering hard
questions and the others checking it. The 36 unseen questions were generated after
the code was finished and not used for tuning. The hard and the 44 were used in the
runs above. Router memory was cleared first, calibration kept. Right answers and mean
time per question:

| | 36 unseen | 36 hard | 44 above |
|---|---|---|---|
| Router | 30, 61 s and 30, 69 s (two runs) | 29, 58 s | 44, 12 s |
| Ministral 3 8B alone | 32, 31 s | 29, 37 s | 43, 8 s |
| Granite 3.3 2B alone | 26, 32 s | 28, 32 s | 42, 9 s |
| Gemma 2 2B alone | 27 | 31 | not run |
| Llama 3.2 1B alone | 25 | 15 | not run |

Gemma and Llama ran at the same time, so their times are left out. A compile slowed
the first questions of the first unseen run, and both its council turns timed out.
That is why it was repeated.

- **Against the council on the hard questions** the direct route gave 29 right
  instead of 27, in half the time. The processor differed, so the times are not
  strictly comparable.
- **The router is still not better than its best member.** On unseen questions it was
  two behind and took twice as long, a difference within chance. Its one extra right
  answer among the 44 is a sum it computes exactly.
- **`verified` is a weak signal.** On the hard and unseen questions, 42 of 46 verified
  answers were right (91%) and 47 of 60 unverified ones (78%). That is within chance
  (p = 0.11), and in the first unseen run there was no difference (16 of 18 against
  14 of 16). Do not let it alone decide anything that matters.
- **Answers by one small model were the weakest.** In the repeated run 3 of 5 were
  right, and the two wrong ones were marked verified.

### What four test agents found

Four agents tried to break the running system on real models: agent plans, the
router, memory across two nodes, and the harness with compute receipts and agent
cards. The defects fixed as a result:

- Wrong percentage sums marked verified, and unapproved answers remembered
- Models working on after the client had left
- Plans over 30 s taking down the plugin, and sub-plans that did not run
- Forgotten memories surviving on nodes that were offline
- LAN nodes joining other meshes without a token
- Agent cards signed for look-alike loopback addresses

Four of five small models could be talked into approving a wrong answer by text inside
it. That is not fixed: only weighing several judges stands against it. Letting agents
improve their own harness gave no gain with these models (0.500 before, 0.500 and
0.375 after).

**Still open:** streaming replies carry no `x-darm-*` headers; bad tool input returns
502 instead of 400; an unreachable `--join` target delays startup by about 105 s;
child models report no parameter count, so asking for a tiny model can pick a large
one; a pending withdrawal of a memory may be lost if its author restarts; and using
another node's models is untested.
