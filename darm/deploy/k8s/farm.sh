#!/usr/bin/env bash
# Operator tool for the DARM-ANN-LLM Kubernetes / k3s farm (farm.yaml).
#
#   farm.sh init   --dir DIR [--nodes 4] [--chain NAME]   make the validators' identities (offline)
#   farm.sh apply  --dir DIR --image IMAGE                create secrets, apply farm.yaml
#   farm.sh invite                                        publish the seed's mesh invite to the workers
#   farm.sh status                                        every pod: node id, validator?, height, finalized
#   farm.sh archive URL [--ca-file ROOT.pem] [--token-from-dir DIR]   attach the optional https archive
#
# Needs kubectl (k3s: KUBECTL="k3s kubectl"), plus darm-node on PATH for `init`.
# Keys, the archive token and the invite are files and pipes, never arguments and
# never printed. DIR holds the validators' PRIVATE keys: keep it off shared disks and
# out of git (init refuses a git checkout). The namespace is always `darm`.
set -euo pipefail
umask 077

here=$(cd "$(dirname "$0")" && pwd)
KUBECTL=${KUBECTL:-kubectl}
ns=darm
die() { printf 'farm.sh: %s\n' "$1" >&2; exit 1; }
k() { # shellcheck disable=SC2086  # KUBECTL may be "k3s kubectl"
  $KUBECTL "$@"; }
need_val() { [ $# -ge 2 ] || die "$1 needs a value"; }

cmd=${1:-}; [ $# -gt 0 ] && shift
dir=""; nodes=4; chain="darm-farm"; image=""; ca=""
while [ $# -gt 0 ]; do
  case "$1" in
    --dir) need_val "$@"; dir=$2; shift 2 ;;
    --nodes) need_val "$@"; nodes=$2; shift 2 ;;
    --chain) need_val "$@"; chain=$2; shift 2 ;;
    --image) need_val "$@"; image=$2; shift 2 ;;
    --ca-file) need_val "$@"; ca=$2; shift 2 ;;
    *) break ;;
  esac
done

in_git() { git -C "$1" rev-parse --is-inside-work-tree >/dev/null 2>&1; }

case "$cmd" in
init)
  [ -n "$dir" ] || die "--dir is required"
  command -v darm-node >/dev/null || die "darm-node not on PATH (cd darm/ann/server && cargo build --locked --release)"
  [[ "$nodes" =~ ^[0-9]+$ ]] && [ "$nodes" -ge 4 ] && [ "$nodes" -le 16 ] || die "--nodes must be 4 to 16 (3 validators cannot survive losing one)"
  [[ "$chain" =~ ^[a-z0-9][a-z0-9-]{0,40}$ ]] || die "--chain must be lowercase letters, digits and dashes"
  [ ! -e "$dir" ] || die "$dir already exists; identities are never overwritten"
  parent=$(dirname "$dir"); mkdir -p "$parent"
  ! in_git "$parent" || die "$dir is inside a git checkout; the keys in it are private. Choose another place"
  mkdir -p "$dir"; chmod 700 "$dir"
  ids=""
  for i in $(seq 0 $((nodes - 1))); do
    id=$(darm-node keygen --out "$dir/identity-$i")
    [[ "$id" =~ ^[0-9a-f]{64}$ ]] || die "keygen returned an unexpected node id"
    ids="${ids:+$ids,}$id"
  done
  printf '%s\n' "$chain" > "$dir/chain"; printf '%s\n' "$ids" > "$dir/validators"
  head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n' > "$dir/archive-write-token"
  printf 'made %s validator identities and the chain definition in %s\nnext: farm.sh apply --dir %s --image <your image>\n' "$nodes" "$dir" "$dir"
  ;;
