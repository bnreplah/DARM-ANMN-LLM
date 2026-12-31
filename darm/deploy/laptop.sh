#!/usr/bin/env bash
# One entry point to build, start, verify and stop a 4-validator DARM-ANN-LLM farm on a
# laptop (Linux or macOS). Nothing is installed, no model is downloaded, everything
# binds to loopback, secrets stay in 0600 files under the farm directory.
#
#   bash darm/deploy/laptop.sh check     prerequisites, free ports, disk (changes nothing)
#   bash darm/deploy/laptop.sh build     build mesh-llm (headless) and darm-node   (about 10 minutes the first time)
#   bash darm/deploy/laptop.sh up        start the archive and 4 validators        (state in $DARM_FARM_DIR)
#   bash darm/deploy/laptop.sh verify    prove it works: exits 0 only if every check passes
#   bash darm/deploy/laptop.sh down      stop everything it started
#   bash darm/deploy/laptop.sh all       check, build, up, verify
#
# Run it from anywhere inside the repository. DARM_FARM_DIR defaults to ~/darm-farm.
set -euo pipefail

repo=$(cd "$(dirname "$0")/../.." && pwd)
farm=${DARM_FARM_DIR:-$HOME/darm-farm}
nodes=4
mesh_bin=$repo/target/debug
arch_bin=$repo/darm/ann/server/target/release
export PATH="$mesh_bin:$arch_bin:$PATH"

say() { printf '%s\n' "$*"; }
die() { printf 'laptop.sh: %s\n' "$1" >&2; exit 1; }
js() { node -e "$1"; } # JSON handling uses Node (a documented prerequisite), not Python

port_free() { ! (exec 3<>"/dev/tcp/127.0.0.1/$1") 2>/dev/null; }

check() {
  local bad=0 os; os=$(uname -s)
  case "$os" in Linux|Darwin) say "ok   os: $os $(uname -m)" ;; *) say "FAIL os: $os is not supported by this script (use WSL2 on Windows)"; bad=1 ;; esac
  for t in cargo cmake git curl node; do
    if command -v "$t" >/dev/null 2>&1; then say "ok   $t: $(command -v "$t")"; else say "FAIL $t is required"; bad=1; fi
  done
  command -v cc >/dev/null 2>&1 || command -v clang >/dev/null 2>&1 || { say "FAIL a C/C++ compiler is required (Xcode CLT on macOS, build-essential on Linux)"; bad=1; }
  if command -v node >/dev/null 2>&1; then
    local nv; nv=$(node -p 'process.versions.node.split(".")[0]'); if [ "$nv" -ge 22 ]; then say "ok   node $nv"; else say "FAIL node 22 or newer is required (found $nv)"; bad=1; fi
  fi
  command -v sccache >/dev/null 2>&1 || say "note sccache not installed: the build sets RUSTC_WRAPPER= for you"
  local free_kb; free_kb=$(df -Pk "$repo" | awk 'NR==2{print $4}')
  if [ "$free_kb" -ge 15000000 ]; then say "ok   disk: $((free_kb / 1048576)) GB free"; else say "FAIL need about 15 GB free for the build, have $((free_kb / 1048576)) GB"; bad=1; fi
  for p in 9337 9338 9339 9340 3131 3132 3133 3134 8088; do port_free "$p" || { say "FAIL port $p is already in use"; bad=1; }; done
  if [ "$bad" = 0 ]; then say "ready: nothing blocks a build and a 4-node farm"; else say "fix the FAIL lines, then run check again"; return 1; fi
}

build() {
  export RUSTC_WRAPPER=
  ( cd "$repo" && cargo build --locked -p mesh-llm --no-default-features )
  ( cd "$repo/darm/ann/server" && cargo build --locked --release -p darm-node )
  if [ ! -x "$mesh_bin/mesh-llm" ] || [ ! -x "$arch_bin/darm-node" ]; then die "build finished but the binaries are missing"; fi
  say "built: $mesh_bin/mesh-llm and $arch_bin/darm-node"
}

need_bins() { for b in mesh-llm darm-node; do command -v "$b" >/dev/null || die "binaries missing: run 'bash darm/deploy/laptop.sh build' first"; done; }

