# DARM deploy kit

Presets, a hardened compose file and two scripts for running one DARM node. See
[`../docs/FABRIC-DEPLOY.md`](../docs/FABRIC-DEPLOY.md) for the full story and limits.

## Try it on a laptop (Linux or macOS)

```sh
git clone https://github.com/bnreplah/DARM-ANMN-LLM && cd DARM-ANMN-LLM
bash darm/deploy/laptop.sh all        # check, build (~10 min first time), start 4 validators, verify
bash darm/deploy/laptop.sh down       # stop it
```

Needs Rust, cmake, a C/C++ compiler, git, curl and Node 22+; about 15 GB of disk. Everything binds to
loopback, nothing is installed or downloaded, and `verify` exits 0 only when the farm formed, a shared
memory finalized on every validator, the archive mirrored it, every node has its own identity and no
secret is on a command line. With no model configured the OpenAI endpoint is empty; see
[`../docs/QUICKSTART.md`](../docs/QUICKSTART.md) to add one. To continue with Claude Code, open the
repository there: `CLAUDE.md`, `darm/CLAUDE.md` and the `darm-farm` skill carry the run, test and deploy steps.

```sh
sh quickstart.sh --preset laptop      # writes ~/.config/darm/node.env, prints the next commands
sh tests/preset_lint.sh               # lint presets, compose and scripts
sh tests/preset_lint.sh --self-test   # prove the lint rejects bad kits
sh smoke.sh                           # against a running node on 127.0.0.1:3131
```

| File | Purpose |
|---|---|
| `presets/{pi,laptop,vps,gpu}.env` | plain `KEY=VALUE` settings; starting points, not measured |
| `Dockerfile` | puts a `mesh-llm` binary you built into a non-root runtime image |
| `compose.yml` | one hardened container (plus an optional archive), loopback ports only; set `DARM_IMAGE` |
| `quickstart.sh` | prepares directories and settings; starts nothing, downloads nothing |
| `home-farm.sh` | start/status/stop a multi-validator farm plus archive on one machine (needs `mesh-llm` and `darm-node` on PATH) |
| `container/`, `k8s/` | image, entrypoint, Compose and Kubernetes/k3s manifests: each container is its own signed identity (see `k8s/README.md`) |
| `smoke.sh` | status, context put, context resolve against a loopback URL |
| `tests/preset_lint.sh` | keys, ceilings, secret-like names, loopback ports, script hygiene |
| `tests/compose_e2e.sh` | builds the image, starts `compose.yml` with the archive and checks both |

Status: `compose.yml` runs with a CPU build of the node: `tests/compose_e2e.sh` starts it with the
archive, runs `smoke.sh`, and checks the hardening, the loopback ports and that state survives a
restart. The `darm-deploy-kit` workflow repeats that when the kit changes and weekly. GPU images and
running a model inside the container are not tested.
