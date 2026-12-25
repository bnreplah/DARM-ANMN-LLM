#!/usr/bin/env bash
# Tests entrypoint.sh with the real mesh-llm and darm-node binaries (both on PATH),
# each "pod" being a process with its own HOME/data dir.
#   bash entrypoint_test.sh          fast checks of the identity and invite rules
#   bash entrypoint_test.sh --full   also run 4 validators + 2 workers (about 4 minutes)
set -u
here=$(cd "$(dirname "$0")" && pwd); ep="$here/../entrypoint.sh"
command -v mesh-llm >/dev/null && command -v darm-node >/dev/null || { echo "SKIP: mesh-llm and darm-node must be on PATH"; exit 0; }
T=$(mktemp -d); pids=""
trap 'for p in $pids; do kill "$p" 2>/dev/null; done; rm -rf "$T"' EXIT
pass=0; fail=0
ok() { if [ "$2" = 0 ]; then echo "PASS  $1"; pass=$((pass+1)); else echo "FAIL  $1"; fail=$((fail+1)); fi; }
has() { grep -q -- "$2" "$1"; }
call() { curl -sf -X POST "http://127.0.0.1:$1/api/plugins/darm/tools/$2" -H 'Content-Type: application/json' -d '{}'; }

for i in 1 2 3 4; do mkdir -p "$T/id$i"; darm-node keygen --out "$T/id$i/identity.key" > "$T/id$i/id"; done
V="$(cat $T/id1/id),$(cat $T/id2/id),$(cat $T/id3/id),$(cat $T/id4/id)"
base="env DARM_CHAIN_NAME=t DARM_VALIDATORS=$V"

$base DARM_ROLE=validator DARM_DATA_DIR=$T/a sh "$ep" > "$T/a.log" 2>&1; rc=$?
[ $rc -ne 0 ] && has "$T/a.log" "pre-registered identity"; ok "validator without an identity refuses to start" $?

$base DARM_ROLE=worker DARM_DATA_DIR=$T/b DARM_INVITE_FILE=$T/none DARM_INVITE_WAIT=2 sh "$ep" > "$T/b.log" 2>&1; rc=$?
[ $rc -ne 0 ] && has "$T/b.log" "no invite"; ok "worker without an invite waits, then fails clearly" $?

$base DARM_ROLE=worker DARM_DATA_DIR=$T/c sh "$ep" > "$T/c.log" 2>&1; rc=$?
[ $rc -ne 0 ] && has "$T/c.log" "DARM_INVITE_FILE is required"; ok "non-seed node without DARM_INVITE_FILE is refused (never falls back to a public mesh)" $?

mkdir -p "$T/d"; cp "$T/id2/identity.key" "$T/d/identity.key"
$base DARM_ROLE=validator DARM_ORDINAL=0 DARM_DATA_DIR=$T/d DARM_IDENTITY_FILE=$T/id1/identity.key sh "$ep" > "$T/d.log" 2>&1; rc=$?
[ $rc -ne 0 ] && has "$T/d.log" "different identity"; ok "a supplied key that differs from the one on the volume is refused" $?

$base DARM_ROLE=nonsense DARM_DATA_DIR=$T/e sh "$ep" > "$T/e.log" 2>&1; ok "unknown role rejected" $([ $? -ne 0 ] && echo 0 || echo 1)
env DARM_ROLE=worker DARM_DATA_DIR=$T/f sh "$ep" > "$T/f.log" 2>&1; has "$T/f.log" "DARM_CHAIN_NAME is required"; ok "missing chain settings rejected" $?


mkdir -p "$T/keys"; cp "$T/id1/identity.key" "$T/keys/identity-0"
$base DARM_ROLE=validator DARM_ORDINAL=2 DARM_DATA_DIR=$T/g DARM_IDENTITY_DIR=$T/keys DARM_INVITE_FILE=$T/none DARM_INVITE_WAIT=1 sh "$ep" > "$T/g.log" 2>&1
has "$T/g.log" "identity-2 is missing"; ok "DARM_IDENTITY_DIR picks the key by ordinal (replica 2 has none, so it fails naming identity-2)" $?

