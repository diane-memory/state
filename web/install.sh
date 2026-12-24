#!/bin/sh
# Installs `state` and `state-hook`, after checking every download against the release's SHA-256
# checksums. Nothing else is changed: no service is started, no agent is wired (`state up` does
# that, when you run it).
#
#   curl -fsSL https://github.com/one-state/state/releases/latest/download/install.sh | sh
#
# To read it before running it:
#   curl -fsSLO https://github.com/one-state/state/releases/latest/download/install.sh
#   less install.sh && sh install.sh
#
# STATE_VERSION=v0.2.0 installs that release instead of the latest; STATE_BIN picks the folder
# (default ~/.local/bin). Served by a State server, it also offers that server's own builds and
# prints how to connect.
set -eu
REPO="one-state/state"
BASE="__BASE__"
case "$BASE" in http*) ;; *) BASE="" ;; esac

die() { echo "state install: $*" >&2; exit 1; }

os=$(uname -s | tr '[:upper:]' '[:lower:]')
arch=$(uname -m)
case "$arch" in x86_64|amd64) arch=x86_64 ;; arm64|aarch64) arch=arm64 ;; esac
plat="$os-$arch"
case "$plat" in
  darwin-arm64|darwin-x86_64|linux-x86_64|linux-arm64) ;;
  *) die "no prebuilt State for $plat yet. Build it from source: https://github.com/$REPO" ;;
esac

sha256() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d' ' -f1
  elif command -v shasum >/dev/null 2>&1; then shasum -a 256 "$1" | cut -d' ' -f1
  elif command -v openssl >/dev/null 2>&1; then openssl dgst -sha256 "$1" | sed 's/.*= *//'
  else die "no sha256sum, shasum or openssl to check the download with"
  fi
}

# verify FILE NAME SUMS: FILE must hash to NAME's line in SUMS
verify() {
  want=$(awk -v n="$2" '$2 == n || $2 == "*"n { print $1; exit }' "$3")
  [ -n "$want" ] || die "the checksum list has no entry for $2: not installing"
  got=$(sha256 "$1")
  [ "$got" = "$want" ] || die "checksum mismatch for $2 (expected $want, got $got): not installing"
}

command -v curl >/dev/null 2>&1 || die "it needs curl to download State"
dir="${STATE_BIN:-$HOME/.local/bin}"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

if [ -n "${STATE_VERSION:-}" ]; then
  rel="https://github.com/$REPO/releases/download/$STATE_VERSION"
else
  rel="https://github.com/$REPO/releases/latest/download"
fi

if curl -fsSL "$rel/state-$plat.tar.gz" -o "$tmp/state.tar.gz" 2>/dev/null; then
  curl -fsSL "$rel/SHA256SUMS" -o "$tmp/SHA256SUMS" || die "could not download the release's SHA256SUMS: not installing"
  verify "$tmp/state.tar.gz" "state-$plat.tar.gz" "$tmp/SHA256SUMS"
  tar -xzf "$tmp/state.tar.gz" -C "$tmp"
  from="GitHub release ${STATE_VERSION:-latest}"
elif [ -n "${STATE_VERSION:-}" ]; then
  die "could not download State $STATE_VERSION for $plat. The releases there are: https://github.com/$REPO/releases (a name like v0.3.0)"
elif [ -n "$BASE" ]; then
  curl -fsSL "$BASE/dl/SHA256SUMS" -o "$tmp/SHA256SUMS" || die "could not download $BASE/dl/SHA256SUMS: not installing"
  for b in state state-hook; do
    curl -fsSL "$BASE/dl/$b-$plat" -o "$tmp/$b" || die "could not download $b for $plat from $BASE"
    verify "$tmp/$b" "$b-$plat" "$tmp/SHA256SUMS"
  done
  from="$BASE"
else
  die "could not download State for $plat. Build it from source: https://github.com/$REPO"
fi

mkdir -p "$dir"
for b in state state-hook; do
  chmod +x "$tmp/$b"
  mv "$tmp/$b" "$dir/$b"
done
echo "Installed state and state-hook to $dir (from $from, SHA-256 checked)"
case ":$PATH:" in *":$dir:"*) ;; *) echo "Add it to your PATH:  export PATH=\"$dir:\$PATH\"" ;; esac
first=$(command -v state || true)
[ -z "$first" ] || [ "$first" -ef "$dir/state" ] || echo "ANOTHER state COMES FIRST ON YOUR PATH: $first. Remove it, or \`state up\` goes on with that one."
echo
echo "Next:"
if [ -n "$BASE" ]; then
  echo "  state up $BASE    # in your project: connect, start in the background, wire your agents"
else
  echo "  state up              # in your project: start in the background, wire your agents"
fi
