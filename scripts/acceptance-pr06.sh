#!/usr/bin/env bash
# Read-only readiness and real node API check. No implicit consent or task launch.
set -euo pipefail
: "${MARITORNES_CONFIG:?set a reviewed config.toml path}"
cli=("${MARITORNES_BIN:-maritornes}" --config "$MARITORNES_CONFIG")
"${cli[@]}" doctor --json | jq -e 'select(.healthy) | {healthy}'
"${cli[@]}" once --json | jq -e 'select(.availability and .supervisor) | {available:.availability.available,reason:.availability.reason,agent:.supervisor.state}'
"${cli[@]}" status --json | jq -e 'select(.certificate_fingerprint != null) | {paused,draining,local_state}'
