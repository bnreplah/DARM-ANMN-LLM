---
name: darm-farm
description: Use this skill when building, running, testing or deploying a DARM-ANN-LLM farm (validators plus workers, each container its own signed identity): on a laptop, with Docker Compose or Podman, or on Kubernetes or k3s; also when verifying finality, the archive mirror, or the container and cluster tooling under darm/deploy.
metadata:
  short-description: Run, verify and deploy a DARM-ANN-LLM farm
---

# darm-farm

Read `darm/CLAUDE.md` first: it holds the rules that protect keys, tokens and the https requirement.

## 1. Laptop

1. `bash darm/deploy/laptop.sh check` and fix every FAIL line (ports, disk, tools).
2. `bash darm/deploy/laptop.sh build` (about 10 minutes the first time; do not interrupt).
3. `bash darm/deploy/laptop.sh up`, wait about a minute, then `bash darm/deploy/laptop.sh verify`.
   Exit 0 and `ALL CHECKS PASSED` is the bar. On failure read `~/darm-farm/node-*.log` and run
   `bash darm/deploy/home-farm.sh status --dir ~/darm-farm`.
4. Always finish with `bash darm/deploy/laptop.sh down` and confirm with
   `pgrep -af 'mesh-llm serve|darm-node serve'` that nothing of yours is left.

## 2. Tests before any deploy

Run the table in `darm/CLAUDE.md`, cheapest first; with the binaries on PATH also run
`bash darm/deploy/container/tests/entrypoint_test.sh --full`. Report which passed and which you could not run.

## 3. Containers and clusters

- Compose or Podman: the commands are in the header of `darm/deploy/container/compose.farm.yml`.
- Kubernetes or k3s: `darm/deploy/k8s/README.md`. Order: `farm.sh init` (keys outside the repo),
  build and push the image, `farm.sh apply`, `farm.sh invite`, `farm.sh status`.
- Before touching a cluster, run `kubectl config current-context`, say which cluster it is, and
  proceed only if the user named it. Do not create, delete or scale anything in `darm` without that.
- The first `apply` on a real cluster is itself a test: if a pod does not start, read
  `kubectl -n darm describe pod <pod>` and the container log rather than changing the manifest's
  security settings.

## 4. After changing anything

Re-run the matching test, then `laptop.sh verify` if runtime behaviour changed. Fix root causes; do
not relax NetworkPolicy, https, read-only filesystems or key handling to make a check pass.
