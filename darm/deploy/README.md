# DARM deploy kit

Presets, a hardened compose file and two scripts for running one DARM node. See
[`../docs/FABRIC-DEPLOY.md`](../docs/FABRIC-DEPLOY.md) for the full story and limits.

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
