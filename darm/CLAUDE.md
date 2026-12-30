# DARM-ANN-LLM: working here with Claude Code

Applies to everything under `darm/`. The repository rules in the root `AGENTS.md` still hold
(Rust: `cargo fmt`, `cargo clippy -p <crate> -- -D warnings`, run cargo serially, Conventional
Commit subjects; no new Python tooling). `just` is the product build; the DARM headless build used
here is `cargo build --locked -p mesh-llm --no-default-features` (see `docs/DEVELOPER-SETUP.md`).

## Run and test it on a laptop

```bash
bash darm/deploy/laptop.sh check    # prerequisites, ports, disk
bash darm/deploy/laptop.sh build    # ~10 min first time
bash darm/deploy/laptop.sh up       # archive + 4 validators on loopback
bash darm/deploy/laptop.sh verify   # exit 0 only if every check passes
bash darm/deploy/laptop.sh down
```

Test suites, cheapest first:

| What | Command |
|---|---|
| Deploy kit lint | `sh darm/deploy/tests/preset_lint.sh` |
| Container entrypoint (needs the two binaries on PATH) | `bash darm/deploy/container/tests/entrypoint_test.sh` (`--full`: 6 nodes, ~4 min) |
| Kubernetes operator script (stub kubectl) | `bash darm/deploy/k8s/tests/farm_test.sh` |
| Plugin | `RUSTC_WRAPPER= cargo test -p darm-mesh-plugin --lib` |
| Site, CA, join kit | `node --test darm/ann/ca/*.test.js darm/ann/join/*.test.js darm/ann/scripts/*.test.mjs` |

## Deploying

- One machine: `darm/deploy/home-farm.sh`. Containers: `darm/deploy/container/` (Compose/Podman).
  Kubernetes and k3s: `darm/deploy/k8s/` (`farm.sh init|apply|invite|status`).
- Each container is its own signed identity (Ed25519 key in its data dir). Validators run under keys
  registered in the chain's validator list before they first start; workers create their own.
- Run `k8s/farm.sh` and anything that touches a cluster only on the user's say-so, against the
  cluster they name. Read `kubectl config current-context` first and say which one you will use.

## Rules that protect the system (do not relax them to make something pass)

- **Never commit keys, tokens or invites.** Identities (`identity.key`, `identity-*`), the archive
  write token, CA private keys and mesh invites are secrets: files at mode 0600, never command-line
  arguments, never logged, never in env vars or setup scripts. `farm.sh init` and `ca-cli.mjs init`
  refuse a git checkout on purpose.
- **Do not loosen the https rule.** The plugin sends the archive write token only to `https://`
  (plain http only to loopback); clients refuse plain http to other hosts. A private CA
  (`ann/ca/`) plus `DARM_ARCHIVE_CA_FILE` is the supported answer.
- **Never join the public mesh by accident.** No `--auto` in any deployment; private meshes use an
  invite file (`--join-file`).
- **The console (`:3131`) shows the mesh invite.** Keep it on loopback or behind NetworkPolicy; never
  expose it through an Ingress or `--listen-all` on a shared network.
- 4 validators minimum for fault tolerance (3 stop finalizing when one is down).
- Never disable TLS verification, skip a test or quarantine one to get green.

## Known behaviour (not bugs in your change)

- A returning validator catches up one block per new block, so give it a few writes.
- State from an aborted run can stall a farm at height 0: start from a fresh data directory.
- Without a model, `/v1/models` is empty and the `darm` model answers `no concrete model can serve
  this request`. A real model needs the full runtime build and a model download (`docs/QUICKSTART.md`, section 2).
- Not yet exercised on a real cluster or container engine: the image build, `compose.farm.yml`,
  `k8s/farm.yaml`. Treat their first run as a test.
