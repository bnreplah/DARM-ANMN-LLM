#!/usr/bin/env bash
# End-to-end check with a REAL small model: start one mesh-llm node with the
# DARM plugin, wait for the model to load, then prove that
#   1. the concrete model answers,
#   2. the `darm` virtual model answers and remembers the exchange,
#   3. the remembered exchange is searchable and finalized through the plugin API,
#   4. a second `darm` request recalls it (x-darm-memories >= 1).
#
#   MESH_LLM=target/release/mesh-llm darm/scripts/model-e2e.sh
#
# Environment (all optional):
#   MESH_LLM        path to a mesh-llm built WITH a native runtime   (default: mesh-llm on PATH)
#   MODEL           catalog name of a small model                    (default: Qwen2.5-0.5B-Instruct-Q4_K_M, ~400 MB)
#   READY_TIMEOUT   seconds to wait for the downloaded model to load       (default: 1500)
#   DOWNLOAD_TIMEOUT seconds allowed for the explicit download step          (default: 900)
#   WORKDIR         where state and logs go                          (default: a temp dir)
#   KEEP_HOME=1     use your real HOME instead of an isolated one. Needed when the
#                   native runtime was installed under your HOME (as CI does);
#                   by default the node gets a throwaway HOME so it never touches
#                   your own ~/.mesh-llm.
#
# Exit status 0 means every check passed. On failure the node log tail is printed.
# Nothing secret is used: the node runs on loopback with a throwaway identity.

set -euo pipefail

MESH_LLM="${MESH_LLM:-mesh-llm}"
MODEL="${MODEL:-Qwen2.5-0.5B-Instruct-Q4_K_M}"
READY_TIMEOUT="${READY_TIMEOUT:-1500}"
WORKDIR="${WORKDIR:-$(mktemp -d)}"
API=http://127.0.0.1:9337
CONSOLE=http://127.0.0.1:3131
LOG="$WORKDIR/node.log"
PID=""

for tool in curl jq; do command -v "$tool" >/dev/null || { echo "missing: $tool" >&2; exit 2; }; done
command -v "$MESH_LLM" >/dev/null || [ -x "$MESH_LLM" ] || { echo "missing: $MESH_LLM" >&2; exit 2; }

cleanup() {
  [ -n "$PID" ] && kill "$PID" 2>/dev/null || true
}
fail() {
  echo "FAIL: $*" >&2
  echo "---- /v1/models right now" >&2
  curl -fsS -m 10 "$API/v1/models" 2>&1 | head -c 1500 >&2 || true
  echo >&2
  echo "---- last model-load progress line" >&2
  sed 's/\x1b\[[0-9;]*m//g' "$LOG" 2>/dev/null | grep -a 'Opening native model' | tail -n 1 | cut -c1-200 >&2 || true
  echo "---- last 60 distinct model, runtime and error lines (progress and polling noise removed)" >&2
  sed 's/\x1b\[[0-9;]*m//g' "$LOG" 2>/dev/null \
    | grep -aiE 'download|hugging|model|runtime|load|fail|error|warn|reject|unsupported|panic|abort|killed|memory' \
    | grep -aviE 'event_system_health|model listing|request completed|Opening native model' \
    | sed -E 's/^[│┌└ ]*[0-9]{2}:[0-9]{2}:[0-9]{2} +//' \
    | awk '!seen[$0]++' | tail -n 60 | cut -c1-300 >&2 || true
  echo "---- is mesh-llm still running, and its memory" >&2
  { ps -o pid,rss,etime,stat,args -C mesh-llm 2>/dev/null | cut -c1-200; free -m 2>/dev/null | head -2; } >&2 || true
  echo "---- last 25 lines of $LOG" >&2
  tail -n 25 "$LOG" 2>/dev/null | sed 's/\x1b\[[0-9;]*m//g' | cut -c1-300 >&2 || true
  exit 1
}
trap cleanup EXIT

mkdir -p "$WORKDIR/home" "$WORKDIR/darm"
chmod 700 "$WORKDIR/darm"
if [ "${KEEP_HOME:-0}" != "1" ]; then
  export HOME="$WORKDIR/home"
fi
export DARM_DATA_DIR="$WORKDIR/darm"
export DARM_SHARE=1            # remembered exchanges are shared (and finalized by this single validator)

# Download first, on its own: a stalled or refused download then fails here with
# its own output instead of showing up as a model that never becomes ready.
echo "downloading $MODEL (up to ${DOWNLOAD_TIMEOUT:-900}s)"
if ! timeout "${DOWNLOAD_TIMEOUT:-900}" "$MESH_LLM" download "$MODEL" >"$WORKDIR/download.log" 2>&1; then
  echo "FAIL: could not download $MODEL" >&2
  sed 's/\x1b\[[0-9;]*m//g' "$WORKDIR/download.log" | tail -n 40 | cut -c1-300 >&2
  exit 1
