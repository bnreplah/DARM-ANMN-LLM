# darm-vector: multidimensional, nested, committed vector database

`darm-vector` (crate under `darm/crates/darm-vector`) is a pure-Rust library: no network, no
`unsafe`, no randomness, no wall clock, no dependency beyond the workspace's `blake3`, `serde`,
`serde_json`, `thiserror` and `darm-core`. It holds new structured data (fabric collections); it
does not replace `MemoryStore` recall.

Status: implemented and tested as described below. Nothing here has been run on a real
embedding model, at scale, or on hardware other than the build sandbox. Numbers printed by tests
are measurements on small synthetic sets, not benchmarks.

## Model

- **Spaces** (multidimensional). A record carries named vectors, each in a declared space:
  - `Dense{dim, metric (cosine|dot|l2), levels, quant}`: float vector; `levels` are Matryoshka
    prefix sizes (ascending, last equals `dim`, at most 8). `quant = i8` is accepted in a spec but
    searched as f32 in v1.
  - `Sparse{vocab}`: strictly ascending `(index < vocab, value)` pairs, at most 256 non-zeros by
    default (hard 512). Score is the dot product.
  - `Multi{dim, max_vecs}`: up to 32 token vectors by default (hard 64), scored by MaxSim (sum over
    query vectors of the best dot product). Multi-vector is a rescoring stage only (see Search).
- **Nesting.** Collections are addressed by paths `a/b/c` (at most 8 segments of `[a-z0-9_-]{1,32}`,
  128 bytes, 64 children per node, 4096 collections per database). A child's effective spaces are
  its parent's plus its own; re-declaring an inherited space must be identical. Default attributes
  inherit and are overlaid by the child's, then by the record's own. Stored bytes (and so every
  hash) contain only the record's own attributes; filters and hits see the effective ones.
- **Isolation.** A query's scope is an exact collection or a subtree (`max_depth`, fan-out cap).
  Matching is by path ancestry, not by string prefix (`t/on` never matches `t/one`).

## Content addressing

`RecordId = Hash32::digest("vector-record", canonical bytes)`. Canonical bytes
(`darm_core::canonical::Canonical`, domain `vector-record`) list key, optional payload hash,
attributes (sorted), vectors (sorted by space name). Insertion order never matters.

**Float-determinism rule** (the one exception to "no floats in hashed data"):
1. NaN and infinities are rejected everywhere a vector enters (`NonFinite`).
2. `-0.0` is rewritten to `+0.0`; every other `f32` is hashed as its IEEE-754 bit pattern, big endian.
3. Sparse entries with value zero are dropped from the canonical form.
4. Search results and index structures are never hashed. `Hit::rank_key` is an `i64` (score in nano
   units) and is the only score that should be hashed or audited; `Hit::score_milli()` gives milli
   units. Scores are computed in `f64` in a fixed iteration order (IEEE multiply, add and square
   root are exactly rounded), then quantised; ordering uses only the integer key and the id.
   Unverified: bit-for-bit equality on CPUs other than the one the tests ran on.

## Commitments and proofs

`records_root = merkle::root(sorted RecordIds)`; `spec_hash` over the effective spaces, effective
default attributes and path; `tree_root` over path, `spec_hash`, record count, `records_root` and
the children's `tree_root`s sorted by name. One 32-byte `tree_root` pins a whole nested database.
Commitments depend on stored data only: not on indexes, restarts or `compact`.

`verify_indexed(root, leaf, proof, expected_count)` fixes S4: `darm_core::merkle::verify` ignores
`index` and `leaf_count`. `verify_indexed` replays the exact path shape of `merkle::prove` for
`(index, expected_count)`; the count must come from authenticated data. Rejects wrong index, wrong
or zero count, truncated or extended path, swapped sides, paths over 64. Use
`verify_record_in(&commitment, &proof)` (count from the commitment) for record proofs.

## Search

