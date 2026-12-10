#!/usr/bin/env bash
# End-to-end check of the context fabric: put -> ingest -> query -> audit ->
# anchor -> resolve, chat reference expansion and orchestrated runs, using the
# real crates, an ephemeral node and a fake model. Nothing is installed,
# nothing touches the network, no argument is interpolated into a command.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$root"
export RUSTC_WRAPPER=
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$root/target-fabric-e2e}"

echo "== orchestrator contract tests"
cargo test --locked -p darm-orchestrator
echo "== plugin fabric end-to-end tests (fake model, ephemeral node)"
cargo test --locked -p darm-mesh-plugin fabric_tests
echo "== existing plugin suite (no regression)"
cargo test --locked -p darm-mesh-plugin
echo "fabric e2e: ok"
