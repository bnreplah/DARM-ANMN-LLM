#!/bin/sh
# Lint the deploy kit. Exits non-zero on the first class of failure found,
# after printing every problem.
#
#   sh tests/preset_lint.sh [DEPLOY_DIR]     lint the kit (default: this kit)
#   sh tests/preset_lint.sh --self-test      prove the lint rejects bad kits
#
# Checks: every preset parses as plain KEY=VALUE; every key is in the allowed
# list AND is read by the plugin's config.rs (when that file is present);
# numeric values and enums are inside the hard ceilings enforced by config.rs;
# no secret-like key or value; compose binds loopback only and keeps its
# hardening; scripts use `set -eu`, no `curl | sh`, no `eval`.
# The shellcheck tool is run when installed (and reported as skipped when not).
set -eu

problems=0
fail() {
  printf 'LINT FAIL: %s\n' "$1" >&2
  problems=$((problems + 1))
}

self_dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)

# Keys a preset may set. Mirrors darm/crates/darm-mesh-plugin/src/config.rs
# (the F.5 list as implemented, plus the two existing keys the presets use).
allowed_keys='DARM_CTX DARM_CORTEX DARM_ORCH DARM_POOL_DEVICES DARM_SESSIONS
DARM_CTX_SYNC DARM_CTX_MAX_TOTAL_MB DARM_CTX_MAX_BLOB_BYTES DARM_CTX_REPLICAS
DARM_CTX_ANCHOR_INTERVAL_S DARM_CTX_BUDGET_CHARS DARM_CTX_API_NAMESPACES
DARM_CTX_SCRIBE_NAMESPACE DARM_CTX_POLICY_FILE DARM_VECTOR_MAX_RECORDS
DARM_VECTOR_MAX_MB DARM_ORCH_MAX_RUNS DARM_ORCH_CONCURRENCY
DARM_ORCH_GRANTS_FILE DARM_ORCH_TOOLS_APPROVAL'

# key min max (inclusive); the hard ceilings config.rs clamps to.
ranges='DARM_CTX_MAX_TOTAL_MB 1 65536
DARM_CTX_MAX_BLOB_BYTES 1 16777216
DARM_CTX_REPLICAS 1 5
DARM_CTX_ANCHOR_INTERVAL_S 30 86400
DARM_CTX_BUDGET_CHARS 0 200000
DARM_VECTOR_MAX_RECORDS 1 1000000
DARM_VECTOR_MAX_MB 1 4096
DARM_ORCH_MAX_RUNS 1 8
DARM_ORCH_CONCURRENCY 1 8'

in_list() { # needle, list
  for item in $2; do
    [ "$item" = "$1" ] && return 0
  done
  return 1
}

secret_like_key() {
  case "$1" in
    *TOKEN*|*SECRET*|*PASSWORD*|*PASSWD*|*CREDENTIAL*|*PRIVATE*|*_KEY|*_KEY_*|*APIKEY*) return 0 ;;
  esac
  return 1
}

check_value() { # file key value
  file=$1 key=$2 value=$3
  case "$key" in
    DARM_CTX|DARM_CORTEX|DARM_ORCH)
      case "$value" in on|off) ;; *) fail "$file: $key must be on|off" ;; esac ;;
    DARM_SESSIONS)
      case "$value" in off|preferred|required) ;; *) fail "$file: $key must be off|preferred|required" ;; esac ;;
    DARM_CTX_SYNC)
      case "$value" in off|mesh) ;; *) fail "$file: $key must be off|mesh" ;; esac ;;
    DARM_POOL_DEVICES)
      case "$value" in
        cpu|gpu|cpu,gpu|gpu,cpu) ;;
        *) fail "$file: $key must be cpu, gpu or cpu,gpu" ;;
      esac ;;
    *)
      line=$(printf '%s\n' "$ranges" | awk -v k="$key" '$1 == k { print $2, $3 }')
      if [ -n "$line" ]; then
        lo=${line% *}
        hi=${line#* }
        case "$value" in
          ''|*[!0-9]*) fail "$file: $key must be a plain non-negative integer" ;;
          *)
            if [ "${#value}" -gt 12 ] || [ "$value" -lt "$lo" ] || [ "$value" -gt "$hi" ]; then
              fail "$file: $key=$value outside the hard ceiling $lo..$hi"
            fi ;;
        esac
      fi ;;
  esac
  # Long opaque strings look like keys or tokens.
  case "$value" in
    *[!A-Za-z0-9+/=_-]*) ;;
    *)
      if [ "${#value}" -ge 32 ]; then fail "$file: $key value looks like a secret"; fi ;;
  esac
}

