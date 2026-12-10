# darm-cortex: tiered nested memory (engineering design)

This is an engineering design. It stores counters, weights and hashes. It is not a model of cognition, and nothing here shows that pathways improve retrieval. The only measurements are the tests in `darm/crates/darm-cortex/tests`; no learning-quality or performance benchmark exists.

## Tiers

| Tier | Type | Commits to |
|---|---|---|
| 0 working | `WorkingWindow` (token-bounded, oldest out; evicted items must be archived by the caller) | nothing |
| 1 episodic | `SegmentChain` / `ChainLink{prev, seq, segment, blob, at_ms}`, domain `cortex-link` | segment id, blob id |
| 2 associative | `Cortex` (16 shards) producing immutable `Snapshot`s | edges over segment, concept, vector-record ids |
| 3 consensus | `Checkpoint{epoch, graph_root, chains_root, vectors_root}`, `root()` for `NamespaceHead::cortex_root` | `Snapshot::promoted_root`, `named_root` over chain heads and vector collection roots |

`graph_root` is the promoted-edges root. `Snapshot::root` (all live edges) is what the audit log records per query. A chain's last link can be edited without breaking a later `prev`, so `SegmentChain::verify` returns the head and the caller must compare it with the anchored head.

## Learning state

State is a grow-only set of counters keyed `(edge, origin, epoch, cause)` holding `total_milli`. Merge is per-key `max` (commutative, associative, idempotent). Each stored value is clamped on write to `per_origin_edge_epoch_milli`, which is itself order independent. Everything else is a pure function of the counters and an epoch number, computed in `advance_epoch`:

1. Take counters with `epoch <= E` and `E - epoch < horizon` (older ones contribute exactly 0 and are garbage collected).
2. Budgets, applied here and not at insert so arrival order cannot matter. Stage 1 per `(origin, epoch)` in ascending `(edge, cause)` order: at most `per_origin_edges_per_epoch` distinct edges, `per_origin_epoch_milli` in total, `per_origin_edge_epoch_milli` per edge (all causes). Stage 2 per `(edge, epoch)` in ascending origin order: `per_edge_epoch_milli` over all origins.
3. Weight at `E` = sum over epochs of `(accepted_sum * decay_q32[E - epoch]) >> 32`, saturating at `Weight::CAP` (10 000). The Q32 table is `f_{k+1} = (f_k * decay/1024) >> 10`, integers only.
4. Create (sticky within the horizon): at some epoch `c <= E`, accepted events in `(c - window, c]` (accepted milli / `reinforce_milli`) reach `create_threshold` and come from at least 2 distinct counters. The skeleton asked for 2 distinct (segment, session) contexts; observations carry no context, so "2 distinct counters (origin, epoch, cause)" is used instead.
5. Live at `E` = created and weight at least `prune_floor_milli`. Prune = not live. Promoted = live-created and weight at least `promote_milli` for `promote_epochs` consecutive epochs `E-n+1..=E`. Demote = promoted before, not now.
6. Snapshot root = Merkle root over `cortex-edge` leaves (canonical edge + weight), ascending.

No floats, no clock, no randomness. `advance_epoch(now_ms)` stores the caller's timestamp in the snapshot but never hashes it.

## Concurrency

- 16 shards by `first byte % 16` of the lower endpoint; an edge and its endpoint reference counts live in that one shard, so a write takes one shard lock (adjacency exists only inside snapshots). The node cap sums per-shard distinct nodes, so it is conservative and never exceeds `max_nodes_total`.
- Lock order, everywhere: origin-budget mutexes (16, ascending), then shard `RwLock`s (ascending), then leaf locks (`quarantined`, `latest`, `history`) never held while taking another. `observe` and `merge` take one budget mutex and one shard at a time. `advance_epoch`, `explain`, `quarantine_and_rebuild` take all of them; writers pause while they run.
- Readers use `Arc<Snapshot>` (immutable). Taking the pin reads one `RwLock` pointer cell. No reader touches a shard.
- Poisoned locks return `CortexError::Corrupt`; no `expect` or `unwrap` in library code (enforced by a test that scans the sources).
- Result is deterministic across thread interleavings while no abuse budget is exceeded. The one interleaving-dependent case is the hard memory bound on new counters (`per_origin_edges_per_epoch * 3` distinct keys per origin and epoch, `max_edges_total`, `max_nodes_total`, 65 536 counters per edge): which counters are admitted first-come when an abuser exceeds it. That affects only the abuser's own surplus and the caller gets `RateLimited` or `LimitExceeded`.

