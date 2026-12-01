#!/usr/bin/env bash
# Assemble the same site the Pages workflow publishes (node monitor at the root,
# /join/ and /companion/) and serve it on loopback, pointed at your archive.
#
#   DARM_MONITOR_NODES=http://127.0.0.1:8088 scripts/serve-site.sh [port]   # default 8000
#   open http://127.0.0.1:8000/  and  http://127.0.0.1:8000/join/
#
# DARM_MONITOR_NODES is a comma-separated list of archive URLs, exactly like the
# repository variable of the same name. Unset, the site has no default network and
# asks for an archive URL in Settings. The archive must allow this origin:
#   darm-node serve ... --cors-origins http://127.0.0.1:8000
set -euo pipefail

port="${1:-8000}"
case "$port" in '' | *[!0-9]*) echo "usage: serve-site.sh [port]" >&2; exit 2 ;; esac
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$here/.."
site="$(mktemp -d)"
trap 'rm -rf "$site"' EXIT
command -v python3 >/dev/null || { echo "python3 is needed to serve the files" >&2; exit 1; }
command -v node >/dev/null || { echo "node is needed to write config.json" >&2; exit 1; }

mkdir -p "$site/companion" "$site/join"
cd "$root"
cp monitor/index.html monitor/monitor.css monitor/monitor.js monitor/model.js "$site/"
cp -r companion/index.html companion/app.css companion/app.js companion/sw.js \
  companion/manifest.webmanifest companion/icons companion/src companion/vendor "$site/companion/"
cp join/index.html join/join.css join/join.js join/kit.js join/settings.js join/net.js join/chain.js "$site/join/"

# Same shape as the workflow: {nodes: [...]} for the site, {archive: first} for the app.
DARM_MONITOR_NODES="${DARM_MONITOR_NODES:-}" SITE="$site" node -e '
  const fs = require("fs");
  const nodes = (process.env.DARM_MONITOR_NODES || "").split(",").map((s) => s.trim()).filter(Boolean);
  fs.writeFileSync(process.env.SITE + "/config.json", JSON.stringify({ nodes, onchain: [] }));
  fs.writeFileSync(process.env.SITE + "/companion/config.json", JSON.stringify({ archive: nodes[0] || "" }));
  fs.copyFileSync(process.env.SITE + "/config.json", process.env.SITE + "/join/config.json");
'
echo "serving $site on http://127.0.0.1:$port/  (Ctrl-C to stop)"
echo "archives: ${DARM_MONITOR_NODES:-none (enter one in Settings)}"
exec python3 -m http.server "$port" --bind 127.0.0.1 --directory "$site"