lint_preset() {
  file=$1
  seen=""
  lineno=0
  # shellcheck disable=SC2094 # check_value only reads its arguments; it never opens the file
  while IFS= read -r line || [ -n "$line" ]; do
    lineno=$((lineno + 1))
    case "$line" in ''|'#'*) continue ;; esac
    if ! printf '%s\n' "$line" | grep -q -E '^[A-Z][A-Z0-9_]*=[A-Za-z0-9_.,:/+-]*$'; then
      fail "$file:$lineno: not a plain KEY=VALUE line (no quotes, spaces or expansions)"
      continue
    fi
    key=${line%%=*}
    value=${line#*=}
    in_list "$key" "$allowed_keys" || fail "$file:$lineno: $key is not an allowed preset key"
    secret_like_key "$key" && fail "$file:$lineno: $key looks like a secret; secrets never go in presets"
    in_list "$key" "$seen" && fail "$file:$lineno: duplicate key $key"
    seen="$seen $key"
    if [ -f "$config_rs" ] && ! grep -q "\"$key\"" "$config_rs"; then
      fail "$file:$lineno: $key is not read by config.rs"
    fi
    check_value "$file" "$key" "$value"
  done < "$file"
}

lint_compose() {
  file=$1
  [ -f "$file" ] || { fail "$file: missing"; return; }
  # Every published port must be loopback. Items under a `ports:` key only.
  awk '
    /^[[:space:]]*ports:[[:space:]]*$/ { in_ports = 1; next }
    in_ports && /^[[:space:]]*-[[:space:]]/ {
      item = $0
      sub(/^[[:space:]]*-[[:space:]]*/, "", item)
      gsub(/["'"'"']/, "", item)
      sub(/[[:space:]]*#.*$/, "", item)
      if (item !~ /^(127\.0\.0\.1|\[::1\]):/) { print "port not bound to loopback: " item; bad = 1 }
      next
    }
    in_ports { in_ports = 0 }
    END { exit bad }
  ' "$file" > "$tmp/ports.out" 2>&1 || fail "$file: $(cat "$tmp/ports.out")"
  grep -q 'read_only: true' "$file" || fail "$file: read_only: true missing"
  grep -q 'cap_drop: \[ALL\]' "$file" || fail "$file: cap_drop: [ALL] missing"
  grep -q 'no-new-privileges:true' "$file" || fail "$file: no-new-privileges missing"
  grep -E -q '^[[:space:]]*(privileged:[[:space:]]*true|network_mode:[[:space:]]*"?host|pid:[[:space:]]*"?host)' "$file" \
    && fail "$file: privileged, host network or host pid is not allowed"
  # Variables named like secrets must not carry a literal value; a *_FILE
  # variable holds a path and is fine.
  awk '
    match($0, /^[[:space:]]+[A-Za-z0-9_]+[:=]/) {
      name = substr($0, RSTART, RLENGTH); gsub(/[[:space:]:=]/, "", name)
      value = substr($0, RSTART + RLENGTH); gsub(/^[[:space:]]+|[[:space:]]+$/, "", value)
      if (toupper(name) ~ /(TOKEN|SECRET|PASSWORD|API_?KEY)/ && toupper(name) !~ /_FILE$/ \
          && value != "" && value !~ /^[$]/ && value !~ /^[[]/) { print name; bad = 1 }
    }
    END { exit bad }
  ' "$file" > "$tmp/secrets.out" 2>&1 \
    || fail "$file: secret-like variable with a literal value in compose: $(tr '\n' ' ' < "$tmp/secrets.out")(use secrets: files)"
  return 0
}

lint_script() {
  file=$1
  [ -f "$file" ] || { fail "$file: missing"; return; }
  grep -q '^set -eu' "$file" || fail "$file: must contain 'set -eu'"
  # The lint script quotes the bad patterns in its own self-test: skip it here.
  case "$file" in */preset_lint.sh) return 0 ;; esac
  grep -E -q '(curl|wget)[^|]*\|[[:space:]]*(sudo[[:space:]]+)?(sh|bash|zsh)\b' "$file" \
    && fail "$file: pipes a download into a shell"
  grep -E -q '(^|[;&[:space:]])eval[[:space:]]' "$file" && fail "$file: uses eval"
  return 0
}

lint_kit() {
  kit=$1
  config_rs="$kit/../crates/darm-mesh-plugin/src/config.rs"
  for name in pi laptop vps gpu; do
    if [ -f "$kit/presets/$name.env" ]; then
      lint_preset "$kit/presets/$name.env"
    else
      fail "$kit/presets/$name.env: missing"
    fi
  done
  for file in "$kit"/presets/*.env; do
    [ -f "$file" ] || continue
    case "$file" in */pi.env|*/laptop.env|*/vps.env|*/gpu.env) ;; *) lint_preset "$file" ;; esac
  done
  lint_compose "$kit/compose.yml"
  for script in quickstart.sh smoke.sh tests/preset_lint.sh tests/compose_e2e.sh; do
    lint_script "$kit/$script"
  done
  if command -v shellcheck >/dev/null 2>&1; then
    shellcheck -s sh "$kit/quickstart.sh" "$kit/smoke.sh" "$kit/tests/preset_lint.sh" "$kit/tests/compose_e2e.sh" || fail "shellcheck reported problems"
  else
    printf 'note: shellcheck is not installed; skipped\n'
  fi
}