apply)
  [ -n "$dir" ] && [ -d "$dir" ] || die "--dir must be a directory made by init"
  [[ "$image" =~ ^[A-Za-z0-9._/:@-]+$ ]] || die "--image is required (letters, digits and . _ / : @ - only)"
  chain=$(cat "$dir/chain"); vals=$(cat "$dir/validators")
  [[ "$chain" =~ ^[a-z0-9][a-z0-9-]{0,40}$ ]] || die "$dir/chain is not a valid chain name"
  [[ "$vals" =~ ^[0-9a-f]{64}(,[0-9a-f]{64}){3,15}$ ]] || die "$dir/validators is not 4 to 16 comma-separated node ids"
  n=$(printf '%s' "$vals" | tr ',' '\n' | wc -l); n=$((n + 1))
  files=()
  for i in $(seq 0 $((n - 1))); do [ -s "$dir/identity-$i" ] || die "missing $dir/identity-$i"; files+=("--from-file=identity-$i=$dir/identity-$i"); done
  k create namespace "$ns" --dry-run=client -o yaml | k apply -f -
  k -n "$ns" create secret generic darm-validator-keys "${files[@]}" --dry-run=client -o yaml | k apply -f -
  k -n "$ns" create secret generic darm-archive-write-token --from-file=token="$dir/archive-write-token" --dry-run=client -o yaml | k apply -f -
  sed -e "s#IMAGE_PLACEHOLDER#$image#g" \
      -e "0,/DARM_CHAIN_NAME: \"REPLACED_BY_FARM_SH\"/s##DARM_CHAIN_NAME: \"$chain\"#" \
      -e "0,/DARM_VALIDATORS: \"REPLACED_BY_FARM_SH\"/s##DARM_VALIDATORS: \"$vals\"#" \
      -e "s#replicas: 4 *\$#replicas: $n#" \
      "$here/farm.yaml" | k apply -f -
  printf 'applied. When darm-validator-0 is running: farm.sh invite\n'
  ;;
invite)
  tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
  k -n "$ns" wait --for=condition=Ready pod/darm-validator-0 --timeout=300s >/dev/null || die "darm-validator-0 is not ready"
  k -n "$ns" logs darm-validator-0 | sh "$here/../container/extract-invite.sh" "$tmp/token"
  k -n "$ns" create secret generic darm-invite --from-file=token="$tmp/token" --dry-run=client -o yaml | k apply -f -
  printf 'invite published; workers and other validators pick it up within about a minute.\nIf darm-validator-0 is ever rescheduled to a new IP, run this again.\n'
  ;;
status)
  for pod in $(k -n "$ns" get pods -l darm.io/role=mesh -o name | sort); do
    out=$(k -n "$ns" exec "$pod" -- curl -sf -X POST http://127.0.0.1:3131/api/plugins/darm/tools/darm_status -H 'Content-Type: application/json' -d '{}' 2>/dev/null \
      | python3 -c "import sys,json;d=json.load(sys.stdin);l=d['ledger'];print(d['node_id'][:16]+'..','validator' if l['is_validator'] else 'worker   ','height',l['height'],'finalized',d['memory']['finalized'],'peers',d['sessions']['established'])" 2>/dev/null) || out="not answering yet"
    printf '%-26s %s\n' "${pod#pod/}" "$out"
  done
  ;;
archive)
  url=${1:-}; [[ "$url" =~ ^https://[A-Za-z0-9.:/_-]+$ ]] || die "archive needs an https:// URL (the plugin refuses plain http)"
  shift
  k -n "$ns" create configmap darm-archive-config --from-literal=url="$url" --dry-run=client -o yaml | k apply -f -
  if [ -n "$ca" ]; then
    [ -s "$ca" ] || die "--ca-file $ca is missing"
    k -n "$ns" create secret generic darm-archive-ca --from-file=root.pem="$ca" --dry-run=client -o yaml | k apply -f -
  fi
  k -n "$ns" rollout restart statefulset/darm-validator
  printf 'validators restarting with the archive attached (finality pauses briefly).\n'
  ;;
*) die "usage: farm.sh init|apply|invite|status|archive (see the header of this file)" ;;
esac
