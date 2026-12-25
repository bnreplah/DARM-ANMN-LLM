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
| `compose.yml` | one hardened container, loopback ports only; set `DARM_IMAGE` yourself |
| `quickstart.sh` | prepares directories and settings; starts nothing, downloads nothing |
| `home-farm.sh` | start/status/stop a multi-validator farm plus archive on one machine (needs `mesh-llm` and `darm-node` on PATH) |
| `smoke.sh` | status, context put, context resolve against a loopback URL |
| `tests/preset_lint.sh` | keys, ceilings, secret-like names, loopback ports, script hygiene |

Status: the scripts were run in a sandbox (quickstart in temp directories, smoke against a mock
HTTP server, lint and self-test) and checked with shellcheck 0.11. `compose.yml` was linted only;
no container was built or started here.