## Trade-off: reproducible per epoch, not retroactive

For a fixed `(profile, catalog root, epoch)` the result is exactly reproducible from the retained snapshot (`retain_epochs`, default 8, max 64). Learning continues, so the next epoch can change results, and a query pinned to epoch E does not see later learning. Merging an old-epoch counter after epoch E was built changes the next snapshot, not E. Beyond the retention window an old snapshot is only recomputable from counters that have not yet been collected (within the decay horizon). Indefinite re-execution of old pathway-assisted queries is not claimed; the audit log still proves what was asked and returned.

## Poisoning controls (what the code enforces)

| Control | Where |
|---|---|
| Reinforcement only from admitted, reputable origins (`ReputationView`, floor `min_reputation_milli`; unknown counts as whatever the view returns) | `observe`, `observe_signed`, `merge` |
| Signature verified before any counter is merged (`SignedDeltaBatch::verify`); `observe_signed` verifies the author's signature over `(author, edge, cause, epoch)`, requires the open epoch, rejects a replay by digest | `merge`, `observe_signed` |
| Per-origin per-edge, per-origin per-epoch, distinct edges per origin, per-edge all-origin budgets (Sybils above the floor are bounded by the last) | `snapshot::apply_budgets` |
| Weight cap with saturation; decay; horizon collection | `snapshot`, `policy::decay_table` |
| Table caps | `max_edges_total`, `max_nodes_total`, counters per edge, evidence per `(origin, epoch)` |
| Audit trail | `Cortex::explain(edge)` lists each counter behind a weight with raw and accepted milli and its origin; `Cortex::evidence(origin, epoch)` lists digests of signed batches and signed events behind that origin's counters; plugin-level audit log holds the originating outcome events |
| Quarantine and rebuild | `quarantine_and_rebuild(origin)` removes the origin's counters, bars it (`Quarantined`), and builds the next epoch from the remaining counters; the earlier anchored epochs are not rewritten |
| Bounded decoding | `DeltaBatch::decode`, `SignedDeltaBatch::from_bytes`: size before parse, count before allocation, canonical (strictly ascending) form required |

Per-namespace limits are obtained by running one `Cortex` per namespace (the caps are per `Cortex`). There is no separate namespace-wide milli budget (see report).

## Namespace binding (cross-namespace replay)

`DeltaBatch` and `SignedObservation` carry a 32-byte `namespace` inside the signed bytes (`SignedObservation::sign` takes it). A `Cortex` is bound to one namespace with `Cortex::with_namespace` (default all zero) and rejects any record whose namespace differs, before merging anything. Reason: without it, a validly signed batch or observation made for one namespace could be replayed into another namespace's cortex, where the same identity may have reputation, and move pathways the signer never meant to touch. Because the namespace is covered by the signature it cannot be rewritten in transit. `export_local` stamps the cortex's own namespace.

## Unsolved

- A reputable origin can move an edge up to the caps every epoch for as long as it stays reputable. A patient identity that earns reputation and then abuses it is not detected, only bounded and attributable.
- Reputation is whatever the supplied view says; a bad view defeats the gate.
- Deterministic cap order favours edges that sort first when an origin exceeds its budget; an attacker cannot raise a weight above the caps this way but can choose which of its own edges win the budget.
- `observe` (unsigned, trusted local path) assumes the caller already verified the event. Wrong caller code defeats it.
- Poisoned content that legitimately attracts pathways: pathways only reorder candidates, policy still applies on every resolve; prompt injection through such content is not addressed here.
- Cross-node exchange is proven in-process only; no wire wiring, no network test.
- Memory in the worst case (edges x counters x horizon) was reasoned about, not measured.
