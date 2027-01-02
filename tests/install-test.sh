#!/usr/bin/env bash
# Installer contract tests (no GPU, no network, no root).
# Builds a fake local release dir and runs install/install.sh against a stub
# maritornes binary. Asserts: consent gate, consent.json 0600, binary placed,
# PAUSED default, update preserves consent/identity and never resumes,
# rollback works, doctor/uninstall paths.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
INSTALL="$REPO_ROOT/install/install.sh"
T="$(mktemp -d)"
trap 'rm -rf "$T"' EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }
pass() { echo "ok - $*"; }

HOME_DIR="$T/home"
RELEASE_DIR="$T/releases"
mkdir -p "$HOME_DIR" "$RELEASE_DIR"
# Pin XDG dirs so the test is hermetic on hosted runners that export them.
export XDG_CONFIG_HOME="$HOME_DIR/.config"
export XDG_STATE_HOME="$HOME_DIR/.local/state"

# Stub binary: records calls; pause sets paused=1, resume clears it;
# enroll exits 2 with a pending code (approval pending -> stays PAUSED).
make_release() {
  local tag=$1 asset_dir
  asset_dir="maritornes-$tag-x86_64-unknown-linux-gnu"
  mkdir -p "$RELEASE_DIR/$tag/$asset_dir"
  cat >"$RELEASE_DIR/$tag/$asset_dir/maritornes" <<'STUB'
#!/usr/bin/env bash
state="${MARITORNES_TEST_STATE:?}"
printf '%s\n' "$*" >> "$state/calls.log"
case "$*" in
  *" pause") echo "1" > "$state/paused" ;;
  *" resume") echo "0" > "$state/paused" ;;
  *" enroll"*) echo "Enrollment code: ABC12345"; exit 2 ;;
  *" doctor"*) echo "healthy: true"; exit 0 ;;
  *) : ;;
esac
exit 0
STUB
  chmod +x "$RELEASE_DIR/$tag/$asset_dir/maritornes"
  tar -C "$RELEASE_DIR/$tag" -czf "$RELEASE_DIR/$tag/$asset_dir.tar.gz" "$asset_dir"
  (cd "$RELEASE_DIR/$tag" && sha256sum "$asset_dir.tar.gz" > SHA256SUMS)
}

make_release v9.9.9
make_release v9.9.8

STATE="$T/stubstate"
mkdir -p "$STATE"
export MARITORNES_TEST_STATE="$STATE"
CONFIG_DIR="$HOME_DIR/.config/maritornes"
BIN="$HOME_DIR/.local/bin/maritornes"

run_install() {
  HOME="$HOME_DIR" MARITORNES_RELEASE_URL="$RELEASE_DIR" \
    bash "$INSTALL" "$@" >"$T/out.log" 2>&1
}

# 1. --yes without consent or --accept-terms must refuse and write nothing.
if run_install --version v9.9.9 --yes; then fail "non-interactive install without consent accepted"; fi
grep -Fq 'requiere consentimiento vigente o --accept-terms' "$T/out.log" || fail "missing consent error message"
[[ ! -e $BIN ]] || fail "binary installed despite refused consent"
[[ ! -e $CONFIG_DIR/consent.json ]] || fail "consent written despite refusal"
pass "non-interactive install refuses without --accept-terms"

# 2. Interactive consent default (empty answer) aborts with nothing started.
# stdin piped (not a tty) so the prompt reads the forced non-tty branch.
if printf '\n' | run_install --version v9.9.9; then fail "interactive default accepted"; fi
[[ ! -e $BIN ]] || fail "binary installed despite refused interactive consent"
pass "interactive consent defaults to NO"

# 3. --yes --accept-terms installs; consent.json 0600; binary; PAUSED default.
run_install --version v9.9.9 --yes --accept-terms --enroll-wait 1 || { cat "$T/out.log"; fail "install failed"; }
[[ -x $BIN ]] || fail "binary missing after install"
[[ -f $CONFIG_DIR/consent.json ]] || fail "consent.json missing"
[[ $(stat -c %a "$CONFIG_DIR") == 700 ]] || fail "config dir mode != 700"
[[ $(stat -c %a "$CONFIG_DIR/config.toml") == 600 ]] || fail "config.toml mode != 600"
[[ $(stat -c %a "$CONFIG_DIR/consent.json") == 600 ]] || fail "consent.json mode != 600"
[[ $(stat -c %a "$CONFIG_DIR/clearml.conf") == 600 ]] || fail "clearml.conf mode != 600"
grep -Fq '"terms_version": "2027-01-02.1"' "$CONFIG_DIR/consent.json" || fail "terms_version missing"
grep -Fq '"accepted": true' "$CONFIG_DIR/consent.json" || fail "accepted flag missing"
grep -Fq 'REPLACE_WITH_CLEARML_ACCESS_KEY' "$CONFIG_DIR/clearml.conf" || fail "clearml.conf template lacks placeholder"
grep -Fq 'api_server: "https://clearml-api.' "$CONFIG_DIR/clearml.conf" || fail "clearml.conf endpoints missing"
[[ $(cat "$STATE/paused") == 1 ]] || fail "node not PAUSED by default"
if grep -q 'resume' "$STATE/calls.log"; then fail "install resumed without admin approval"; fi
pass "first install: consent.json, binary, modes, PAUSED default"