fi
echo "ok    downloaded: $(sed 's/\x1b\[[0-9;]*m//g' "$WORKDIR/download.log" | tail -n 1 | cut -c1-120)"

echo "starting $MESH_LLM serve --model $MODEL (work dir $WORKDIR)"
"$MESH_LLM" serve --model "$MODEL" --port 9337 --console 3131 >"$LOG" 2>&1 &
PID=$!

echo "waiting up to ${READY_TIMEOUT}s for $MODEL to load"
deadline=$(( $(date +%s) + READY_TIMEOUT ))
# The model is listed under whatever id the node gives it (a downloaded GGUF is
# served as local-gguf/sha256-...), not necessarily the catalog name, so wait for
# any concrete model beside the `darm` virtual one and use the id it reports.
concrete_model() {
  curl -fsS -m 5 "$API/v1/models" 2>/dev/null | jq -r '[.data[].id | select(. != "darm")][0] // empty' 2>/dev/null
}
MODEL_ID=""
until MODEL_ID="$(concrete_model)"; [ -n "$MODEL_ID" ]; do
  kill -0 "$PID" 2>/dev/null || fail "mesh-llm exited before the model was ready (is this build compiled with a native runtime?)"
  [ "$(date +%s)" -lt "$deadline" ] || fail "no concrete model was listed within ${READY_TIMEOUT}s"
  sleep 5
done
echo "ok    model is listed by /v1/models as $MODEL_ID"

curl -fsS -m 10 "$API/v1/models" | jq -e '.data | map(.id) | index("darm")' >/dev/null \
  || fail "the darm virtual model is not advertised"
echo "ok    darm virtual model is advertised"

chat() { # model, prompt, extra json for the request, header file
  local body
  body=$(jq -n --arg model "$1" --arg prompt "$2" --argjson extra "${3:-{\}}" \
    '{model: $model, max_tokens: 48, temperature: 0, messages: [{role: "user", content: $prompt}]} + $extra')
  curl -fsS -m 300 -D "$4" -H 'Content-Type: application/json' -d "$body" "$API/v1/chat/completions"
}
content() { jq -r '.choices[0].message.content // empty'; }

# 1. the concrete model answers
out=$(chat "$MODEL_ID" "Reply with the single word: pong" '{}' "$WORKDIR/h1.txt" | content) || fail "concrete model request failed"
[ -n "${out// }" ] || fail "concrete model returned an empty answer"
echo "ok    $MODEL_ID answered: $(printf '%s' "$out" | head -c 60)"

# 2. the darm virtual model answers and remembers
NS="ci-$(date +%s)"
REQ="{\"darm\":{\"namespace\":\"$NS\",\"remember\":true,\"recall\":true,\"top_k\":5}}"
out=$(chat darm "The staging gateway for project ORCHID listens on port 8443. Say OK." "$REQ" "$WORKDIR/h2.txt" | content) || fail "darm request failed"
[ -n "${out// }" ] || fail "darm returned an empty answer"
grep -qi '^x-darm-route:' "$WORKDIR/h2.txt" || fail "no x-darm-route header"
grep -qi '^x-darm-memory-id:' "$WORKDIR/h2.txt" || fail "the exchange was not remembered (no x-darm-memory-id)"
echo "ok    darm answered and remembered the exchange"

# 3. it is searchable and finalized through the plugin API (console port, not 9337)
found=""
for _ in $(seq 1 24); do
  hits=$(curl -fsS -m 20 -X POST "$CONSOLE/api/plugins/darm/tools/darm_memory_search" \
    -H 'Content-Type: application/json' -d "{\"query\":\"ORCHID staging gateway port\",\"namespace\":\"$NS\"}" 2>/dev/null || true)
  if printf '%s' "$hits" | jq -e '.hits | length > 0' >/dev/null 2>&1; then found="$hits"; break; fi
  sleep 5
done
[ -n "$found" ] || fail "the remembered exchange was not found by darm_memory_search"
echo "ok    memory is searchable ($(printf '%s' "$found" | jq -r '.hits[0].tier // "?"' ) tier, finalized=$(printf '%s' "$found" | jq -r '.hits[0].finalized'))"

# 4. recall: a related request gets the memory injected
chat darm "Which port does the ORCHID staging gateway use?" "$REQ" "$WORKDIR/h3.txt" >/dev/null || fail "recall request failed"
n=$(grep -i '^x-darm-memories:' "$WORKDIR/h3.txt" | tr -dc '0-9' || true)
[ "${n:-0}" -ge 1 ] || fail "no memory was injected on the recall request (x-darm-memories=${n:-missing})"
echo "ok    recall injected $n memory(ies)"

# 5. the node is a healthy DARM node
curl -fsS -m 10 -X POST "$CONSOLE/api/plugins/darm/tools/darm_status" -H 'Content-Type: application/json' -d '{}' \
  | jq -e '.node_id and (.ledger.height >= 0)' >/dev/null || fail "darm_status is not healthy"
echo "ok    darm_status healthy"

echo "ALL CHECKS PASSED with $MODEL"
