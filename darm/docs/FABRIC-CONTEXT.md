# Fabric context (`darm-context`)

Library only, no network. Prompts carry `darm://ctx/<hash>` references; bytes live in a content-addressed chunked blob store (the territory); a catalog of segments, documents and relations (the map) is queried by a typed, integer-only executor with a hash-chained audit log. Spec: `darm/ann/spec/CONTEXT.md`.

Limits: blob <= 16 MiB (default 4 MiB), 1024 chunks, 200 000 audit events, 64 namespaces per policy file, 256 KiB policy, 64 KiB profile, JSON depth <= 32, query scan <= 200 000 rows, graph depth <= 2, fan-out 8, k <= 50, 16 refs per expansion (hard 64).

Honest limits: determinism covers execution only (same profile, same catalog rows, same pathway epoch). A vector overlay is optional, logged, and only as reproducible as the embedder and index. The catalog is node-local (not replicated); blobs and signed heads replicate. Replication is full among the peers `tick` is given; the policy replication factor is not used for placement. Nothing here is benchmarked.
