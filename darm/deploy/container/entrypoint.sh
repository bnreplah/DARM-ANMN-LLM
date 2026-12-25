#!/bin/sh
# Container entrypoint: makes the container its own signed identity and one node
# of the mesh. Shared by Kubernetes, k3s, Docker Compose and Podman.
#
# Identity: the node id is the public half of an Ed25519 key in
# $DARM_DATA_DIR/identity.key. Every block, vote and capability advert the node
# produces is signed with it.
#   validator  the key is supplied (DARM_IDENTITY_FILE, a mounted secret) because
#              the chain's validator list names it before the node first starts.
#   worker     no key is supplied; the node creates its own on first start and
#              keeps it on its data volume. A worker with an ephemeral volume is
#              a new identity each time, which is what you want for cattle.
# A key already on the volume is never replaced: a differing supplied key aborts
# the start, so a pod can not silently change who it is.
#
# Mesh: a private mesh only. The seed (validator ordinal 0) creates it; every
# other node reads the invite from DARM_INVITE_FILE (re-read on rejoin). The
# public mesh (--auto) is never joined. The invite and keys are files, never
# arguments or logged.
#
# Environment (all optional unless noted):
#   DARM_ROLE            validator | worker                           (default worker)
#   DARM_CHAIN_NAME, DARM_VALIDATORS   required for both roles; identical everywhere
#   DARM_DATA_DIR        state directory                    (default /var/lib/darm)
#   DARM_IDENTITY_FILE   key to install on first start (required for validators), or
#   DARM_IDENTITY_DIR    directory holding identity-<ordinal> files (one secret, many replicas)
#   DARM_INVITE_FILE     invite token file (required except on the seed)
#   DARM_INVITE_WAIT     seconds to wait for the invite file        (default 300)
#   DARM_ORDINAL         validator ordinal; default: trailing number of $HOSTNAME
#   DARM_API_PORT / DARM_CONSOLE_PORT                          (9337 / 3131)
#   DARM_LISTEN_ALL=1    bind the API/console to all interfaces (see the warning
#                        in k8s/README.md: the console reveals the mesh invite)
# Extra arguments are passed to `mesh-llm serve` (for example --model ...).
set -eu
umask 077

die() { printf 'darm-entrypoint: %s\n' "$1" >&2; exit 1; }

role=${DARM_ROLE:-worker}
case "$role" in validator|worker) ;; *) die "DARM_ROLE must be validator or worker" ;; esac
data=${DARM_DATA_DIR:-/var/lib/darm}
export DARM_DATA_DIR="$data"
: "${DARM_CHAIN_NAME:?DARM_CHAIN_NAME is required (identical on every node)}"
: "${DARM_VALIDATORS:?DARM_VALIDATORS is required (identical on every node)}"
export HOME=${HOME:-$data/home}
case "$HOME" in /|"") HOME=$data/home ;; esac
export HOME
mkdir -p "$data" "$HOME"
chmod 700 "$data"

ordinal=${DARM_ORDINAL:-}
if [ -z "$ordinal" ]; then
  host=${HOSTNAME:-$(hostname)}
  case "${host##*-}" in ''|*[!0-9]*) ordinal=0 ;; *) ordinal=${host##*-} ;; esac
fi

key="$data/identity.key"
src=${DARM_IDENTITY_FILE:-}
# A StatefulSet gives every replica the same environment: pick this replica's key by ordinal.
if [ -z "$src" ] && [ -n "${DARM_IDENTITY_DIR:-}" ]; then src="$DARM_IDENTITY_DIR/identity-$ordinal"; fi
if [ -n "$src" ]; then
  [ -s "$src" ] || die "DARM_IDENTITY_FILE=$src is missing or empty"
  if [ -e "$key" ]; then
    cmp -s "$src" "$key" || die "$key already holds a different identity than the one supplied; refusing to change who this node is (remove the volume to reset it)"
  else
    cp "$src" "$key.tmp" && chmod 600 "$key.tmp" && mv "$key.tmp" "$key"
  fi
elif [ "$role" = validator ] && [ ! -e "$key" ]; then
  die "a validator needs its pre-registered identity: set DARM_IDENTITY_FILE or DARM_IDENTITY_DIR (see k8s/README.md, 'farm.sh init')"
fi

seed=0
[ "$role" = validator ] && [ "$ordinal" = 0 ] && seed=1

join=""
if [ "$seed" = 0 ]; then
  inv=${DARM_INVITE_FILE:-}
  [ -n "$inv" ] || die "DARM_INVITE_FILE is required for every node except the seed"
  wait=${DARM_INVITE_WAIT:-300}
  case "$wait" in ''|*[!0-9]*) die "DARM_INVITE_WAIT must be a number" ;; esac
  waited=0
  until [ -s "$inv" ]; do
    [ "$waited" -lt "$wait" ] || die "no invite at $inv after ${wait}s: has the seed started and 'farm.sh invite' been run?"
    sleep 2; waited=$((waited + 2))
  done
  join="--join-file $inv"
fi

listen=""
[ "${DARM_LISTEN_ALL:-0}" = 1 ] && listen="--listen-all"

# shellcheck disable=SC2086  # $join and $listen are fixed flags built above, never user data
exec mesh-llm serve --port "${DARM_API_PORT:-9337}" --console "${DARM_CONSOLE_PORT:-3131}" $join $listen "$@"
