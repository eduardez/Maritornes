#!/usr/bin/env bash
# Install a verified Rust binary and a stopped user service. Never grant consent.
set -euo pipefail
umask 077
[[ $EUID -ne 0 ]] || { echo 'Run as the contributing user' >&2; exit 1; }
root=${XDG_DATA_HOME:-$HOME/.local/share}/maritornes
conf=${XDG_CONFIG_HOME:-$HOME/.config}/maritornes/config.toml
unit=${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/maritornes.service
[[ $root =~ ^/[a-zA-Z0-9_./-]+$ && $conf =~ ^/[a-zA-Z0-9_./-]+$ ]] || exit 2
mkdir -p "$root/releases" "${unit%/*}"
exec 9>"$root/install.lock"
flock -n 9 || exit 1
if [[ -L $unit ]] || { [[ -e $unit ]] && ! grep -Fxq '# Managed by Maritornes install-user.sh' "$unit"; }; then
  echo 'Refusing to overwrite an unmanaged unit' >&2; exit 1
fi
current=$(readlink "$root/current" || :)
loaded=$(systemctl --user show maritornes.service --property=FragmentPath --value)
if [[ -n $loaded && $loaded != "$unit" ]]; then
  echo 'A different Maritornes unit is loaded' >&2; exit 1
fi
usage() { echo 'Usage: install-user.sh install BINARY SHA256 | --from-release TAG [TARGET] | rollback | uninstall' >&2; exit 2; }
temp=
tmp=
cleanup() { [[ -z $temp ]] || rm -f -- "$temp"; [[ -z $tmp ]] || rm -rf -- "$tmp"; }
trap cleanup EXIT
if [[ ${1:-} == --from-release ]]; then
  [[ $# == 2 || $# == 3 ]] || usage
  tag=$2
  [[ $tag =~ ^v[0-9A-Za-z._-]+$ ]] || usage
  target=${3:-}
  if [[ -z $target ]]; then
    case $(uname -m) in
      x86_64) target=x86_64-unknown-linux-gnu ;;
      aarch64|arm64) target=aarch64-unknown-linux-gnu ;;
      *) echo "Unsupported architecture: $(uname -m) (pass TARGET)" >&2; exit 2 ;;
    esac
  fi
  [[ $target =~ ^(x86_64|aarch64)-unknown-linux-(gnu|musl)$ ]] || usage
  tmp=$(mktemp -d "$root/releases/.fetch.XXXXXXXX")
  base="https://github.com/eduardez/Maritornes/releases/download/$tag"
  tarball="maritornes-$tag-$target.tar.gz"
  curl -fsSL --proto '=https' -o "$tmp/SHA256SUMS" "$base/SHA256SUMS"
  curl -fsSL --proto '=https' -o "$tmp/$tarball" "$base/$tarball"
  (cd "$tmp" && awk -v f="$tarball" '$2 == f {print}' SHA256SUMS | sha256sum -c --status -) \
    || { echo 'Checksum mismatch against SHA256SUMS' >&2; exit 1; }
  [[ $(awk -v f="$tarball" '$2 == f {print $1}' "$tmp/SHA256SUMS") =~ ^[0-9a-f]{64}$ ]] \
    || { echo 'No digest for artifact in SHA256SUMS' >&2; exit 1; }
  [[ -f $conf ]] || { echo "Missing config: $conf" >&2; exit 2; }
  tar -xzf "$tmp/$tarball" -C "$tmp" --strip-components=1 "maritornes-$tag-$target/maritornes"
  sha=$(sha256sum "$tmp/maritornes" | cut -d' ' -f1)
  set -- install "$tmp/maritornes" "$sha"
fi
case ${1:-} in
  install)
    [[ $# == 3 && $3 =~ ^[0-9a-f]{64}$ && -f $conf ]] || usage
    version="releases/$3"
    temp=$(mktemp "$root/releases/.new.XXXXXXXX")
    trap cleanup EXIT
    install -m 700 -- "$2" "$temp"
    [[ $(sha256sum "$temp" | cut -d' ' -f1) == "$3" ]] || { echo 'Checksum mismatch' >&2; exit 1; }
    mv -fT "$temp" "$root/$version"
    ;;
  rollback)
    version=$(readlink "$root/previous")
    [[ $version =~ ^releases/[0-9a-f]{64}$ && -x $root/$version ]]
    [[ $(sha256sum "$root/$version" | cut -d' ' -f1) == "${version#releases/}" ]] || exit 1
    ;;
  uninstall)
    if [[ -f $unit ]]; then
      if [[ -n $loaded ]]; then systemctl --user disable --now maritornes.service; fi
      rm -- "$unit"
      systemctl --user daemon-reload
    fi
    for link in current previous; do
      target=$(readlink "$root/$link" || :)
      if [[ $target =~ ^releases/[0-9a-f]{64}$ ]]; then rm -f -- "$root/$link" "$root/$target"; fi
    done
    echo 'Service removed. Configuration, credentials and state retained.'
    exit 0 ;;
  *) usage ;;
esac
if [[ -n $loaded ]]; then systemctl --user stop maritornes.service; fi
binary="$root/$version"
"$binary" --config "$conf" pause >/dev/null
"$binary" --config "$conf" install
if [[ $current != "$version" && $current =~ ^releases/[0-9a-f]{64}$ ]]; then
  ln -sfn "$current" "$root/previous"
fi
ln -sfn "$version" "$root/current"
cat >"$unit" <<UNIT
# Managed by Maritornes install-user.sh
[Unit]
Description=Maritornes ClearML Agent supervisor
After=network-online.target
[Service]
ExecStart=$root/current --config $conf run
KillMode=control-group
TimeoutStopSec=15
Restart=on-failure
RestartSec=10
UMask=0077
[Install]
WantedBy=default.target
UNIT
systemctl --user daemon-reload
printf 'Installed paused. After enrollment and doctor: systemctl --user enable --now maritornes.service\nExplicit consent: %s/current --config %s resume\n' "$root" "$conf"
