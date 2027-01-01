#!/usr/bin/env bash
# Checks for provision-gpu-worker.sh: strict .env parser and GPU validation.
# No real host, driver or docker involved: sources functions, stubs nvidia-smi.
set -euo pipefail

SCRIPT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/provision-gpu-worker.sh"
# shellcheck source=/dev/null
source "$SCRIPT"

fail() { echo "FAIL: $*" >&2; exit 1; }
pass() { echo "ok - $*"; }

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

# 1. Valid .env is parsed literally (values exported without evaluation).
cat >"$TMP/ok.env" <<'EOF'
# comment
CLEARML_API_SERVER=http://clear.example:30036
CLEARML_ACCESS_KEY=abc123
QUOTED="hello world"
EOF
(parse_env_file "$TMP/ok.env"; [[ "$CLEARML_API_SERVER" == "http://clear.example:30036" ]] || exit 1; [[ "$QUOTED" == "hello world" ]] || exit 1) || fail "valid .env"
pass "valid .env parsed"

# 2. Malicious command substitution line is rejected, nothing executed.
SENTINEL="$TMP/sentinel"
[[ ! -f "$SENTINEL" ]] || fail "test setup error: sentinel exists"
cat >"$TMP/bad.env" <<EOF
CLEARML_API_SERVER=http://clear.example:30036
X=\$(touch $SENTINEL)
EOF
if (parse_env_file "$TMP/bad.env") >/dev/null 2>&1; then fail "malicious .env accepted"; fi
[[ ! -f "$SENTINEL" ]] || fail "malicious .env executed"
pass "malicious .env rejected and not executed"

# 3. Invalid key name is rejected.
printf 'lower_case=1\n' >"$TMP/badkey.env"
if (parse_env_file "$TMP/badkey.env") >/dev/null 2>&1; then fail "invalid key accepted"; fi
pass "invalid key rejected"

# 4. GPU validation against host list.
HOST_2="0,GPU-aaaa
1,GPU-bbbb"
validate_gpu_selection "0" "0" <<<"$HOST_2" || fail "single GPU grant rejected"
pass "GPU_IDS=0 CDI_GPU=0 accepted on 2-GPU host"
validate_gpu_selection "GPU-bbbb" "GPU-bbbb" <<<"$HOST_2" || fail "uuid grant rejected"
pass "uuid grant accepted"
if (validate_gpu_selection "0" "GPU-bbbb" <<<"$HOST_2") >/dev/null 2>&1; then fail "ungranted UUID accepted"; fi
if (validate_gpu_selection "GPU-bbbb" "0" <<<"$HOST_2") >/dev/null 2>&1; then fail "ungranted index accepted"; fi
validate_gpu_selection "GPU-bbbb" "1" <<<"$HOST_2" || fail "equivalent CDI index rejected"
pass "CDI device must match a granted UUID or index"
if (validate_gpu_selection "2" "2" <<<"$HOST_2") >/dev/null 2>&1; then fail "missing index accepted"; fi
pass "missing index rejected"
if (validate_gpu_selection "0" "all" <<<"$HOST_2") >/dev/null 2>&1; then fail "CDI all with partial grant accepted"; fi
pass "CDI_GPU=all with partial grant rejected"
validate_gpu_selection "0,1" "all" <<<"$HOST_2" || fail "CDI all with full grant rejected"
pass "CDI_GPU=all with full grant accepted"
if (validate_gpu_selection "0,1" "0" <<<"0,GPU-aaaa") >/dev/null 2>&1; then fail "over-grant accepted"; fi
pass "grant larger than host rejected"

# 5. Script never uses source/eval on .env and pins the image by digest.
if grep -vE '^[[:space:]]*#' "$SCRIPT" | grep -nE '(^|[^[:alnum:]_])eval[[:space:]]|^[[:space:]]*\.[[:space:]]+.*\.env' >/dev/null; then fail "script uses eval or sources .env"; fi
pass "no eval and no .env source"
grep -q 'sha256:' "$SCRIPT" || fail "image digest missing"
grep -q 'CLEARML_AGENT_VERSION:?' "$SCRIPT" || fail "agent version not required"
pass "version and digest pinned"

echo "ALL OK"
