# darm-context specification (v1)

Status: implemented in `crates/darm-context`; multi-node behaviour is only tested in-process.

## Reference grammar
`darm://ctx/<64 lowercase hex>` with at most one fragment: `#bytes=<s>-<e>` (half-open, s<e), `#lines=<s>-<e>` (1-based inclusive, s>=1, s<=e), `#chunk=<n>`. Numbers are canonical decimal (no sign, no leading zeros, <= 20 digits). No whitespace, no percent-decoding, total length <= 128 characters. `find_refs` scans for maximal runs of `[A-Za-z0-9#=-]` after the prefix, returns at most `max` non-overlapping matches and never recurses.

## Blob id
Chunk size 16 KiB, at most 1024 chunks, empty blobs rejected. `chunk_hash = H("ctx-chunk", bytes)`. `ContextId = H("ctx-blob", Canonical("ctx-blob"){u64 len, u32 chunk_size, fixed32 merkle_root(chunk_hashes)})`. `verify_chunk` derives the chunk count from `len`, checks the chunk length, folds the root out of the proof path, replays the path with `darm_vector::verify_indexed(root, leaf, proof, count)`, then requires the id formula over that root to equal the id.

## Catalog entry, head, blob proof
`entry_digest = H("ctx-entry", canonical{id,len,media,name?,created_ms,expires_ms?,author})`. `blobs_root = merkle::root(entry digests sorted by blob id)`. `catalog_root = merkle::root(segment ids sorted, then document digests sorted)`. Segment id = `H("ctx-segment", ...)` over source ref, start, tokens, summary, participants, affect, concepts. `NamespaceHead{ns, owner, epoch, blobs_root, blob_count, collections_root, catalog_root, audit_head, audit_len, cortex_root, cortex_epoch, created_ms}`; `head_id = H("ctx-head", canonical)`; the owner signs the canonical bytes. `verify_blob_proof` calls `verify_indexed(blobs_root, entry_digest, proof, head.blob_count)`.

## Anchor memory
`MemoryRecord{kind Semantic, scope Mesh, importance 300, tags [ctx-head, ns:_ctx, ctxn:<ns>, ctxe:<epoch>], content "darm-ctx-head/1 ns=<ns> epoch=<n> head=<hex>", parent: previous anchor}`, author = head owner. `parse_anchor` is strict (four single-space fields, canonical epoch, lowercase hex). `verify_head`: signature, owner in policy, no epoch rollback versus `AnchorView::latest_epoch`, a finalized anchor for exactly this head id with matching owner and epoch; an unanchored head at the latest anchored epoch is equivocation.

## Audit chain
`event.hash = H("ctx-audit", canonical{seq, at_ms, principal, prev, kind})`, first `prev` = zero. The last event has no successor, so editing it is exposed only through the head (`NamespaceHead.audit_head`, anchored). The log holds at most 200 000 events; when full, audited operations fail BEFORE changing state. `Deny` events stop 10 000 events before the cap (the store counts the dropped ones) so a caller with no rights cannot lock the store out. To check a stored log, compare it with an anchored head: `verify_log_against_anchor(events, head.audit_head, head.audit_len)` (store method `verify_audit_against_head`) catches an edit of the last event and any tail truncation; the chain alone cannot. Failed queries are logged as `Deny{op:"query:failed"}` (`query:failed:vector` when the overlay was requested). A store directory is opened by one handle at a time (exclusive advisory lock).

## Query profile
`QueryProfile::canonical` (domain `ctx-profile`) sorts and de-duplicates list fields. `QueryResult::digest` (domain `ctx-result`) covers profile id, state root, vector flag, epoch and every hit. `render_sql` is display only.

## darm.ctx.v1 messages (JSON, `type` tag)
`head{head}`, `digest{ns,buckets[(u8,hash)]<=256}`, `have{ns,ids<=512}`, `want{ns,id,chunks<=8}`, `chunk{ns,entry,index,data_b64<=22KiB,proof,head?,blob_proof?}`, `busy{retry_after_ms}`, `deny{code}` (1 namespace, 2 principal, 3 operation, 4 size, 5 quota, 6 remote, 9 not found, 10 unanchored). Flow: a node gossips `digest`; the receiver answers `have` for differing buckets; the sender `want`s chunk 0, learns the length from the entry, then requests more chunks within a credit window of 8. Peers are token bucketed. See `wire.rs` (owned by P1) for decoding.
