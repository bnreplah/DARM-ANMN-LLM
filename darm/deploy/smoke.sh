#!/bin/sh
# Smoke test for a local DARM node. Exits non-zero on any failure.
#
#   sh smoke.sh [--url http://127.0.0.1:3131] [--namespace NAME] [--no-ctx]
#
# Talks only to a loopback URL. Needs curl. Sends no secrets (the plugin API on
# the console port is unauthenticated and local); uses a private temp dir.
set -eu
umask 077

url="http://127.0.0.1:3131"
namespace="smoke"
do_ctx=1

die() {
  printf 'smoke: FAIL: %s\n' "$1" >&2
  exit 1
}

while [ $# -gt 0 ]; do
  case "$1" in
    --url) [ $# -ge 2 ] || die "--url needs a value"; url=$2; shift 2 ;;
    --namespace) [ $# -ge 2 ] || die "--namespace needs a value"; namespace=$2; shift 2 ;;
    --no-ctx) do_ctx=0; shift ;;
    --help|-h) sed -n '2,8p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) die "unknown option: $1" ;;
  esac
done

case "$url" in
  http://127.0.0.1:[0-9]*|http://localhost:[0-9]*|"http://[::1]:"[0-9]*) ;;
  *) die "refusing a non-loopback URL: $url" ;;
esac
case "$url" in
  *[!A-Za-z0-9_.:/\[\]-]*) die "unexpected characters in URL" ;;
esac
# The port must be digits only: "http://127.0.0.1:1.evil.example" is refused.
hostport=${url#http://}
hostport=${hostport%%/*}
case "${hostport##*:}" in
  ''|*[!0-9]*) die "the URL must end in a numeric port" ;;
esac
case "$namespace" in
  ''|*[!a-z0-9_.-]*) die "namespace must match [a-z0-9_.-]{1,40}" ;;
esac
[ "${#namespace}" -le 40 ] || die "namespace too long"
[ "$namespace" != "_ctx" ] || die "_ctx is reserved"
command -v curl >/dev/null 2>&1 || die "curl is required"

work=$(mktemp -d "${TMPDIR:-/tmp}/darm-smoke.XXXXXX") || die "cannot create a temp dir"
trap 'rm -rf -- "$work"' EXIT INT TERM

# call TOOL JSON -> body in $work/out, sets $status
call() {
  printf '%s' "$2" > "$work/in.json"
  status=$(curl -sS --max-time 15 -o "$work/out" -w '%{http_code}' \
    -X POST -H 'Content-Type: application/json' --data-binary "@$work/in.json" \
    "$url/api/plugins/darm/tools/$1") || die "$1: connection failed"
}

printf 'smoke: darm_status ... '
call darm_status '{}'
[ "$status" = 200 ] || die "darm_status returned HTTP $status"
grep -q '"node_id"' "$work/out" || die "darm_status reply has no node_id"
printf 'ok\n'

if [ "$do_ctx" -eq 0 ]; then
  printf 'smoke: context steps skipped (--no-ctx)\nsmoke: PASS\n'
  exit 0
fi

nonce="darm-smoke-$$-$(date +%s)"
printf 'smoke: darm_context_put ... '
call darm_context_put "{\"namespace\":\"$namespace\",\"content\":\"$nonce\",\"media\":\"text/plain\"}"
if [ "$status" != 200 ]; then
  printf 'HTTP %s\n' "$status" >&2
  die "put failed (namespaces are closed by default: allow \"$namespace\" in DARM_CTX_POLICY_FILE, or run with --no-ctx)"
fi
ref=$(grep -o 'darm://ctx/[0-9a-f]\{64\}' "$work/out" | head -n 1 || true)
[ -n "$ref" ] || die "put reply has no darm://ctx/<64 hex> reference"
printf 'ok\n'

printf 'smoke: darm_context_resolve ... '
call darm_context_resolve "{\"ref\":\"$ref\",\"namespace\":\"$namespace\"}"
[ "$status" = 200 ] || die "resolve returned HTTP $status"
grep -q "$nonce" "$work/out" || die "resolve did not return the stored content"
printf 'ok\n'
printf 'smoke: PASS\n'