[ "${1:-}" = --full ] || { echo "$pass passed, $fail failed (fast checks only; --full runs the farm)"; [ $fail = 0 ]; exit; }

echo "--- full: 4 validators + 2 workers via the entrypoint"
export RUSTC_WRAPPER= 
start() { # name role ordinal identity api console [extra env]
  local n=$1; shift
  ( export DARM_CHAIN_NAME=t DARM_VALIDATORS=$V DARM_ROLE=$1 DARM_ORDINAL=$2 DARM_DATA_DIR=$T/$n DARM_API_PORT=$4 DARM_CONSOLE_PORT=$5 DARM_INVITE_FILE=$T/invite DARM_INVITE_WAIT=120 HOME=$T/$n/home DARM_SHARE=1 DARM_ARCHIVE_TOKEN_FILE=/nonexistent/token DARM_ARCHIVE_CA_FILE=/nonexistent/root.pem
    [ -n "$3" ] && export DARM_IDENTITY_FILE=$3
    nohup sh "$ep" > "$T/$n.log" 2>&1 & echo $! > "$T/$n.pid" ); pids="$pids $(cat $T/$n.pid)"; }
start v0 validator 0 "$T/id1/identity.key" 19337 13131
for _ in $(seq 60); do grep -q "Invite created" "$T/v0.log" && break; sleep 1; done
grep -m1 "Invite created" "$T/v0.log" | sed 's/.*: //' | tr -d '[:space:]│' > "$T/invite"
ok "seed creates the private mesh and an invite" $([ -s "$T/invite" ] && echo 0 || echo 1)
start v1 validator 1 "$T/id2/identity.key" 19338 13132
start v2 validator 2 "$T/id3/identity.key" 19339 13133
start v3 validator 3 "$T/id4/identity.key" 19340 13134
start w1 worker 0 "" 19341 13135
start w2 worker 0 "" 19342 13136
sleep 60
call 13131 darm_memory_store >/dev/null 2>&1
curl -sf -X POST localhost:13131/api/plugins/darm/tools/darm_memory_store -H 'Content-Type: application/json' -d '{"content":"container farm memory","share":true}' >/dev/null
sleep 90
ids=""
for p in 13131 13132 13133 13134 13135 13136; do
  call $p darm_status | python3 -c "import sys,json;d=json.load(sys.stdin);print(d['node_id'],d['ledger']['is_validator'],d['ledger']['height'],d['memory']['finalized'])" > "$T/s$p" 2>/dev/null
done
for i in 1 2 3 4; do p=$((13130+i)); [ "$(cut -d' ' -f1 $T/s$p)" = "$(cat $T/id$i/id)" ]; ok "validator $i's node id is exactly its supplied key" $?; done
ok "validators are validators, finalized the memory" $([ "$(cut -d' ' -f2,4 $T/s13131)" = "True 1" ] && [ "$(cut -d' ' -f2,4 $T/s13134)" = "True 1" ] && echo 0 || echo 1)
w1=$(cut -d' ' -f1 $T/s13135); w2=$(cut -d' ' -f1 $T/s13136)
ok "each worker generated its own identity (64 hex, distinct, not a validator)" $([ ${#w1} = 64 ] && [ ${#w2} = 64 ] && [ "$w1" != "$w2" ] && ! echo "$V" | grep -q "$w1" && [ "$(cut -d' ' -f2 $T/s13135)" = False ] && echo 0 || echo 1)
n=$(call 13131 darm_resources | python3 -c "import sys,json;print(json.load(sys.stdin)['available']['nodes'])")
ok "the pool sees all 6 containers (saw $n)" $([ "$n" = 6 ] && echo 0 || echo 1)
ok "worker identity key is 0600" $([ "$(stat -c %a $T/w1/identity.key)" = 600 ] && echo 0 || echo 1)
kill "$(cat $T/w1.pid)"; sleep 3
start w1 worker 0 "" 19341 13135; sleep 25
w1b=$(call 13135 darm_status | python3 -c "import sys,json;print(json.load(sys.stdin)['node_id'])")
ok "a restarted worker on the same volume keeps its identity" $([ "$w1b" = "$w1" ] && echo 0 || echo 1)
echo "$pass passed, $fail failed"; [ $fail = 0 ]
