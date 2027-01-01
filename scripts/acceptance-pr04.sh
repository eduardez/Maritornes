#!/usr/bin/env bash
# PR04 physical acceptance helper (manual, run on the controller with network
# access to Israfel and DNS access, when authorized). Never applies infra.
# Proves: enroll → approve → issued cert → heartbeat → inventory → revoke → 403.
set -euo pipefail

SERVER_URL="${MARITORNES_SERVER_URL:?set https://nodes.<domain>}"
ADMIN_COOKIE="${VENTERO_ADMIN_COOKIE:?admin session cookie for enrollment approval}"
CODE="${1:?usage: acceptance-pr04.sh <enroll_code>}"

echo "1) polling enrollment $CODE"
curl -sS -X POST "$SERVER_URL/api/v1/enroll/poll" -H 'content-type: application/json' \
  -d "{\"enroll_code\":\"$CODE\"}"; echo

echo "2) approve in Ventero: open $SERVER_URL/enroll and click Approve (or use API with cookie)"
curl -sS -X POST "$SERVER_URL/api/v1/enroll/sessions/$CODE/approve" \
  -H "cookie: $ADMIN_COOKIE" -H 'content-type: application/json' \
  -d '{"trust_profile":"TRUSTED_SMOKE"}'; echo

echo "3) node submits CSR (run on Israfel): maritornes enroll --wait 120"
echo "   then verify dashboard /nodes shows the node (attach screenshot)."

echo "4) revoke the node's certificate via /api/v1/nodes/<id>/revoke"
echo "5) node's next heartbeat must return 403 node certificate revoked; unknown/missing cert 401."
echo "Attach: curl -i output, screenshot /nodes, maritornes status --json."
