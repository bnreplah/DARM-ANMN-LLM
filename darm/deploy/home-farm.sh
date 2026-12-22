#!/usr/bin/env bash
# Start, inspect and stop a small DARM-ANN-LLM farm on ONE machine (a home lab):
# an archive plus N validator nodes that find each other over a private mesh.
#
#   bash home-farm.sh up     [--nodes N] [--dir DIR] [--base-port P]
#   bash home-farm.sh status [--dir DIR]
#   bash home-farm.sh down   [--dir DIR]
#
# Needs `mesh-llm` and `darm-node` on PATH (see ../docs/DEVELOPER-SETUP.md, section 4).
# Everything binds to loopback. Secrets (the archive write token, node identity
# keys, the mesh invite) live in files under DIR, mode 0600 in a 0700 tree, and
# never on a command line or in a printed line. Nothing is downloaded.
#
# --nodes defaults to 4: with N validators the chain tolerates f faulty ones only
# when N >= 3f+1, so 3 nodes stop finalizing the moment any one of them is down.
# Nodes use ports P (OpenAI API) and 3131 (console/plugin API), each +1 per node;
# the archive uses 8088. To add a model, edit DIR/node-1.args (see QUICKSTART.md).
set -euo pipefail
umask 077

die() { printf 'home-farm: %s\n' "$1" >&2; exit 1; }
cmd=${1:-}; [ $# -gt 0 ] && shift
nodes=4; dir="${HOME:?}/darm-farm"; base=9337
while [ $# -gt 0 ]; do
  case "$1" in
    --nodes) [ $# -ge 2 ] || die "--nodes needs a value"; nodes=$2; shift 2 ;;
    --dir) [ $# -ge 2 ] || die "--dir needs a value"; dir=$2; shift 2 ;;
    --base-port) [ $# -ge 2 ] || die "--base-port needs a value"; base=$2; shift 2 ;;
    *) die "unknown option: $1" ;;
  esac
done
case "$nodes" in ''|*[!0-9]*) die "--nodes must be a number" ;; esac
case "$base" in ''|*[!0-9]*) die "--base-port must be a number" ;; esac
[ "$nodes" -ge 1 ] && [ "$nodes" -le 16 ] || die "--nodes must be 1 to 16"
[ "$base" -ge 1024 ] && [ "$base" -le 60000 ] || die "--base-port must be 1024 to 60000"

call() { curl -sf -X POST "http://127.0.0.1:$1/api/plugins/darm/tools/$2" -H 'Content-Type: application/json' -d "${3:-{\}}"; }
alive() { [ -f "$1" ] && kill -0 "$(cat "$1")" 2>/dev/null; }

case "$cmd" in
up)
  command -v mesh-llm >/dev/null || die "mesh-llm not on PATH (build: cargo build --locked -p mesh-llm --no-default-features)"
  command -v darm-node >/dev/null || die "darm-node not on PATH (build: cd darm/ann/server && cargo build --locked --release)"
  command -v curl >/dev/null || die "curl is required"
  [ ! -e "$dir/farm.env" ] || die "$dir already holds a farm; run 'down' and remove it, or pick another --dir (state is never overwritten)"
  [ "$nodes" -ge 4 ] || printf 'home-farm: warning: %s validators cannot survive losing one (needs 4 or more)\n' "$nodes" >&2
  mkdir -p "$dir/archive"
  head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n' > "$dir/archive/write.token"
  validators=""
  for i in $(seq 1 "$nodes"); do
    mkdir -p "$dir/node-$i"
    id=$(darm-node keygen --out "$dir/node-$i/identity.key")
    validators="${validators:+$validators,}$id"
  done
  printf 'DARM_CHAIN_NAME=farm\nDARM_VALIDATORS=%s\n' "$validators" > "$dir/farm.env"
  export DARM_CHAIN_NAME=farm DARM_VALIDATORS="$validators"
  darm-node serve --chain-name farm --validators "$validators" --data-dir "$dir/archive/data" \
    --write-token-file "$dir/archive/write.token" --listen 127.0.0.1:8088 > "$dir/archive.log" 2>&1 &
  echo $! > "$dir/archive.pid"
  sleep 2
  alive "$dir/archive.pid" || die "archive failed to start; see $dir/archive.log"
  launch() { # n [mesh-llm args...]
    local n=$1; shift
    ( export HOME="$dir/node-$n/home" DARM_DATA_DIR="$dir/node-$n" DARM_ARCHIVE_URL=http://127.0.0.1:8088 \
             DARM_ARCHIVE_TOKEN_FILE="$dir/archive/write.token" DARM_SHARE=1
      mkdir -p "$HOME"
      nohup mesh-llm serve "$@" --port $((base + n - 1)) --console $((3131 + n - 1)) > "$dir/node-$n.log" 2>&1 &
      echo $! > "$dir/node-$n.pid" )
  }
  launch 1
  for _ in $(seq 1 60); do grep -q "Invite created" "$dir/node-1.log" 2>/dev/null && break; sleep 1; done
  grep -m1 "Invite created" "$dir/node-1.log" | sed 's/.*: //' | tr -d '[:space:]│' > "$dir/invite.token"
  [ -s "$dir/invite.token" ] || die "node 1 produced no invite; see $dir/node-1.log"
  for i in $(seq 2 "$nodes"); do
    launch "$i" --join-file "$dir/invite.token"
  done
  printf 'farm up: %s validators, archive on 127.0.0.1:8088, OpenAI API on 127.0.0.1:%s, console on 127.0.0.1:%s\n' "$nodes" "$base" 3131
  printf 'give it about a minute, then: bash %s status --dir %s\n' "$0" "$dir"
  ;;
status)
  [ -f "$dir/farm.env" ] || die "no farm in $dir"
  alive "$dir/archive.pid" && echo "archive: running" || echo "archive: DOWN"
  curl -sf http://127.0.0.1:8088/v1/info | python3 -c "import sys,json;d=json.load(sys.stdin);print('archive height',d['height'],'committed memories',d['committed_memories'])" || true
  for pidf in "$dir"/node-*.pid; do
    n=${pidf##*/node-}; n=${n%.pid}; port=$((3131 + n - 1))
    if alive "$pidf"; then
      call "$port" darm_status | python3 -c "import sys,json;d=json.load(sys.stdin);l=d['ledger'];print('node $n: height',l['height'],'pending',l['pending'],'finalized memories',d['memory']['finalized'],'peers',d['sessions']['established'])" || echo "node $n: running, not answering yet"
    else echo "node $n: DOWN"; fi
  done
  call "3131" darm_resources | python3 -c "import sys,json;a=json.load(sys.stdin)['available'];print('pool: nodes',a['nodes'],'cpu cores',a['cpu_cores'],'gpus',a['gpu_devices'],'accelerator MB',a['accelerator_memory_mb'])" || true
  ;;
down)
  for pidf in "$dir"/node-*.pid "$dir/archive.pid"; do
    [ -f "$pidf" ] || continue
    alive "$pidf" && kill "$(cat "$pidf")" 2>/dev/null || true
    rm -f "$pidf"
  done
  echo "farm stopped (state kept in $dir)"
  ;;
*) die "usage: home-farm.sh up|status|down [--nodes N] [--dir DIR] [--base-port P]" ;;
esac
