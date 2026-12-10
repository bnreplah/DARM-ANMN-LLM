# Deploying a DARM fabric node (hobbyist guide)

Everything lives in [`darm/deploy`](../deploy). The fabric adds no new process, port or database
server: it is libraries linked into the `mesh-llm` binary that already carries the DARM plugin.
State is under `DARM_DATA_DIR` (`ctx/` for context, `vector/` for vector collections).

## One command

```sh
sh darm/deploy/quickstart.sh                  # autodetects pi | laptop | vps | gpu
sh darm/deploy/quickstart.sh --preset vps --data-dir /srv/darm
```

It checks OS and CPU, creates the data directory (mode 0700), writes `node.env` (mode 0600) from
the preset plus `DARM_DATA_DIR`, and prints the exact commands to start the node and smoke-test it.
It never starts anything, never opens a network connection, never downloads or executes remote
code, and never puts a secret in argv or the environment. Options: `--config-dir`, `--force`
(replace existing files), `--token-file FILE` (use an existing archive token; refused unless mode
600 or 400) and `--gen-token` (create a 256-bit token file, value never printed). The token file
is only referenced as `DARM_ARCHIVE_TOKEN_FILE`; nothing reads it unless you run an archive.

Autodetection: `nvidia-smi` present means `gpu`; under about 5 GB of RAM means `pi` on ARM and
`vps` otherwise; else `laptop`.

## Presets (starting points, not measured)

| Key | pi | laptop | vps | gpu |
|---|---|---|---|---|
| `DARM_POOL_DEVICES` | cpu | cpu,gpu | cpu | cpu,gpu |
| `DARM_CTX_MAX_TOTAL_MB` | 512 | 4096 | 2048 | 16384 |
| `DARM_CTX_MAX_BLOB_BYTES` | 1048576 | 4194304 | 4194304 | 16777216 |
| `DARM_VECTOR_MAX_RECORDS` | 20000 | 100000 | 50000 | 500000 |
| `DARM_VECTOR_MAX_MB` | 64 | 512 | 256 | 4096 |
| `DARM_CTX_REPLICAS` | 1 | 2 | 3 | 2 |
| `DARM_ORCH_MAX_RUNS` | 1 | 2 | 2 | 8 |
| `DARM_ORCH_CONCURRENCY` | 1 | 4 | 2 | 8 |
| `DARM_SESSIONS` | preferred | preferred | required | preferred |
| `DARM_CTX_SYNC` | mesh | mesh | mesh | mesh |

All presets also set `DARM_CTX=on`, `DARM_CORTEX=on`, `DARM_ORCH=on`. Every value stays under the
hard ceiling the plugin's `config.rs` enforces (an out-of-range value fails startup naming the
key). `DARM_CTX_SYNC=mesh` replicates only namespaces whose policy says `Mesh`. Not in the presets:
`DARM_CTX_RETAIN_EPOCHS` (PLAN lists it, `config.rs` does not read it yet) and the
`DARM_CTX_MAX_PACK_MB` / `DARM_VECTOR_RECALL` keys (cut). `tests/preset_lint.sh` fails if a preset
uses a key that `config.rs` does not read.

## Docker compose

```sh
export DARM_IMAGE=<an image you built or trust, with mesh-llm on PATH>
DARM_PRESET=laptop docker compose -f darm/deploy/compose.yml up -d
sh darm/deploy/smoke.sh
```

This repository publishes no node image, so `DARM_IMAGE` is required (compose refuses to start
without it). The service is `read_only`, `cap_drop: [ALL]`, `no-new-privileges`, pid and memory
limited, publishes `127.0.0.1:9337` and `127.0.0.1:3131` only, keeps state in the `darm-data`
volume and takes no secrets from `environment:`. The optional `archive` profile adds the existing
`darm-node` (needs `secrets/write_token`, made with `darm/ann/scripts/gen-token.sh`). To expose the
node, put a TLS reverse proxy in front; do not edit the port mappings. Unverified: that the image
you choose binds the ports inside the container the way the mapping assumes, and how compose
treats a missing secret file for a disabled profile.

## Smoke test

`smoke.sh` calls `darm_status`, `darm_context_put` and `darm_context_resolve` on a loopback URL
(it refuses anything else) and exits non-zero on any failure. Context namespaces are closed by
default: if `put` is denied, allow the namespace (default `smoke`, or `--namespace`) for the
operator in the file named by `DARM_CTX_POLICY_FILE`, or run `--no-ctx` for the status check only.
It was exercised only against a mock server here, not a real node.

## Joining and growing

Joining a mesh stays an explicit, printed step using the existing invite flow (see
`DEVELOPER-SETUP.md`): `mesh-llm serve --join <token>`; never `--auto` (public mesh). New nodes
become replica holders for blob ids through weighted rendezvous hashing (`darm-context::placement`),
which moves about `R/N` of ids when one node arrives (measured on a seeded set: 0.144 of ids for
N=20, R=3; the bound asserted in tests is `2R/N`). Replication and anchoring across real nodes
are not verified here.

## Upgrade and rollback

On-disk files carry a version; a binary that finds a newer version stops without touching them.
The vector store has no migration yet (only version 1 exists). Rollback: stop the node and delete
`ctx/` and `vector/` under the data directory; the ledger and memory store are untouched.
`DARM_CTX=off`, `DARM_ORCH=off`, `DARM_CORTEX=off` switch features off without deleting data.

## Checks this kit gets

`sh darm/deploy/tests/preset_lint.sh` (and `--self-test`, which feeds 11 deliberately broken kits
and requires each to be rejected) plus `shellcheck -s sh` on every script. shellcheck is not
installed in the build sandbox by default; it was run from a pip-installed copy (shellcheck 0.11.0,
no findings). Not verified: Raspberry Pi or other hardware, the sizing numbers, Windows (the scripts
are POSIX `sh` for Linux and macOS only).
