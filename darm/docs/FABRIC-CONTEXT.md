# Fabric context (`darm-context`)

Library only, no network. Prompts carry `darm://ctx/<hash>` references; bytes live in a content-addressed chunked blob store (the territory); a catalog of segments, documents and relations (the map) is queried by a typed, integer-only executor with a hash-chained audit log. Spec: `darm/ann/spec/CONTEXT.md`.

Limits: blob <= 16 MiB (default 4 MiB), 1024 chunks, 200 000 audit events, 64 namespaces per policy file, 256 KiB policy, 64 KiB profile, JSON depth <= 32, query scan <= 200 000 rows, graph depth <= 2, fan-out 8, k <= 50, 16 refs per expansion (hard 64).

Honest limits: determinism covers execution only (same profile, same catalog rows, same pathway epoch). A vector overlay is optional, logged, and only as reproducible as the embedder and index. The catalog is node-local (not replicated); blobs and signed heads replicate. Replication is full among the peers `tick` is given; the policy replication factor is not used for placement. Nothing here is benchmarked.

Review R2 notes (security contract):
- The audit chain cannot protect its last event or its tail. Anchor heads regularly and call `ContextStore::verify_audit_against_head` with a head that passed `verify_head`; the test `stored_audit_log_last_event_edit_and_truncation_are_detected_against_anchored_head` shows both attacks.
- There is no audit rotation in v1. When the log reaches 200 000 events every audited operation fails closed (nothing is changed). Plan to archive the store before that, or rotate by starting a new store directory.
- `contains`, `entry`, `segment`, `vectors` and `vectors_mut` do not check policy for the namespace being asked about: they are for trusted plugin code. `vectors_mut` returns the whole vector database, so the plugin must restrict collection paths to the namespace it authorized.
- Unproven peers (no `PeerInfo.node`) are served only `MeshMembers` namespaces and their claimed `entry.author` is never recorded as the origin of a blob.
- Symbolic links in the store directory are refused (best effort); the directory must not be writable by untrusted users.
