#!/bin/sh
# Create what compose.tls.yml needs in secrets/: a private CA, a 30-day certificate
# for the archive and the archive write token. Safe to run again (renews the
# certificate, keeps the CA and the token). Needs node, openssl and docker.
#
#   sh tls-setup.sh
#
# The CA private key stays in DARM_CA_DIR (default ~/.darm-ca), outside any checkout.
set -eu
umask 077

die() {
  printf 'tls-setup: %s\n' "$1" >&2
  exit 1
}

kit=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
repo=${DARM_REPO:-$kit/../..}
ca_dir=${DARM_CA_DIR:-$HOME/.darm-ca}
image=${DARM_TLS_PROXY_IMAGE:-nginxinc/nginx-unprivileged:1.28-alpine}
name=archive.darm.lan
for tool in node openssl docker; do
  command -v "$tool" >/dev/null 2>&1 || die "$tool is required"
done
ca_cli=$repo/darm/ann/ca/ca-cli.mjs
[ -f "$ca_cli" ] || die "cannot find $ca_cli (set DARM_REPO to the repository root)"

if [ ! -f "$ca_dir/root.key" ]; then
  # Name constraints: this CA can vouch for names under .darm.lan and nothing public.
  node "$ca_cli" init --dir "$ca_dir" --permit-ip 127.0.0.1/32 --permit-dns .darm.lan >/dev/null || die "creating the CA failed"
fi
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
node "$ca_cli" issue --dir "$ca_dir" --out "$work/leaf" --dns "$name" >/dev/null || die "issuing the certificate failed"

mkdir -p "$kit/secrets"
for pair in "$work/leaf/server.pem:server.pem" "$work/leaf/server.key:server.key" "$work/leaf/root.pem:ca.pem"; do
  rm -f -- "$kit/secrets/${pair##*:}"
  cp -- "${pair%:*}" "$kit/secrets/${pair##*:}"
done
chmod 0644 "$kit/secrets/ca.pem" "$kit/secrets/server.pem"
[ -f "$kit/secrets/write_token" ] || bash "$repo/darm/ann/scripts/gen-token.sh" "$kit/secrets/write_token" >/dev/null

# The containers run as uid 10001 and the private files are 0600: hand them over.
docker run --rm --user 0 --network none --entrypoint chown -v "$kit/secrets:/s" "$image" \
  10001:10001 /s/server.key /s/write_token || die "could not set the file owner"

printf 'tls-setup: wrote %s/secrets (certificate for %s, 30 days)\n' "$kit" "$name"
