# darm-council

Hierarchical multi-model deliberation, a ternary gating layer and
outcome-driven member weights. Sans-IO: it emits calls and is fed replies.

Owns the protocol, what it learns, and the router's choice of whether a query
needs a council. Does not own inference, routing,
storage or configuration; `darm-mesh-plugin` provides those. Design, limits
and settings: [FABRIC-COUNCIL](../../docs/FABRIC-COUNCIL.md).

```bash
cargo test -p darm-council
```