# 4. Drop a fake identity key; update must preserve consent + identity and not resume.
IDENTITY_DIR="$HOME_DIR/.local/state/maritornes/identity"
mkdir -p "$IDENTITY_DIR"
printf 'fake-key\n' >"$IDENTITY_DIR/key.pem"
[[ $(stat -c %a "$IDENTITY_DIR/key.pem" 2>/dev/null || echo 600) == 600 ]] || chmod 600 "$IDENTITY_DIR/key.pem"
consent_before="$(sha256sum "$CONFIG_DIR/consent.json" | awk '{print $1}')"
key_before="$(sha256sum "$IDENTITY_DIR/key.pem" | awk '{print $1}')"
: >"$STATE/calls.log"
run_install --version v9.9.9 --yes --accept-terms || { cat "$T/out.log"; fail "update failed"; }
grep -Fq 'Consentimiento vigente' "$T/out.log" || fail "update re-prompted consent"
grep -Fq 'Identidad existente conservada' "$T/out.log" || fail "update did not preserve identity"
[[ "$(sha256sum "$CONFIG_DIR/consent.json" | awk '{print $1}')" == "$consent_before" ]] || fail "update altered consent.json"
[[ "$(sha256sum "$IDENTITY_DIR/key.pem" | awk '{print $1}')" == "$key_before" ]] || fail "update altered identity key"
if grep -q 'resume' "$STATE/calls.log"; then fail "update resumed a paused node"; fi
[[ $(cat "$STATE/paused") == 1 ]] || fail "update unpaused node"
pass "update preserves consent and identity, never resumes"

# 5. Rollback installs older binary, preserves identity/consent, stays PAUSED.
: >"$STATE/calls.log"
run_install --rollback v9.9.8 --yes --accept-terms || { cat "$T/out.log"; fail "rollback failed"; }
grep -Fq 'Rollback' "$T/out.log" || fail "rollback did not report rollback"
[[ "$(sha256sum "$IDENTITY_DIR/key.pem" | awk '{print $1}')" == "$key_before" ]] || fail "rollback altered identity key"
[[ "$(sha256sum "$CONFIG_DIR/consent.json" | awk '{print $1}')" == "$consent_before" ]] || fail "rollback altered consent.json"
if grep -q 'resume' "$STATE/calls.log"; then fail "rollback resumed a paused node"; fi
pass "rollback preserves identity and consent, stays paused"

# 6. --doctor detects incomplete install (missing binary).
rm -f "$BIN"
if HOME="$HOME_DIR" bash "$INSTALL" --doctor >"$T/doctor.log" 2>&1; then
  fail "doctor reported healthy without binary"
fi
grep -Fq 'binario ausente' "$T/doctor.log" || fail "doctor did not report missing binary"
pass "doctor detects missing binary"

# 7. Uninstall without --purge keeps config/consent; --purge removes them.
run_install --version v9.9.9 --yes --accept-terms || fail "reinstall failed"
HOME="$HOME_DIR" bash "$INSTALL" --uninstall --yes >"$T/uninstall.log" 2>&1 || fail "uninstall failed"
[[ ! -e $BIN ]] || fail "binary not removed"
[[ -f $CONFIG_DIR/consent.json ]] || fail "uninstall without --purge deleted consent"
grep -Fq 'Plan de desinstalación' "$T/uninstall.log" || fail "uninstall plan not printed"
run_install --version v9.9.9 --yes --accept-terms || fail "reinstall before purge failed"
HOME="$HOME_DIR" bash "$INSTALL" --uninstall --yes --purge >"$T/purge.log" 2>&1 || fail "purge failed"
[[ ! -e $BIN ]] || fail "binary not removed by purge"
[[ ! -e $CONFIG_DIR ]] || fail "purge kept config dir"
[[ ! -e $HOME_DIR/.local/state/maritornes ]] || fail "purge kept state dir"
pass "uninstall keeps data; --purge removes it"

echo "PASS: install-test (7 checks)"