`VectorDb::search(&Query)`: flat (exact) scan, deterministic, bounded.
- Dense/sparse stages scan every record in scope that has the space and passes the filters.
- **Matryoshka**: `coarse_dim` (must be one of the space's levels) ranks by the prefix, keeps
  `k * oversample` candidates, then rescores them with the full vector; hits carry full-vector
  scores. One synthetic check printed recall@10 = 0.998 (2000 records, 64 dims, `coarse_dim` 16,
  oversample 4, seed 2024; the first 16 dims carry most of the signal by construction).
- **Multi-vector** stages rescore up to 1000 candidates drawn (interleaved by rank) from the other
  stages, or scan when the whole scope holds at most the collection's `flat_max` records; otherwise
  `Unsupported`.
- **Fusion**: `SingleStage`, or weighted reciprocal-rank fusion with integer weights:
  `sum(weight_milli * 1e9 / (k + rank))` (integer division).
- Order: `(rank_key desc, RecordId asc, collection path asc)`. Filters: `eq`, `in`, `not` on
  effective attributes (`not` passes records without the attribute).
- Work is bounded: a fixed multiply-add budget is checked before every scan (`LimitExceeded
  ("search work")`).
- Not in v1: IVF/HNSW indexes (PLAN stretch, cut), I8 quantised search, sharded search.

## Persistence

One append-only file `vector.log` (+ `vector.lock`) in the data directory; directory mode 0700,
files 0600; an exclusive lock refuses a second opener. Header `DARMVEC1 || u32 version`. Frame:
`u32 len || u32 len_check || kind || body || BLAKE3(kind||body)`; `len_check` makes a flipped
length distinguishable from a torn write. Replay re-validates every record and spec (a checksum is
not authentication). A torn tail (incomplete last frame, last frame with a bad checksum, or a tail
of zero bytes) is truncated; any other bad frame is `Corrupt` and nothing is skipped. A newer
version fails without touching the file. Lowering limits below existing data fails closed
(`Corrupt("replay: ...")`). `compact()` rewrites live data (parents first, records in key order) to a
temp file, fsyncs, renames, fsyncs the directory. Appends are not individually fsynced; call
`sync()`. A failed append is rolled back; if the rollback fails the log refuses writes until reopen.
Deviation from architecture A.5: no separate manifest or segment rotation (PLAN allowed one file);
the create-collection frame is in the log.

## Limits (`VectorLimits`, clamped to `HARD` by `open`)

| Limit | Default | Hard |
|---|---|---|
| dense / multi `dim` | 1024 | 4096 |
| spaces per collection and per record | 4 | 8 |
| records per collection | 100 000 | 1 000 000 |
| total record bytes per DB | 256 MiB | 4 GiB |
| canonical record size | 64 KiB | 256 KiB |
| sparse non-zeros | 256 | 512 |
| multi-vectors per record | 32 | 64 |
| query `k` / oversample | 20 / 4 | 100 / 16 |
| subtree collections visited | 64 | 256 |
| attrs per record, depth, children | 16, 8, 64 | same |
| stages / filters per query | 4 / 8 | same |
| import batch / export batch | 10 000 / 256 | same |
| collections per database | 4096 | same |

`max_sparse_nnz` and `max_multi_vecs` are additive fields of `VectorLimits` (use `..Default::default()`).

## Optional overlay API (`overlay.rs`)

`overlay_search(db, collection, space, embedder, text, coarse_dim, k)` embeds the text
(`embed_checked`: text capped at 16 KiB, output length and finiteness checked, embedder id must equal
the space's), runs one exact search and returns `OverlayHit{score_milli: i64, ...}` plus
`OverlayAudit{embedder, tree_root, ...}`. It runs only when called; the context engine's default
path never calls it.

## Untrusted input

Every parse of hostile bytes goes through `jsonguard::parse_bounded` (byte cap, string-aware nesting
pre-scan, then `serde_json`; errors are fixed strings that never quote the input).
`RecordBody::from_canonical` is strict (counts checked against remaining bytes, ascending keys, must
re-encode identically). Tests feed 12 000 seeded random or mutated inputs to each of
`from_canonical`/`from_json`, log replay, `import_records`/`upsert` and `search`, and to
`CtxWire::decode`; none panicked. No `unwrap`/`expect` in non-test code.

## Known limits and risks

- Single writer (`&mut self`); callers serialise. Search is `&self` and can run concurrently.
- Flat scans are O(records x dim); 100 000 x 1024 is fine, 1 000 000 x 4096 hits the work budget.
- Checksums detect accidental damage, not tampering; protect the directory with file permissions and
  anchor `tree_root`s (done by the context layer) when integrity against an attacker matters.
- Memory use is the sum of record sizes plus map overhead (not measured).
