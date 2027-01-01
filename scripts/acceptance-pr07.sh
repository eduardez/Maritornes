#!/usr/bin/env bash
# PR07 manual e2e evidence: requires Ventero + ClearML API credentials.
set -euo pipefail
: "${VENTERO_URL:?set VENTERO_URL}"
: "${CLEARML_API_HOST:?set CLEARML_API_HOST}"
: "${CLEARML_API_ACCESS_KEY:?}"
: "${CLEARML_API_SECRET_KEY:?}"
curl -fsS "$VENTERO_URL/api/v1/outbox" -H "Authorization: Bearer $VENTERO_TOKEN" | head -c 2000; echo
echo "Run scheduler outbox queue or wait for cron; expect outbox.pending to decrease and clearml_sync rows to appear."
