#!/bin/sh
# Installs `state` and `state-hook`.
#   curl -fsSL https://github.com/diane-memory/state/releases/latest/download/install.sh | sh
# Served by a State server, it also offers that server's own builds and prints how to connect.
set -e
REPO="diane-memory/state"
BASE="__BASE__"
case "$BASE" in http*) ;; *) BASE="" ;; esac
os=$(uname -s | tr '[:upper:]' '[:lower:]')
arch=$(uname -m)
case "$arch" in x86_64|amd64) arch=x86_64 ;; arm64|aarch64) arch=arm64 ;; esac
plat="$os-$arch"
case "$plat" in
  darwin-arm64|darwin-x86_64|linux-x86_64|linux-arm64) ;;
  *) echo "No prebuilt State for $plat yet. Build it from source: https://github.com/$REPO"; exit 1 ;;
esac
dir="${STATE_BIN:-$HOME/.local/bin}"
mkdir -p "$dir"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
if curl -fsSL "https://github.com/$REPO/releases/latest/download/state-$plat.tar.gz" -o "$tmp/state.tar.gz" 2>/dev/null; then
  tar -xzf "$tmp/state.tar.gz" -C "$tmp"
elif [ -n "$BASE" ]; then
  for b in state state-hook; do curl -fsSL "$BASE/dl/$b-$plat" -o "$tmp/$b"; done
else
  echo "Could not download State for $plat. Build it from source: https://github.com/$REPO"; exit 1
fi
for b in state state-hook; do
  chmod +x "$tmp/$b"
  mv "$tmp/$b" "$dir/$b"
done
echo "Installed state and state-hook to $dir"
case ":$PATH:" in *":$dir:"*) ;; *) echo "Add it to your PATH:  export PATH=\"$dir:\$PATH\"" ;; esac
echo
echo "Next:"
if [ -n "$BASE" ]; then
  echo "  state login $BASE      # connect this machine to your workspace there"
else
  echo "  state serve            # run everything on this machine (dashboard on http://127.0.0.1:7777)"
fi
echo "  state install .        # in each repository: hooks + MCP for Claude Code and Codex"