up() { need_bins; bash "$repo/darm/deploy/home-farm.sh" up --nodes "$nodes" --dir "$farm"; }
down() { bash "$repo/darm/deploy/home-farm.sh" down --dir "$farm"; }

call() { curl -sf -m 15 -X POST "http://127.0.0.1:$1/api/plugins/darm/tools/$2" -H 'Content-Type: application/json' -d "${3:-{\}}"; }
field() { node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>{const d=JSON.parse(s);const v=process.argv[1].split(".").reduce((o,k)=>o?.[k],d);console.log(v)})' "$1"; }

fails=0
chk() { if [ "$2" = 0 ]; then say "PASS  $1"; else say "FAIL  $1"; fails=$((fails + 1)); fi; }
wait_for() { # seconds, description (for the reader), command...
  local t=$1; shift 2; local i=0
  until "$@" >/dev/null 2>&1; do i=$((i + 2)); [ "$i" -ge "$t" ] && return 1; sleep 2; done
}

verify() {
  need_bins
  [ -f "$farm/farm.env" ] || die "no farm in $farm: run 'up' first"
  local p
  for n in $(seq 0 $((nodes - 1))); do
    p=$((3131 + n))
    wait_for 120 "node $((n + 1)) answering" call "$p" darm_status; chk "node $((n + 1)) answers on 127.0.0.1:$p" $?
  done
  wait_for 120 "mesh" bash -c "[ \"\$(curl -sf -X POST http://127.0.0.1:3131/api/plugins/darm/tools/darm_resources -H 'Content-Type: application/json' -d '{}' | node -e 'let s=\"\";process.stdin.on(\"data\",d=>s+=d).on(\"end\",()=>console.log(JSON.parse(s).available.nodes))')\" = $nodes ]"
  chk "the pool sees all $nodes nodes" $?
  call 3131 darm_memory_store '{"content":"laptop verify memory","share":true}' >/dev/null; chk "a shared memory was accepted" $?
  local ok=0
  for n in $(seq 0 $((nodes - 1))); do
    p=$((3131 + n))
    wait_for 240 "finalized" bash -c "[ \"\$(curl -sf -X POST http://127.0.0.1:$p/api/plugins/darm/tools/darm_status -H 'Content-Type: application/json' -d '{}' | node -e 'let s=\"\";process.stdin.on(\"data\",d=>s+=d).on(\"end\",()=>console.log(JSON.parse(s).memory.finalized))')\" -ge 1 ]" || ok=1
  done
  chk "the memory finalized on every validator (quorum consensus)" $ok
  wait_for 90 "archive" bash -c "[ \"\$(curl -sf http://127.0.0.1:8088/v1/info | node -e 'let s=\"\";process.stdin.on(\"data\",d=>s+=d).on(\"end\",()=>console.log(JSON.parse(s).committed_memories))')\" -ge 1 ]"
  chk "the archive mirrored the committed memory" $?
  local ids; ids=$(for n in $(seq 0 $((nodes - 1))); do call $((3131 + n)) darm_status | field node_id; done | sort -u | wc -l)
  ok=0; [ "$ids" = "$nodes" ] || ok=1; chk "every node has its own distinct signed identity ($ids)" $ok
  local mode; mode=$(stat -c %a "$farm/archive/write.token" 2>/dev/null || stat -f %Lp "$farm/archive/write.token")
  ok=0; [ "$mode" = 600 ] || ok=1; chk "the archive write token is mode 600" $ok
  ok=0; if grep -q -- '--join ' <<<"$(pgrep -af 'mesh-llm serve')"; then ok=1; fi; chk "no invite token on any command line" $ok
  ok=0; grep -q '"data"' <<<"$(curl -s -m 10 http://127.0.0.1:9337/v1/models)" || ok=1; chk "the OpenAI-compatible endpoint answers (empty until you add a model)" $ok
  if [ "$fails" = 0 ]; then say "ALL CHECKS PASSED"; else say "$fails check(s) failed: see $farm/node-*.log"; return 1; fi
}

case "${1:-}" in
  check) check ;;
  build) build ;;
  up) up ;;
  verify) verify ;;
  down) down ;;
  all) check && build && up && sleep 45 && verify ;;
  *) die "usage: laptop.sh check|build|up|verify|down|all" ;;
esac
