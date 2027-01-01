#!/usr/bin/env bash
# PR06 physical acceptance evidence (manual on gpu-worker when access exists).
# Requires: enrolled node, Ventero node API reachable, rootless podman + CDI.
set -euo pipefail
: "${VENTERO_NODE_URL:?set VENTERO_NODE_URL=https://<ventero>/api/v1}"
: "${MARITORNES_STATE_DIR:?set MARITORNES_STATE_DIR}"
CATALOG=rust/Cargo.toml
echo "== config"
cat > "${MARITORNES_CONFIG:-$HOME/.config/maritornes/config.toml}" <<CFG
server_url = "${VENTERO_NODE_URL}"
node_name = "$(hostname)"
state_dir = "${MARITORNES_STATE_DIR}"
CFG
echo "== doctor"
cargo run --manifest-path "$CATALOG" -- --config "${MARITORNES_CONFIG:-$HOME/.config/maritornes/config.toml}" doctor --json
echo "== reconcile"
cargo run --manifest-path "$CATALOG" -- --config "${MARITORNES_CONFIG:-$HOME/.config/maritornes/config.toml}" reconcile --json
echo "== one claim cycle (expect no_offer or started:...)"
cargo run --manifest-path "$CATALOG" -- --config "${MARITORNES_CONFIG:-$HOME/.config/maritornes/config.toml}" once --json
echo "== local controls"
for cmd in pause resume drain "drain --undo" stop; do
  cargo run --manifest-path "$CATALOG" -- --config "${MARITORNES_CONFIG:-$HOME/.config/maritornes/config.toml}" $cmd ${cmd#stop:+--now} || true
done
echo "Record output in PR06 evidence; inaccessible hosts stay manual."
