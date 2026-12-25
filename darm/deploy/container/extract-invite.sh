#!/bin/sh
# Read a seed node's log on stdin, write its mesh invite to a file (mode 0600).
#   kubectl -n darm logs darm-validator-0 | sh extract-invite.sh ./invite.token
#   docker compose logs darm-v0           | sh extract-invite.sh ./farm/invite.token
# The invite is never printed. It is a bearer secret for joining the mesh.
set -eu
umask 077
out=${1:?usage: extract-invite.sh OUTFILE (log on stdin)}
tok=$(sed -n 's/.*Invite created for mesh [0-9a-f]*: *//p' | tr -d '[:space:]│' | tail -n 1)
case "$tok" in ''|*[!A-Za-z0-9_=.-]*) echo "extract-invite: no valid invite in the log (has the seed finished starting?)" >&2; exit 1 ;; esac
printf '%s' "$tok" > "$out.tmp" && mv "$out.tmp" "$out"
echo "extract-invite: wrote invite to $out"