tmp=$(mktemp -d "${TMPDIR:-/tmp}/darm-lint.XXXXXX")
trap 'rm -rf -- "$tmp"' EXIT INT TERM
config_rs=""

# shellcheck disable=SC2016 # the sed expressions in the self-test are literal on purpose
if [ "${1:-}" = "--self-test" ]; then
  kit=$(CDPATH='' cd -- "$self_dir/.." && pwd)
  expect_fail() { # description, mutation (sed expression), file (relative)
    rm -rf -- "$tmp/kit"
    mkdir -p "$tmp/kit"
    cp -R "$kit/presets" "$kit/compose.yml" "$kit/quickstart.sh" "$kit/smoke.sh" "$tmp/kit/"
    mkdir -p "$tmp/kit/tests"
    cp "$kit/tests/preset_lint.sh" "$kit/tests/compose_e2e.sh" "$tmp/kit/tests/"
    sed -i.bak "$2" "$tmp/kit/$3"
    rm -f "$tmp/kit/$3.bak"
    if sh "$tmp/kit/tests/preset_lint.sh" "$tmp/kit" >/dev/null 2>&1; then
      printf 'SELF-TEST FAIL: lint accepted a kit with: %s\n' "$1" >&2
      problems=$((problems + 1))
    else
      printf 'self-test ok: rejects %s\n' "$1"
    fi
  }
  sh "$self_dir/preset_lint.sh" "$kit" >/dev/null 2>&1 || fail "the real kit does not pass the lint"
  expect_fail "a ceiling breach" 's/^DARM_CTX_REPLICAS=.*/DARM_CTX_REPLICAS=99/' presets/pi.env
  expect_fail "a secret-like key" 's/^DARM_CTX=on/DARM_CTX=on\nDARM_ARCHIVE_TOKEN=x/' presets/pi.env
  expect_fail "an unknown key" 's/^DARM_CTX=on/DARM_CTX=on\nDARM_SURPRISE=1/' presets/laptop.env
  expect_fail "a quoted value" 's/^DARM_SESSIONS=.*/DARM_SESSIONS="required"/' presets/vps.env
  expect_fail "a shell expansion" 's/^DARM_POOL_DEVICES=.*/DARM_POOL_DEVICES=$(id)/' presets/gpu.env
  expect_fail "a long opaque value" 's/^DARM_CTX_SYNC=.*/DARM_CTX_SYNC=mesh\nDARM_CTX_POLICY_FILE=abcdefghijklmnopqrstuvwxyzABCDEF0123456789/' presets/pi.env
  expect_fail "a public port" 's/127\.0\.0\.1:9337:9337/9337:9337/' compose.yml
  expect_fail "a 0.0.0.0 port" 's/127\.0\.0\.1:3131:3131/0.0.0.0:3131:3131/' compose.yml
  expect_fail "dropped hardening" 's/read_only: true/read_only: false/' compose.yml
  expect_fail "a download piped into a shell" 's/^set -eu/set -eu\ncurl -s http:\/\/x | sh/' quickstart.sh
  expect_fail "eval" 's/^umask 077/umask 077\neval "$1"/' smoke.sh
  if [ "$problems" -ne 0 ]; then
    printf '%s self-test problem(s)\n' "$problems" >&2
    exit 1
  fi
  printf 'self-test: all mutations rejected\n'
  exit 0
fi

kit=${1:-$(CDPATH='' cd -- "$self_dir/.." && pwd)}
[ -d "$kit" ] || { printf 'not a directory: %s\n' "$kit" >&2; exit 2; }
config_rs="$kit/../crates/darm-mesh-plugin/src/config.rs"
[ -f "$config_rs" ] || printf 'note: %s not found; skipping the "key is read by config.rs" check\n' "$config_rs"
lint_kit "$kit"
if [ "$problems" -ne 0 ]; then
  printf '%s problem(s)\n' "$problems" >&2
  exit 1
fi
printf 'preset lint: ok (%s)\n' "$kit"
