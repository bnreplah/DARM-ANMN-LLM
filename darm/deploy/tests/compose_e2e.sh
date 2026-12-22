#!/bin/sh
# Start the real compose kit (node + archive) and check it. Needs docker.
#
#   sh tests/compose_e2e.sh PATH/TO/mesh-llm [EXTRA_COMPOSE_FILE]
#
# Uses its own project name, a copy of the kit in a temp dir and throwaway
# volumes, so it never touches a node you run from this directory. It does need
# the kit's loopback ports (9337, 3131, 8088) to be free.
# EXTRA_COMPOSE_FILE is merged on top (for example a CA bundle on a network
# that intercepts TLS). ARCHIVE_IMAGE=<image> skips building the archive.
set -eu
umask 022

die() {
  printf 'compose e2e: FAIL: %s\n' "$1" >&2
  exit 1
}

binary=${1:?usage: compose_e2e.sh PATH/TO/mesh-llm [EXTRA_COMPOSE_FILE]}
extra=${2:-}
[ -x "$binary" ] || die "not an executable: $binary"
kit=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
repo=$(CDPATH='' cd -- "$kit/../.." && pwd)
project="darm-e2e-$$"
image="darm-node-e2e:$$"
work=$(mktemp -d "${TMPDIR:-/tmp}/darm-e2e.XXXXXX")

DARM_IMAGE=$image
export DARM_IMAGE
compose() {
  if [ -n "$extra" ]; then
    docker compose -p "$project" --project-directory "$work" -f "$work/compose.yml" -f "$extra" --profile archive "$@"
  else
    docker compose -p "$project" --project-directory "$work" -f "$work/compose.yml" --profile archive "$@"
  fi
}

cleanup() {
  code=$?
  trap - EXIT
  if [ "$code" -ne 0 ]; then
    compose ps -a || true
    compose logs --no-color --tail 40 || true
  fi
  compose down -v >/dev/null 2>&1 || true
  docker image rm "$image" "$project-darm-archive" >/dev/null 2>&1 || true
  rm -rf -- "$work"
  exit "$code"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

mkdir -p "$work/build" "$work/secrets"
cp -R "$kit/compose.yml" "$kit/Dockerfile" "$kit/.dockerignore" "$kit/presets" "$work/"
# The archive's build context is the repository; the copy lives elsewhere.
sed "s|context: ../..|context: $repo|" "$kit/compose.yml" > "$work/compose.yml"
strip -o "$work/build/mesh-llm" "$binary" 2>/dev/null || cp "$binary" "$work/build/mesh-llm"
# shellcheck disable=SC2086 # DOCKER_BUILD_ARGS is a list of options (proxy settings, for example)
docker build -q ${DOCKER_BUILD_ARGS:-} -t "$image" "$work" >/dev/null || die "the node image does not build"

# Same steps as the documented ones: a 0600 token owned by the archive's uid.
bash "$repo/darm/ann/scripts/gen-token.sh" "$work/secrets/write_token" >/dev/null
docker run --rm --user 0 -v "$work/secrets:/s" "$image" chown 10001:10001 /s/write_token

if [ -n "${ARCHIVE_IMAGE:-}" ]; then
  docker tag "$ARCHIVE_IMAGE" "$project-darm-archive"
fi

wait_for() { # url
  tries=0
  until [ "$(curl -s -m 3 -o /dev/null -w '%{http_code}' "$1")" = 200 ]; do
    tries=$((tries + 1))
    [ "$tries" -lt 60 ] || die "$1 did not answer 200 in time"
    sleep 1
  done
}

# Tool calls are accepted only from the node's own loopback, hence `exec`.
node_id() {
  compose exec -T darm curl -s -m 10 -X POST -H 'Content-Type: application/json' -d '{}' \
    http://127.0.0.1:3131/api/plugins/darm/tools/darm_status | grep -o '"node_id":[[:space:]]*"[0-9a-f]\{64\}"' | head -n 1 | grep -o '[0-9a-f]\{64\}'
}

DARM_CHAIN_NAME="e2e-chain"
export DARM_CHAIN_NAME
compose up -d darm || die "compose up failed"
wait_for http://127.0.0.1:3131/api/status
tries=0
until compose exec -T darm sh -s < "$kit/smoke.sh"; do
  tries=$((tries + 1))
  [ "$tries" -lt 10 ] || die "smoke.sh did not pass"
  sleep 2
done
before=$(node_id)
[ -n "$before" ] || die "no node id"

DARM_VALIDATORS=$before
export DARM_VALIDATORS
compose up -d || die "compose up with the archive failed"
wait_for http://127.0.0.1:8088/healthz
wait_for http://127.0.0.1:3131/api/status

# From the host: the OpenAI API answers, tool calls are refused.
code=$(curl -s -m 5 -o /dev/null -w '%{http_code}' http://127.0.0.1:9337/v1/models)
[ "$code" = 200 ] || die "the OpenAI API returned $code from the host"
code=$(curl -s -m 5 -o /dev/null -w '%{http_code}' -X POST -H 'Content-Type: application/json' -d '{}' http://127.0.0.1:3131/api/plugins/darm/tools/darm_status)
[ "$code" = 403 ] || die "a tool call through the published port returned $code, not 403"

# Writes to the archive need the token.
code=$(curl -s -m 5 -o /dev/null -w '%{http_code}' -X POST -H 'Content-Type: application/json' -d '[]' http://127.0.0.1:8088/v1/ledger/blocks)
[ "$code" = 401 ] || die "an archive write without a token returned $code, not 401"

for service in darm darm-archive; do
  id=$(compose ps -q "$service")
  state=$(docker inspect -f '{{.State.Status}} {{.RestartCount}} {{.HostConfig.ReadonlyRootfs}} {{.HostConfig.CapDrop}} {{.Config.User}}' "$id")
  [ "$state" = "running 0 true [ALL] 10001:10001" ] || die "$service: unexpected state: $state"
  if docker port "$id" | grep -v -- '-> 127\.0\.0\.1:'; then die "$service publishes a non-loopback port"; fi
done

# State survives a restart: same node id.
compose up -d --force-recreate --no-deps darm >/dev/null 2>&1 || die "recreate failed"
wait_for http://127.0.0.1:3131/api/status
tries=0
until [ "$(node_id)" = "$before" ]; do
  tries=$((tries + 1))
  [ "$tries" -lt 20 ] || die "the node id changed or the plugin is down after a restart"
  sleep 1
done
printf 'compose e2e: PASS\n'
